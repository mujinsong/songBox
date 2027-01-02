use crate::aot_cache::{
    ensure_secure_cache_dir, is_safe_cached_file, write_private_new_file, AotCacheManager,
};
use crate::error::{Result, SongBoxError};
use crate::worker::EpochTicker;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use wasmtime::{
    Config, Engine, Global, InstanceAllocationStrategy, Linker, Memory, Module,
    PoolingAllocationConfig, Store, StoreLimits, StoreLimitsBuilder, TypedFunc, Val,
};

pub const DEFAULT_MAX_SCRIPT_BYTES: usize = 128 * 1024;
pub const DEFAULT_COMPILE_TIMEOUT_MS: u64 = 15_000;
pub const DEFAULT_JIT_EPOCH_DEADLINE_MS: u64 = 1_000;
const WASM_OPT_TIMEOUT_MS: u64 = 5_000;
pub(crate) const MAX_COMPILER_OUTPUT_BYTES: usize = 1024 * 1024;
const MAX_WARM_JIT_SLOTS: usize = 16;
const ALLOWED_SUBPROCESS_ENV_VARS: &[&str] = &[
    "PATH",
    "HOME",
    "MOON_HOME",
    "TMPDIR",
    "TMP",
    "TEMP",
    "USER",
    "LOGNAME",
    "LANG",
    "LC_ALL",
    "SYSTEMROOT",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
];
static NEXT_CM_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) fn scrub_command_env(cmd: &mut Command, moon_home: Option<&Path>) {
    cmd.env_clear();
    for key in ALLOWED_SUBPROCESS_ENV_VARS {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }
    if let Some(home) = moon_home {
        cmd.env("MOON_HOME", home);
    }
}

fn read_bounded_stream<R: Read>(mut reader: R, cap: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    while let Ok(n) = reader.read(&mut buf) {
        if n == 0 {
            break;
        }
        if out.len() < cap {
            let take = (cap - out.len()).min(n);
            out.extend_from_slice(&buf[..take]);
        }
    }
    out
}

pub(crate) enum SubprocessOutcome {
    Finished {
        status: ExitStatus,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    },
    TimedOut,
}

pub(crate) fn run_command_with_timeout(
    cmd: &mut Command,
    timeout: Duration,
    max_output_bytes: usize,
) -> std::io::Result<SubprocessOutcome> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn()?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let out_handle = std::thread::spawn(move || match stdout_pipe {
        Some(r) => read_bounded_stream(r, max_output_bytes),
        None => Vec::new(),
    });
    let err_handle = std::thread::spawn(move || match stderr_pipe {
        Some(r) => read_bounded_stream(r, max_output_bytes),
        None => Vec::new(),
    });
    let start = Instant::now();
    let poll_interval = Duration::from_millis(5);
    let status = loop {
        match child.try_wait()? {
            Some(st) => break Some(st),
            None => {
                if start.elapsed() >= timeout {
                    #[cfg(unix)]
                    {
                        extern "C" {
                            fn kill(pid: i32, sig: i32) -> i32;
                        }
                        if let Ok(pgid) = i32::try_from(child.id()) {
                            if pgid > 1 {
                                unsafe {
                                    let _ = kill(-pgid, 9);
                                }
                            }
                        }
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(poll_interval);
            }
        }
    };
    let stdout = out_handle.join().unwrap_or_default();
    let stderr = err_handle.join().unwrap_or_default();
    match status {
        Some(status) => Ok(SubprocessOutcome::Finished {
            status,
            stdout,
            stderr,
        }),
        None => Ok(SubprocessOutcome::TimedOut),
    }
}

fn shared_workspace_lock(workspace_dir: &Path) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    let key = fs::canonicalize(workspace_dir).unwrap_or_else(|_| workspace_dir.to_path_buf());
    let map = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock();
    Arc::clone(guard.entry(key).or_insert_with(|| Arc::new(Mutex::new(()))))
}

struct ScriptRestoreGuard {
    path: PathBuf,
    original: Option<Vec<u8>>,
}

impl ScriptRestoreGuard {
    fn capture(path: PathBuf) -> Self {
        let original = fs::read(&path).ok();
        Self { path, original }
    }
}

impl Drop for ScriptRestoreGuard {
    fn drop(&mut self) {
        if let Some(ref bytes) = self.original {
            if fs::read(&self.path).ok().as_deref() != Some(bytes.as_slice()) {
                let _ = fs::write(&self.path, bytes);
            }
        } else {
            let _ = fs::remove_file(&self.path);
        }
    }
}

struct WarmJitSlot {
    store: Store<StoreLimits>,
    func: TypedFunc<i32, i32>,
    memory: Option<Memory>,
    initial_mem_bytes: usize,
    globals: Vec<(Global, Val)>,
}

struct CachedJitSkill {
    module: Module,
    exported_mut_globals: Vec<String>,
    can_fast_reset: bool,
    initial_nonzero_start: usize,
    initial_nonzero: Vec<u8>,
    warm_slots: Mutex<Vec<WarmJitSlot>>,
}

fn resolve_abs_path(base: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

fn find_wasm_opt(moon_home: Option<&Path>) -> Option<PathBuf> {
    if let Some(mh) = moon_home {
        if let Some(parent) = mh.parent() {
            let candidate = parent.join("binaryen").join("bin").join("wasm-opt");
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    Some(PathBuf::from("wasm-opt"))
}

pub(crate) fn try_wasm_opt(moon_home: Option<&Path>, wasm_bytes: Vec<u8>, work_dir: &Path) -> Vec<u8> {
    let Some(opt_bin) = find_wasm_opt(moon_home) else {
        return wasm_bytes;
    };
    let pid = std::process::id();
    let seq = NEXT_CM_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let in_path = work_dir.join(format!(".opt_in_{pid}_{seq}.wasm"));
    let out_path = work_dir.join(format!(".opt_out_{pid}_{seq}.wasm"));
    if write_private_new_file(&in_path, &wasm_bytes).is_err() {
        return wasm_bytes;
    }
    let mut cmd = Command::new(opt_bin);
    scrub_command_env(&mut cmd, moon_home);
    cmd.args(["--all-features", "-O3"])
        .arg(&in_path)
        .arg("-o")
        .arg(&out_path);
    let ok = matches!(
        run_command_with_timeout(
            &mut cmd,
            Duration::from_millis(WASM_OPT_TIMEOUT_MS),
            MAX_COMPILER_OUTPUT_BYTES,
        ),
        Ok(SubprocessOutcome::Finished { status, .. }) if status.success()
    );
    let result = if ok && is_safe_cached_file(&out_path) {
        fs::read(&out_path).unwrap_or(wasm_bytes)
    } else {
        wasm_bytes
    };
    let _ = fs::remove_file(&in_path);
    let _ = fs::remove_file(&out_path);
    result
}

pub(crate) fn format_moon_invoke_error(moon_bin: &Path, err: &std::io::Error) -> SongBoxError {
    let mut msg = format!("failed to invoke moon compiler `{}`: {err}", moon_bin.display());
    if err.kind() == std::io::ErrorKind::NotFound {
        msg.push_str(
            " Missing component: MoonBit CLI (`moon`) is required to compile custom YAML/EnvBuilder specs or uncached CodeMode scripts (built-in precompiled `.wasm` environments such as `finrisk` run without `moon`). Fix: install via `curl -fsSL https://cli.moonbitlang.com/install/unix.sh | bash` and add `$HOME/.moon/bin` to `PATH` (or pass `--moon-bin /path/to/moon`).",
        );
    }
    SongBoxError::ProtocolError(msg)
}

fn trim_zero_margins(bytes: &[u8]) -> (usize, Vec<u8>) {
    let mut start = 0usize;
    while start < bytes.len() && bytes[start] == 0 {
        start += 1;
    }
    let mut end = bytes.len();
    while end > start && bytes[end - 1] == 0 {
        end -= 1;
    }
    (start, bytes[start..end].to_vec())
}

#[inline]
fn restore_range_if_dirty(dst: &mut [u8], src: &[u8]) {
    if dst != src {
        dst.copy_from_slice(src);
    }
}

#[inline]
fn zero_dirty_chunks(slice: &mut [u8]) {
    for chunk in slice.chunks_mut(4096) {
        if !crate::snapshot::is_all_zero(chunk) {
            chunk.fill(0);
        }
    }
}

fn push_struct_field_decl(decl: &str, out: &mut Vec<String>) {
    let Some((lhs, _)) = decl.split_once(':') else {
        return;
    };
    let mut f = lhs.trim();
    loop {
        if let Some(r) = f.strip_prefix("pub(all)") {
            f = r.trim_start();
        } else if let Some(r) = f.strip_prefix("pub(readonly)") {
            f = r.trim_start();
        } else if let Some(r) = f.strip_prefix("pub(open)") {
            f = r.trim_start();
        } else if let Some(r) = f.strip_prefix("pub ") {
            f = r.trim_start();
        } else if let Some(r) = f.strip_prefix("mut ") {
            f = r.trim_start();
        } else {
            break;
        }
    }
    if !f.is_empty()
        && f.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !out.iter().any(|s| s == f)
    {
        out.push(f.to_string());
    }
}

fn push_enum_variant_decl(decl: &str, out: &mut Vec<String>) {
    let t = decl.trim().trim_start_matches('|').trim();
    let ident: String = t
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if ident.starts_with(|c: char| c.is_ascii_uppercase()) && !out.iter().any(|s| s == &ident) {
        out.push(ident);
    }
}

fn split_decl_items(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut paren_depth = 0usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '(' => paren_depth += 1,
            ')' => paren_depth = paren_depth.saturating_sub(1),
            ';' | ',' if paren_depth == 0 => {
                parts.push(&s[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    if start <= s.len() {
        parts.push(&s[start..]);
    }
    parts
}

fn discover_workspace_symbols(workspace_dir: &Path, out: &mut Vec<String>) {
    let src_dir = workspace_dir.join("src");
    if !src_dir.is_dir() {
        return;
    }
    let mut files = Vec::new();
    collect_workspace_files(&src_dir, workspace_dir, &mut files);
    files.sort();
    for path in files {
        if path.extension().and_then(|e| e.to_str()) != Some("mbt") {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let mut in_struct = false;
        let mut in_enum = false;
        let mut brace_depth = 0usize;
        for line in text.lines() {
            let code = line.split("//").next().unwrap_or("").trim();
            if code.is_empty() {
                continue;
            }
            if !in_struct && !in_enum {
                for pfx in [
                    "pub fn ",
                    "pub(all) fn ",
                    "pub struct ",
                    "pub(all) struct ",
                    "pub(readonly) struct ",
                    "pub(open) struct ",
                    "pub enum ",
                    "pub(all) enum ",
                    "pub(readonly) enum ",
                    "pub(open) enum ",
                    "pub const ",
                    "pub(all) const ",
                    "pub let ",
                    "pub(all) let ",
                    "pub typealias ",
                    "pub(all) typealias ",
                    "pub type ",
                    "pub(all) type ",
                    "pub suberror ",
                    "pub(all) suberror ",
                    "pub fnalias ",
                    "pub trait ",
                    "pub(open) trait ",
                ] {
                    if let Some(rest) = code.strip_prefix(pfx) {
                        let ident: String = rest
                            .chars()
                            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                            .collect();
                        if !ident.is_empty() && !out.contains(&ident) {
                            out.push(ident.clone());
                        }
                        if pfx.contains("fn ") {
                            if let Some(after_sep) =
                                rest[ident.len()..].strip_prefix("::")
                            {
                                let method_ident: String = after_sep
                                    .chars()
                                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                                    .collect();
                                if !method_ident.is_empty() && !out.contains(&method_ident) {
                                    out.push(method_ident);
                                }
                            }
                        }
                        if pfx.contains("struct") {
                            if code.contains('{') && code.contains('}') {
                                if let Some((_, after_open)) = code.split_once('{') {
                                    if let Some((inside, _)) = after_open.split_once('}') {
                                        for part in split_decl_items(inside) {
                                            push_struct_field_decl(part, out);
                                        }
                                    }
                                }
                            } else if code.contains('{') && !code.contains('}') {
                                in_struct = true;
                                brace_depth = code
                                    .matches('{')
                                    .count()
                                    .saturating_sub(code.matches('}').count());
                            }
                        } else if pfx.contains("enum") {
                            if code.contains('{') && code.contains('}') {
                                if let Some((_, after_open)) = code.split_once('{') {
                                    if let Some((inside, _)) = after_open.split_once('}') {
                                        for part in split_decl_items(inside) {
                                            push_enum_variant_decl(part, out);
                                        }
                                    }
                                }
                            } else if code.contains('{') && !code.contains('}') {
                                in_enum = true;
                                brace_depth = code
                                    .matches('{')
                                    .count()
                                    .saturating_sub(code.matches('}').count());
                            }
                        }
                        break;
                    }
                }
            } else if in_struct {
                for part in split_decl_items(code) {
                    push_struct_field_decl(part, out);
                }
                brace_depth = brace_depth.saturating_add(code.matches('{').count());
                brace_depth = brace_depth.saturating_sub(code.matches('}').count());
                if brace_depth == 0 {
                    in_struct = false;
                }
            } else {
                for part in split_decl_items(code) {
                    push_enum_variant_decl(part, out);
                }
                brace_depth = brace_depth.saturating_add(code.matches('{').count());
                brace_depth = brace_depth.saturating_sub(code.matches('}').count());
                if brace_depth == 0 {
                    in_enum = false;
                }
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolContract {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    pub returns: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeneratedContract {
    pub mbti: String,
    pub moonbit_stubs: String,
    pub known_symbols: Vec<String>,
    pub raw_schema_chars: usize,
    pub mbti_chars: usize,
    pub compression_ratio: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DistilledItem {
    pub error_code: i64,
    pub loc: String,
    pub raw_message: String,
    pub suggestion: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DistilledDiagnostics {
    pub ok: bool,
    pub check_latency_ms: f64,
    pub error_count: usize,
    pub compact_prompt: String,
    pub estimated_tokens: usize,
    pub items: Vec<DistilledItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeModeExecResult {
    pub ok: bool,
    pub cache_hit: bool,
    pub compile_ms: f64,
    pub exec_us: u64,
    pub return_value: i32,
    pub fuel_consumed: u64,
    pub skill_hash: String,
    #[serde(default)]
    pub trap_kind: Option<String>,
    pub diagnostics: Option<DistilledDiagnostics>,
}

fn sanitize_mbt_ident(raw: &str) -> String {
    let mut s: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if s.is_empty() || s.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        s.insert(0, '_');
    }
    if matches!(
        s.as_str(),
        "type"
            | "match"
            | "fn"
            | "let"
            | "mut"
            | "in"
            | "for"
            | "while"
            | "loop"
            | "break"
            | "continue"
            | "return"
            | "if"
            | "else"
            | "struct"
            | "enum"
            | "trait"
            | "impl"
            | "pub"
            | "priv"
            | "readonly"
            | "import"
            | "test"
            | "guard"
            | "try"
            | "catch"
            | "raise"
            | "true"
            | "false"
            | "as"
            | "is"
            | "async"
            | "extern"
            | "const"
            | "with"
            | "suberror"
            | "derive"
            | "open"
            | "typealias"
            | "fnalias"
            | "traitalias"
    ) {
        s.push('_');
    }
    s
}

fn unique_mbt_ident(base: String, seen: &mut std::collections::HashSet<String>) -> String {
    if seen.insert(base.clone()) {
        return base;
    }
    let mut suffix = 2usize;
    loop {
        let candidate = format!("{base}_{suffix}");
        if seen.insert(candidate.clone()) {
            return candidate;
        }
        suffix += 1;
    }
}

/// Converts JSON Schema / MCP tool definitions into compact MoonBit `.mbti` interface
/// signatures and MoonBit stub bindings to minimize LLM prompt tokens.
pub fn schema_to_mbti(pkg_name: &str, tools: &[ToolContract]) -> GeneratedContract {
    let pkg_name = if pkg_name.trim().is_empty() {
        "songbox/skill"
    } else {
        pkg_name.trim()
    };
    let raw_schema_json = serde_json::to_string_pretty(tools).unwrap_or_default();
    let mut mbti = format!("package \"{pkg_name}\"\n\n");
    let mut stubs = String::from("// Auto-generated by SongBox schema_to_mbti\n\n");
    let mut known_symbols = Vec::new();
    let mut seen_tools = std::collections::HashSet::new();

    for tool in tools {
        let tool_ident = unique_mbt_ident(sanitize_mbt_ident(&tool.name), &mut seen_tools);
        known_symbols.push(tool.name.clone());
        if tool_ident != tool.name {
            known_symbols.push(tool_ident.clone());
        }
        let props = tool
            .input_schema
            .get("properties")
            .and_then(Value::as_object);
        let required: Vec<&str> = tool
            .input_schema
            .get("required")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();

        let mut sig_params = Vec::new();
        let mut stub_params = Vec::new();
        let mut seen_params = std::collections::HashSet::new();
        if let Some(map) = props {
            for (k, v) in map {
                let k_ident = unique_mbt_ident(sanitize_mbt_ident(k), &mut seen_params);
                known_symbols.push(k.clone());
                if k_ident != *k {
                    known_symbols.push(k_ident.clone());
                }
                let (ty, is_nullable) = json_schema_prop_to_mbt(v);
                let is_req = required.contains(&k.as_str());
                let mbt_ty = if is_req && !is_nullable {
                    ty.to_string()
                } else {
                    format!("{ty}?")
                };
                sig_params.push(format!("{k_ident}: {mbt_ty}"));
                stub_params.push(format!("{k_ident} : {mbt_ty}"));
            }
        }
        let ret = tool.returns.as_deref().unwrap_or("Result[String, String]");
        let doc_comment = if tool.description.is_empty() {
            "///|\n".to_string()
        } else {
            tool.description
                .lines()
                .map(|line| format!("///| {line}\n"))
                .collect::<String>()
        };
        mbti.push_str(&format!(
            "fn {tool_ident}({}) -> {ret}\n",
            sig_params.join(", ")
        ));
        stubs.push_str(&format!(
            "{doc_comment}pub fn {tool_ident}({}) -> {ret} {{\n  abort(\"host_bridge\")\n}}\n\n",
            stub_params.join(", ")
        ));
    }

    let raw_schema_chars = raw_schema_json.len();
    let mbti_chars = mbti.len();
    let compression_ratio = if mbti_chars == 0 {
        1.0
    } else {
        raw_schema_chars as f64 / mbti_chars as f64
    };

    GeneratedContract {
        mbti,
        moonbit_stubs: stubs,
        known_symbols,
        raw_schema_chars,
        mbti_chars,
        compression_ratio,
    }
}

fn json_schema_prop_to_mbt(prop: &Value) -> (&'static str, bool) {
    if prop.get("type").is_some() {
        return json_schema_type_to_mbt(prop.get("type"));
    }
    if let Some(variants) = prop
        .get("anyOf")
        .or_else(|| prop.get("oneOf"))
        .and_then(Value::as_array)
    {
        let mut is_nullable = false;
        let mut non_null: Option<&str> = None;
        let mut extra_non_null = false;
        for var in variants {
            match var.get("type").and_then(Value::as_str) {
                Some("null") => is_nullable = true,
                Some(other) => {
                    if non_null.is_none() {
                        non_null = Some(other);
                    } else if non_null != Some(other) {
                        extra_non_null = true;
                    }
                }
                None => extra_non_null = true,
            }
        }
        return if extra_non_null {
            ("Json", is_nullable)
        } else {
            (json_type_to_mbt(non_null), is_nullable)
        };
    }
    ("Json", false)
}

fn json_schema_type_to_mbt(ty_val: Option<&Value>) -> (&'static str, bool) {
    match ty_val {
        Some(Value::String(s)) => (json_type_to_mbt(Some(s.as_str())), false),
        Some(Value::Array(items)) => {
            let mut is_nullable = false;
            let mut non_null: Option<&str> = None;
            let mut extra_non_null = false;
            for item in items {
                match item.as_str() {
                    Some("null") => is_nullable = true,
                    Some(other) => {
                        if non_null.is_none() {
                            non_null = Some(other);
                        } else if non_null != Some(other) {
                            extra_non_null = true;
                        }
                    }
                    None => extra_non_null = true,
                }
            }
            if extra_non_null {
                ("Json", is_nullable)
            } else {
                (json_type_to_mbt(non_null), is_nullable)
            }
        }
        _ => ("Json", false),
    }
}

fn json_type_to_mbt(ty: Option<&str>) -> &'static str {
    match ty {
        Some("string") => "String",
        Some("integer") => "Int64",
        Some("number") => "Double",
        Some("boolean") => "Bool",
        Some("array") => "Array[Json]",
        Some("object") => "Json",
        _ => "Json",
    }
}

pub fn levenshtein(a: &str, b: &str) -> usize {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let m = a_chars.len();
    let n = b_chars.len();
    let mut prev: Vec<usize> = (0..=n).collect();
    let mut curr = vec![0usize; n + 1];
    for i in 1..=m {
        curr[0] = i;
        for j in 1..=n {
            let cost = if a_chars[i - 1] == b_chars[j - 1] {
                0
            } else {
                1
            };
            curr[j] = (prev[j] + 1)
                .min(curr[j - 1] + 1)
                .min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[n]
}

fn nearest_symbol<'a>(needle: &str, candidates: &'a [String]) -> Option<&'a str> {
    let mut best: Option<(usize, &str)> = None;
    for cand in candidates {
        let d = levenshtein(needle, cand);
        if d <= 3 && d > 0 {
            if best.map(|(bd, _)| d < bd).unwrap_or(true) {
                best = Some((d, cand.as_str()));
            }
        }
    }
    best.map(|(_, s)| s)
}

fn strip_pkg_and_collect_ident(raw: &str) -> Option<String> {
    let mut rest = raw.trim_start_matches('`').trim_start_matches('\'');
    let span_end = rest
        .find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '@' | '.' | '/' | ':')))
        .unwrap_or(rest.len());
    rest = &rest[..span_end];
    if let Some(after_at) = rest.strip_prefix('@') {
        if let Some(dot_pos) = after_at.find('.') {
            let pkg_part = &after_at[..dot_pos];
            if !pkg_part.is_empty()
                && pkg_part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '/')
            {
                rest = &after_at[dot_pos + 1..];
            }
        }
    }
    if let Some((_, member)) = rest.rsplit_once("::") {
        if !member.is_empty() {
            rest = member;
        }
    }
    let token: String = rest
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    if token.is_empty() {
        None
    } else {
        Some(token)
    }
}

fn extract_suspect_token(msg: &str, known_symbols: &[String]) -> Option<String> {
    for fields_marker in [
        "There is no record definition with the fields: ",
        "with the fields: ",
        "with the constructors: ",
    ] {
        if let Some(pos) = msg.find(fields_marker) {
            let rest = &msg[pos + fields_marker.len()..];
            for part in rest.split(',') {
                let cleaned = part
                    .trim()
                    .trim_matches('`')
                    .trim_matches('\'')
                    .trim_end_matches('.');
                let token: String = cleaned
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                if !token.is_empty() && !known_symbols.iter().any(|s| s == &token) {
                    return Some(token);
                }
            }
            return None;
        }
    }
    for marker in [
        "has no field ",
        "identifier ",
        "unbound value ",
        "Value ",
        "value ",
        "method ",
        "has no constructor ",
        "constructor ",
        "Constructor ",
        "variant ",
    ] {
        if let Some(pos) = msg.find(marker) {
            let rest = &msg[pos + marker.len()..];
            if let Some(tok) = strip_pkg_and_collect_ident(rest) {
                return Some(tok);
            }
        }
    }
    if msg.contains("undefined") || msg.contains("not found") {
        if let Some(pos) = msg.find("The type ") {
            let rest = &msg[pos + "The type ".len()..];
            if let Some(tok) = strip_pkg_and_collect_ident(rest) {
                return Some(tok);
            }
        }
    }
    None
}

pub fn distill_moon_json_output(
    stdout: &str,
    stderr: &str,
    known_symbols: &[String],
    check_latency_ms: f64,
) -> DistilledDiagnostics {
    let mut items = Vec::new();
    for line in stdout.lines().chain(stderr.lines()) {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if val.get("$message_type").and_then(Value::as_str) != Some("diagnostic") {
            continue;
        }
        if val.get("level").and_then(Value::as_str) != Some("error") {
            continue;
        }
        let error_code = val.get("error_code").and_then(Value::as_i64).unwrap_or(0);
        let loc = val
            .get("loc")
            .and_then(Value::as_str)
            .unwrap_or("?")
            .to_string();
        let raw_message = val
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        let suggestion = extract_suspect_token(&raw_message, known_symbols)
            .and_then(|tok| nearest_symbol(&tok, known_symbols))
            .map(|near| format!("did you mean `{near}`?"))
            .or_else(|| {
                if raw_message.contains("Expr Type Mismatch")
                    || (raw_message.contains("has type") && raw_message.contains("wanted"))
                {
                    Some(
                        "align expression type with expected signature (check Int/Int64/String conversions)"
                            .to_string(),
                    )
                } else if raw_message.contains("missing case")
                    || raw_message.contains("Partial match")
                    || raw_message.contains("not exhaustive")
                {
                    Some(
                        "add missing match arm(s) or wildcard `_ => ...` for exhaustive match"
                            .to_string(),
                    )
                } else if raw_message.contains("Function with error")
                    || raw_message.contains("raise")
                {
                    Some(
                        "handle raised error with `catch` / `try?` or mark function with `!`"
                            .to_string(),
                    )
                } else if raw_message.contains("Option") || raw_message.contains("?") {
                    Some("handle Option with `match { Some(v) => .., None => .. }`".to_string())
                } else {
                    None
                }
            });

        items.push(DistilledItem {
            error_code,
            loc,
            raw_message,
            suggestion,
        });
    }

    if items.is_empty() {
        return DistilledDiagnostics {
            ok: true,
            check_latency_ms,
            error_count: 0,
            compact_prompt: "OK".to_string(),
            estimated_tokens: 1,
            items,
        };
    }

    // Compress all static errors into a concise, high-signal LLM repair prompt.
    let mut parts = Vec::with_capacity(items.len());
    for it in &items {
        let short_msg = if let Some(tok) = extract_suspect_token(&it.raw_message, known_symbols) {
            format!("unknown `{tok}`")
        } else {
            it.raw_message
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(48)
                .collect::<String>()
        };
        if let Some(sug) = &it.suggestion {
            parts.push(format!("[E{} @{}] {}; {}", it.error_code, it.loc, short_msg, sug));
        } else {
            parts.push(format!("[E{} @{}] {}", it.error_code, it.loc, short_msg));
        }
    }
    let compact_prompt = parts.join(" | ");
    let estimated_tokens = (compact_prompt.len() / 4).max(1);

    DistilledDiagnostics {
        ok: false,
        check_latency_ms,
        error_count: items.len(),
        compact_prompt,
        estimated_tokens,
        items,
    }
}

fn ensure_failed_diagnostics(
    diag: DistilledDiagnostics,
    stdout: &str,
    stderr: &str,
    status: std::process::ExitStatus,
    elapsed_ms: f64,
) -> DistilledDiagnostics {
    if !diag.ok {
        return diag;
    }
    let raw = stderr
        .trim()
        .lines()
        .chain(stdout.trim().lines())
        .find(|l| !l.trim().is_empty())
        .map(|l| l.trim().chars().take(160).collect::<String>())
        .unwrap_or_else(|| format!("moon command failed with {status}"));
    let compact_prompt = format!("[EXIT] {raw}");
    let estimated_tokens = (compact_prompt.len() / 4).max(1);
    DistilledDiagnostics {
        ok: false,
        check_latency_ms: elapsed_ms,
        error_count: 1,
        compact_prompt,
        estimated_tokens,
        items: vec![DistilledItem {
            error_code: status.code().unwrap_or(-1) as i64,
            loc: "?".to_string(),
            raw_message: raw,
            suggestion: None,
        }],
    }
}

fn collect_workspace_files(dir: &Path, root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let name = entry.file_name();
        if name == "target" || name == "_build" {
            continue;
        }
        let path = entry.path();
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if rel_str == "src/runner/script.mbt"
            || rel_str == "src/runner/pkg.generated.mbti"
        {
            continue;
        }
        if ft.is_dir() {
            collect_workspace_files(&path, root, out);
        } else if ft.is_file() {
            out.push(path);
        }
    }
}

fn compute_workspace_fingerprint(workspace_dir: &Path) -> String {
    if !workspace_dir.exists() {
        return "missing".to_string();
    }
    let mut files = Vec::new();
    for manifest in ["moon.mod", "moon.mod.json"] {
        let p = workspace_dir.join(manifest);
        if fs::symlink_metadata(&p).is_ok_and(|m| m.is_file()) {
            files.push(p);
        }
    }
    let src_dir = workspace_dir.join("src");
    if fs::symlink_metadata(&src_dir).is_ok_and(|m| m.is_dir()) {
        collect_workspace_files(&src_dir, workspace_dir, &mut files);
    }
    files.sort();
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"songbox:cm-ws:v1:");
    for path in files {
        let rel = path
            .strip_prefix(workspace_dir)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        hasher.update(&(rel.len() as u32).to_le_bytes());
        hasher.update(rel.as_bytes());
        if let Ok(bytes) = fs::read(&path) {
            hasher.update(&(bytes.len() as u64).to_le_bytes());
            hasher.update(&bytes);
        }
    }
    hasher.finalize().to_hex().to_string()
}

fn infer_moon_home_from_bin(bin: &Path) -> Option<PathBuf> {
    let bin_dir = bin.parent()?;
    if bin_dir.file_name().and_then(|s| s.to_str()) == Some("bin") {
        let mh = bin_dir.parent()?;
        if mh.join("lib").exists() {
            return Some(mh.to_path_buf());
        }
    }
    None
}

pub(crate) fn discover_moon_toolchain(
    explicit_bin: Option<&str>,
    explicit_home: Option<&Path>,
) -> (PathBuf, Option<PathBuf>) {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut home = explicit_home
        .map(|p| resolve_abs_path(&cwd, p))
        .or_else(|| std::env::var_os("MOON_HOME").map(|p| resolve_abs_path(&cwd, Path::new(&p))));

    if let Some(bin) = explicit_bin
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "moon")
    {
        let raw_bp = PathBuf::from(bin);
        let bp = if raw_bp.is_absolute() {
            raw_bp
        } else {
            let rel = cwd.join(&raw_bp);
            if rel.exists() || raw_bp.components().count() > 1 {
                rel
            } else {
                raw_bp
            }
        };
        if home.is_none() {
            if let Some(mh) = infer_moon_home_from_bin(&bp) {
                home = Some(mh);
            }
        }
        return (bp, home);
    }

    if let Some(ref mh) = home {
        let candidate = mh.join("bin").join("moon");
        if candidate.exists() {
            return (candidate, Some(mh.clone()));
        }
    }

    let mut roots = vec![cwd];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(p) = exe.parent() {
            roots.push(p.to_path_buf());
        }
    }
    for root in roots {
        let mut cur = Some(root.as_path());
        for _ in 0..6 {
            let Some(dir) = cur else { break };
            let candidate = dir.join(".toolchains").join("moon").join("bin").join("moon");
            if candidate.exists() {
                let mh = dir.join(".toolchains").join("moon");
                return (candidate, home.or(Some(mh)));
            }
            cur = dir.parent();
        }
    }

    if let Some(user_home) = std::env::var_os("HOME").map(PathBuf::from) {
        let candidate = user_home.join(".moon").join("bin").join("moon");
        if candidate.exists() {
            let mh = user_home.join(".moon");
            return (candidate, home.or(Some(mh)));
        }
    }

    (PathBuf::from("moon"), home)
}

/// Manages a warm MoonBit workspace for fast `moon check --output-json` error distillation
/// and JIT promotion of verified scripts into cached `.cwasm` artifacts.
pub struct CodeModeEngine {
    workspace_dir: PathBuf,
    workspace_fingerprint: String,
    moon_bin: PathBuf,
    moon_home: Option<PathBuf>,
    aot_cache: AotCacheManager,
    skills_dir: PathBuf,
    jit_engine: Engine,
    jit_linker: Arc<Linker<StoreLimits>>,
    _epoch_ticker: EpochTicker,
    skill_cache: Mutex<HashMap<String, Arc<CachedJitSkill>>>,
    total_warm_slots: AtomicUsize,
    known_symbols: Mutex<Vec<String>>,
    workspace_lock: Arc<Mutex<()>>,
    max_script_bytes: AtomicUsize,
    compile_timeout_ms: AtomicU64,
}

impl CodeModeEngine {
    pub fn new(
        workspace_dir: impl AsRef<Path>,
        cache_dir: impl AsRef<Path>,
        moon_bin: impl Into<PathBuf>,
        moon_home: Option<PathBuf>,
    ) -> Result<Self> {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let workspace_dir = resolve_abs_path(&cwd, workspace_dir.as_ref());
        let cache_dir = resolve_abs_path(&cwd, cache_dir.as_ref());
        let raw_moon_bin: PathBuf = moon_bin.into();
        let raw_moon_bin_str = raw_moon_bin.to_string_lossy();
        let (moon_bin, moon_home) =
            discover_moon_toolchain(Some(raw_moon_bin_str.as_ref()), moon_home.as_deref());

        let mut cfg = Config::new();
        cfg.consume_fuel(true);
        cfg.epoch_interruption(true);
        cfg.memory_init_cow(true);
        cfg.memory_reservation(2 * 1024 * 1024);
        cfg.memory_guard_size(64 * 1024);
        cfg.memory_reservation_for_growth(0);
        let mut pooling = PoolingAllocationConfig::default();
        pooling
            .total_core_instances(32)
            .total_memories(32)
            .total_tables(32)
            .max_memory_size(2 * 1024 * 1024)
            .linear_memory_keep_resident(128 * 1024)
            .table_keep_resident(16 * 1024);
        cfg.allocation_strategy(InstanceAllocationStrategy::Pooling(pooling));
        let jit_engine = Engine::new(&cfg)?;
        let jit_linker = Arc::new(Linker::new(&jit_engine));
        let epoch_ticker = EpochTicker::start(jit_engine.clone(), 1);
        let skills_dir = cache_dir.join("skills");
        ensure_secure_cache_dir(&cache_dir)?;
        ensure_secure_cache_dir(&skills_dir)?;
        let aot_cache = AotCacheManager::new(&cache_dir, "songbox:codemode:jit:v2:pool32")?;

        let mut default_symbols = vec![
            "account_id".to_string(),
            "balance_cents".to_string(),
            "frozen".to_string(),
            "get_account".to_string(),
            "issue_refund".to_string(),
            "amount_cents".to_string(),
            "AccountInfo".to_string(),
        ];
        discover_workspace_symbols(&workspace_dir, &mut default_symbols);

        let workspace_fingerprint = compute_workspace_fingerprint(&workspace_dir);
        let workspace_lock = shared_workspace_lock(&workspace_dir);
        Ok(Self {
            workspace_dir,
            workspace_fingerprint,
            moon_bin,
            moon_home,
            aot_cache,
            skills_dir,
            jit_engine,
            jit_linker,
            _epoch_ticker: epoch_ticker,
            skill_cache: Mutex::new(HashMap::new()),
            total_warm_slots: AtomicUsize::new(0),
            known_symbols: Mutex::new(default_symbols),
            workspace_lock,
            max_script_bytes: AtomicUsize::new(DEFAULT_MAX_SCRIPT_BYTES),
            compile_timeout_ms: AtomicU64::new(DEFAULT_COMPILE_TIMEOUT_MS),
        })
    }

    pub fn set_max_script_bytes(&self, max_bytes: usize) -> Result<()> {
        if max_bytes == 0 {
            return Err(SongBoxError::InvalidArgument(
                "max_script_bytes must be at least 1".into(),
            ));
        }
        self.max_script_bytes.store(max_bytes, Ordering::Relaxed);
        Ok(())
    }

    pub fn set_compile_timeout_ms(&self, timeout_ms: u64) -> Result<()> {
        if timeout_ms == 0 {
            return Err(SongBoxError::InvalidArgument(
                "compile_timeout_ms must be at least 1".into(),
            ));
        }
        self.compile_timeout_ms.store(timeout_ms, Ordering::Relaxed);
        Ok(())
    }

    pub fn register_symbols(&self, symbols: Vec<String>) {
        let mut guard = self.known_symbols.lock();
        for s in symbols {
            if !guard.contains(&s) {
                guard.push(s);
            }
        }
    }

    fn script_path(&self) -> PathBuf {
        self.workspace_dir
            .join("src")
            .join("runner")
            .join("script.mbt")
    }

    fn moon_cmd(&self) -> Command {
        let mut cmd = Command::new(&self.moon_bin);
        scrub_command_env(&mut cmd, self.moon_home.as_deref());
        cmd.current_dir(&self.workspace_dir);
        cmd
    }

    fn script_too_large_diag(&self, len: usize) -> DistilledDiagnostics {
        let max_bytes = self.max_script_bytes.load(Ordering::Relaxed);
        let prompt = format!("[LIMIT] script_src ({len} B) exceeds max_script_bytes ({max_bytes} B)");
        DistilledDiagnostics {
            ok: false,
            check_latency_ms: 0.0,
            error_count: 1,
            estimated_tokens: (prompt.len() / 4).max(1),
            compact_prompt: prompt.clone(),
            items: vec![DistilledItem {
                error_code: -1,
                loc: "?".to_string(),
                raw_message: prompt,
                suggestion: Some("shrink script size below max_script_bytes".to_string()),
            }],
        }
    }

    fn compile_timeout_diag(label: &str, timeout_ms: u64, elapsed_ms: f64) -> DistilledDiagnostics {
        let prompt = format!("[TIMEOUT] {label} exceeded {timeout_ms}ms");
        DistilledDiagnostics {
            ok: false,
            check_latency_ms: elapsed_ms,
            error_count: 1,
            estimated_tokens: (prompt.len() / 4).max(1),
            compact_prompt: prompt.clone(),
            items: vec![DistilledItem {
                error_code: -2,
                loc: "?".to_string(),
                raw_message: prompt,
                suggestion: Some(
                    "reduce script complexity or raise compile_timeout_ms".to_string(),
                ),
            }],
        }
    }

    fn ensure_script_not_symlink(script_path: &Path) -> Result<()> {
        if fs::symlink_metadata(script_path).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(SongBoxError::ProtocolError(
                "refusing symlinked script.mbt".into(),
            ));
        }
        Ok(())
    }

    fn compute_skill_hash(&self, script_src: &str) -> String {
        let mut skill_hasher = blake3::Hasher::new();
        skill_hasher.update(b"songbox:jit:v2:");
        skill_hasher.update(self.workspace_fingerprint.as_bytes());
        skill_hasher.update(b":");
        skill_hasher.update(script_src.as_bytes());
        skill_hasher.finalize().to_hex().to_string()
    }

    fn has_cached_skill(&self, skill_hash: &str) -> bool {
        if self.skill_cache.lock().contains_key(skill_hash) {
            return true;
        }
        let disk_wasm_path = self.skills_dir.join(format!("{skill_hash}.wasm"));
        is_safe_cached_file(&disk_wasm_path)
    }

    pub fn check_and_distill(&self, script_src: &str) -> Result<DistilledDiagnostics> {
        let max_bytes = self.max_script_bytes.load(Ordering::Relaxed);
        if script_src.len() > max_bytes {
            return Ok(self.script_too_large_diag(script_src.len()));
        }
        let skill_hash = self.compute_skill_hash(script_src);
        if self.has_cached_skill(&skill_hash) {
            return Ok(DistilledDiagnostics {
                ok: true,
                check_latency_ms: 0.0,
                error_count: 0,
                compact_prompt: "OK".to_string(),
                estimated_tokens: 1,
                items: Vec::new(),
            });
        }
        let _guard = self.workspace_lock.lock();
        let script_path = self.script_path();
        Self::ensure_script_not_symlink(&script_path)?;
        let _restore = ScriptRestoreGuard::capture(script_path.clone());
        fs::write(&script_path, script_src)?;
        let timeout_ms = self.compile_timeout_ms.load(Ordering::Relaxed);
        let t0 = Instant::now();
        let mut cmd = self.moon_cmd();
        cmd.args(["check", "--target", "wasm", "--output-json"]);
        let outcome = run_command_with_timeout(
            &mut cmd,
            Duration::from_millis(timeout_ms),
            MAX_COMPILER_OUTPUT_BYTES,
        )
        .map_err(|e| format_moon_invoke_error(&self.moon_bin, &e))?;
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let (status, stdout_bytes, stderr_bytes) = match outcome {
            SubprocessOutcome::Finished {
                status,
                stdout,
                stderr,
            } => (status, stdout, stderr),
            SubprocessOutcome::TimedOut => {
                return Ok(Self::compile_timeout_diag(
                    "moon check",
                    timeout_ms,
                    elapsed_ms,
                ));
            }
        };
        let stdout = String::from_utf8_lossy(&stdout_bytes);
        let stderr = String::from_utf8_lossy(&stderr_bytes);
        let symbols = self.known_symbols.lock().clone();
        if status.success() {
            return Ok(DistilledDiagnostics {
                ok: true,
                check_latency_ms: elapsed_ms,
                error_count: 0,
                compact_prompt: "OK".to_string(),
                estimated_tokens: 1,
                items: Vec::new(),
            });
        }
        let diag = distill_moon_json_output(&stdout, &stderr, &symbols, elapsed_ms);
        Ok(ensure_failed_diagnostics(
            diag,
            &stdout,
            &stderr,
            status,
            elapsed_ms,
        ))
    }

    /// Runs warm check -> compiles to `.wasm` -> promotes to `.cwasm` cache -> executes
    /// `skill_run(param)` inside a fuel-capped Wasmtime store. Repeat calls hit `.cwasm`
    /// cache and run in microseconds!
    pub fn run_script_jit(
        &self,
        script_src: &str,
        param: i32,
        fuel_budget: u64,
    ) -> Result<CodeModeExecResult> {
        self.run_script_jit_with_options(script_src, param, fuel_budget, None)
    }

    pub fn run_script_jit_with_options(
        &self,
        script_src: &str,
        param: i32,
        fuel_budget: u64,
        epoch_deadline_ms: Option<u64>,
    ) -> Result<CodeModeExecResult> {
        if fuel_budget == 0 {
            return Err(SongBoxError::InvalidArgument(
                "fuel_budget must be at least 1".into(),
            ));
        }
        if epoch_deadline_ms == Some(0) {
            return Err(SongBoxError::InvalidArgument(
                "epoch_deadline_ms must be at least 1".into(),
            ));
        }
        let deadline_ms = epoch_deadline_ms.unwrap_or(DEFAULT_JIT_EPOCH_DEADLINE_MS);
        let max_bytes = self.max_script_bytes.load(Ordering::Relaxed);
        if script_src.len() > max_bytes {
            return Ok(CodeModeExecResult {
                ok: false,
                cache_hit: false,
                compile_ms: 0.0,
                exec_us: 0,
                return_value: 0,
                fuel_consumed: 0,
                skill_hash: String::new(),
                trap_kind: Some("ScriptTooLarge".to_string()),
                diagnostics: Some(self.script_too_large_diag(script_src.len())),
            });
        }
        let skill_hash = self.compute_skill_hash(script_src);

        if let Some(skill) = self.skill_cache.lock().get(&skill_hash).cloned() {
            let (ret, trap_kind, fuel_used, exec_us) =
                self.exec_cached_skill(&skill, param, fuel_budget, deadline_ms)?;
            let ok = trap_kind.is_none();
            return Ok(CodeModeExecResult {
                ok,
                cache_hit: true,
                compile_ms: 0.0,
                exec_us,
                return_value: ret.unwrap_or(0),
                fuel_consumed: fuel_used,
                skill_hash,
                trap_kind,
                diagnostics: None,
            });
        }

        // Level-2 persistent disk JIT cache: loads precompiled `.cwasm` via mmap across
        // process restarts without invoking `moon build` or requiring the `moon` CLI.
        let disk_wasm_path = self.skills_dir.join(format!("{skill_hash}.wasm"));
        if is_safe_cached_file(&disk_wasm_path) {
            let t_load = Instant::now();
            if let Ok(wasm_bytes) = fs::read(&disk_wasm_path) {
                if let Ok((module, artifact)) =
                    self.aot_cache.load_or_compile(&self.jit_engine, &wasm_bytes)
                {
                    let load_ms = t_load.elapsed().as_secs_f64() * 1000.0;
                    let skill = self.build_and_insert_skill(
                        &skill_hash,
                        module,
                        &artifact.exported_mut_globals,
                        artifact.can_fast_reset,
                    )?;
                    let (ret, trap_kind, fuel_used, exec_us) =
                        self.exec_cached_skill(&skill, param, fuel_budget, deadline_ms)?;
                    let ok = trap_kind.is_none();
                    return Ok(CodeModeExecResult {
                        ok,
                        cache_hit: true,
                        compile_ms: load_ms,
                        exec_us,
                        return_value: ret.unwrap_or(0),
                        fuel_consumed: fuel_used,
                        skill_hash,
                        trap_kind,
                        diagnostics: None,
                    });
                }
            }
        }

        let _guard = self.workspace_lock.lock();
        if let Some(skill) = self.skill_cache.lock().get(&skill_hash).cloned() {
            drop(_guard);
            let (ret, trap_kind, fuel_used, exec_us) =
                self.exec_cached_skill(&skill, param, fuel_budget, deadline_ms)?;
            let ok = trap_kind.is_none();
            return Ok(CodeModeExecResult {
                ok,
                cache_hit: true,
                compile_ms: 0.0,
                exec_us,
                return_value: ret.unwrap_or(0),
                fuel_consumed: fuel_used,
                skill_hash,
                trap_kind,
                diagnostics: None,
            });
        }
        if is_safe_cached_file(&disk_wasm_path) {
            let t_load = Instant::now();
            if let Ok(wasm_bytes) = fs::read(&disk_wasm_path) {
                if let Ok((module, artifact)) =
                    self.aot_cache.load_or_compile(&self.jit_engine, &wasm_bytes)
                {
                    drop(_guard);
                    let load_ms = t_load.elapsed().as_secs_f64() * 1000.0;
                    let skill = self.build_and_insert_skill(
                        &skill_hash,
                        module,
                        &artifact.exported_mut_globals,
                        artifact.can_fast_reset,
                    )?;
                    let (ret, trap_kind, fuel_used, exec_us) =
                        self.exec_cached_skill(&skill, param, fuel_budget, deadline_ms)?;
                    let ok = trap_kind.is_none();
                    return Ok(CodeModeExecResult {
                        ok,
                        cache_hit: true,
                        compile_ms: load_ms,
                        exec_us,
                        return_value: ret.unwrap_or(0),
                        fuel_consumed: fuel_used,
                        skill_hash,
                        trap_kind,
                        diagnostics: None,
                    });
                }
            }
        }
        let script_path = self.script_path();
        Self::ensure_script_not_symlink(&script_path)?;
        let _restore = ScriptRestoreGuard::capture(script_path.clone());
        fs::write(&script_path, script_src)?;
        let timeout_ms = self.compile_timeout_ms.load(Ordering::Relaxed);
        let t0 = Instant::now();
        let mut cmd = self.moon_cmd();
        cmd.args([
            "build",
            "--target",
            "wasm",
            "--release",
            "--target-dir",
            "target",
            "--output-json",
        ]);
        let outcome = run_command_with_timeout(
            &mut cmd,
            Duration::from_millis(timeout_ms),
            MAX_COMPILER_OUTPUT_BYTES,
        )
        .map_err(|e| format_moon_invoke_error(&self.moon_bin, &e))?;
        let compile_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let (status, stdout_bytes, stderr_bytes) = match outcome {
            SubprocessOutcome::Finished {
                status,
                stdout,
                stderr,
            } => (status, stdout, stderr),
            SubprocessOutcome::TimedOut => {
                let diag = Self::compile_timeout_diag("moon build", timeout_ms, compile_ms);
                return Ok(CodeModeExecResult {
                    ok: false,
                    cache_hit: false,
                    compile_ms,
                    exec_us: 0,
                    return_value: 0,
                    fuel_consumed: 0,
                    skill_hash,
                    trap_kind: Some("CompileTimeout".to_string()),
                    diagnostics: Some(diag),
                });
            }
        };
        let stdout = String::from_utf8_lossy(&stdout_bytes);
        let stderr = String::from_utf8_lossy(&stderr_bytes);

        if !status.success() {
            let symbols = self.known_symbols.lock().clone();
            let diag = ensure_failed_diagnostics(
                distill_moon_json_output(&stdout, &stderr, &symbols, compile_ms),
                &stdout,
                &stderr,
                status,
                compile_ms,
            );
            return Ok(CodeModeExecResult {
                ok: false,
                cache_hit: false,
                compile_ms,
                exec_us: 0,
                return_value: 0,
                fuel_consumed: 0,
                skill_hash,
                trap_kind: None,
                diagnostics: Some(diag),
            });
        }

        let wasm_path = self
            .workspace_dir
            .join("target/wasm/release/build/runner/runner.wasm");
        let raw_wasm_bytes = fs::read(&wasm_path)?;
        let wasm_bytes = try_wasm_opt(self.moon_home.as_deref(), raw_wasm_bytes, &self.skills_dir);
        let (module, artifact) = self.aot_cache.load_or_compile(&self.jit_engine, &wasm_bytes)?;
        drop(_restore);
        drop(_guard);

        // Validate `skill_run` export and insert into warm cache BEFORE persisting to disk.
        let skill = self.build_and_insert_skill(
            &skill_hash,
            module,
            &artifact.exported_mut_globals,
            artifact.can_fast_reset,
        )?;
        let seq = NEXT_CM_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_wasm = self
            .skills_dir
            .join(format!("{skill_hash}.{}.{seq}.tmp", std::process::id()));
        if write_private_new_file(&tmp_wasm, &wasm_bytes).is_ok() {
            if fs::rename(&tmp_wasm, &disk_wasm_path).is_err() {
                let _ = fs::remove_file(&tmp_wasm);
            }
        }
        let (ret, trap_kind, fuel_used, exec_us) =
            self.exec_cached_skill(&skill, param, fuel_budget, deadline_ms)?;
        let ok = trap_kind.is_none();
        Ok(CodeModeExecResult {
            ok,
            cache_hit: false,
            compile_ms,
            exec_us,
            return_value: ret.unwrap_or(0),
            fuel_consumed: fuel_used,
            skill_hash,
            trap_kind,
            diagnostics: None,
        })
    }

    fn instantiate_warm_slot(
        &self,
        module: &Module,
        mut_global_names: &[String],
    ) -> Result<(WarmJitSlot, usize, Vec<u8>)> {
        let _epoch = self._epoch_ticker.enter();
        let limits = StoreLimitsBuilder::new()
            .memory_size(2 * 1024 * 1024)
            .build();
        let mut store = Store::new(&self.jit_engine, limits);
        store.limiter(|l| l);
        store.set_fuel(10_000_000)?;
        store.set_epoch_deadline(1_000);
        let instance = self.jit_linker.instantiate(&mut store, module)?;
        let func = instance
            .get_typed_func::<i32, i32>(&mut store, "skill_run")
            .map_err(|e| SongBoxError::ProtocolError(format!("missing skill_run export: {e}")))?;
        let memory = instance.get_memory(&mut store, "memory");
        let (initial_mem_bytes, initial_nonzero_start, initial_nonzero) = match memory {
            Some(m) => {
                let data = m.data(&store);
                let (nz_start, nz) = trim_zero_margins(data);
                (data.len(), nz_start, nz)
            }
            None => (0, 0, Vec::new()),
        };
        let mut globals = Vec::with_capacity(mut_global_names.len());
        for name in mut_global_names {
            if let Some(g) = instance.get_global(&mut store, name) {
                let val = g.get(&mut store);
                globals.push((g, val));
            }
        }
        Ok((
            WarmJitSlot {
                store,
                func,
                memory,
                initial_mem_bytes,
                globals,
            },
            initial_nonzero_start,
            initial_nonzero,
        ))
    }

    fn build_and_insert_skill(
        &self,
        skill_hash: &str,
        module: Module,
        mut_global_names: &[String],
        can_fast_reset: bool,
    ) -> Result<Arc<CachedJitSkill>> {
        if let Some(existing) = self.skill_cache.lock().get(skill_hash).cloned() {
            return Ok(existing);
        }
        let (slot, initial_nonzero_start, initial_nonzero) =
            self.instantiate_warm_slot(&module, mut_global_names)?;
        let mut cache = self.skill_cache.lock();
        if let Some(existing) = cache.get(skill_hash).cloned() {
            return Ok(existing);
        }
        let mut slots = Vec::new();
        if can_fast_reset {
            let prev = self.total_warm_slots.fetch_add(1, Ordering::Relaxed);
            if prev < MAX_WARM_JIT_SLOTS {
                slots.push(slot);
            } else {
                self.total_warm_slots.fetch_sub(1, Ordering::Relaxed);
            }
        }
        let skill = Arc::new(CachedJitSkill {
            module,
            exported_mut_globals: mut_global_names.to_vec(),
            can_fast_reset,
            initial_nonzero_start,
            initial_nonzero,
            warm_slots: Mutex::new(slots),
        });
        cache.insert(skill_hash.to_string(), Arc::clone(&skill));
        Ok(skill)
    }

    fn exec_cached_skill(
        &self,
        skill: &CachedJitSkill,
        param: i32,
        fuel_budget: u64,
        epoch_deadline_ms: u64,
    ) -> Result<(Option<i32>, Option<String>, u64, u64)> {
        let _epoch = self._epoch_ticker.enter();
        let t0 = Instant::now();
        let budget = fuel_budget.max(1);
        let (mut slot, counted_in_pool) = match skill.warm_slots.lock().pop() {
            Some(s) => (s, true),
            None => {
                let (s, _, _) =
                    self.instantiate_warm_slot(&skill.module, &skill.exported_mut_globals)?;
                (s, false)
            }
        };

        slot.store.set_fuel(budget)?;
        slot.store.set_epoch_deadline(epoch_deadline_ms.max(1));
        let start_fuel = slot.store.get_fuel().unwrap_or(budget);
        let call_res = slot.func.call(&mut slot.store, param);
        let remaining_fuel = slot.store.get_fuel().unwrap_or(0);
        let used = start_fuel.saturating_sub(remaining_fuel);
        let exec_us = t0.elapsed().as_micros() as u64;

        let ret = match call_res {
            Ok(v) => v,
            Err(e) => {
                if counted_in_pool {
                    self.total_warm_slots.fetch_sub(1, Ordering::Relaxed);
                }
                let trap = crate::worker::classify_trap(&e);
                return Ok((None, Some(trap), used, exec_us));
            }
        };

        if !skill.can_fast_reset {
            if counted_in_pool {
                self.total_warm_slots.fetch_sub(1, Ordering::Relaxed);
            }
            return Ok((Some(ret), None, used, exec_us));
        }

        let mem_ok = match slot.memory {
            Some(m) => {
                let cur_len = m.data_size(&slot.store);
                if cur_len != slot.initial_mem_bytes {
                    false
                } else {
                    let data = m.data_mut(&mut slot.store);
                    let nz_start = skill.initial_nonzero_start.min(cur_len);
                    let nz_end = nz_start
                        .saturating_add(skill.initial_nonzero.len())
                        .min(cur_len);
                    if nz_start > 0 {
                        zero_dirty_chunks(&mut data[..nz_start]);
                    }
                    if nz_end > nz_start {
                        restore_range_if_dirty(
                            &mut data[nz_start..nz_end],
                            &skill.initial_nonzero[..nz_end - nz_start],
                        );
                    }
                    if cur_len > nz_end {
                        zero_dirty_chunks(&mut data[nz_end..cur_len]);
                    }
                    true
                }
            }
            None => true,
        };
        let mut globals_ok = true;
        if mem_ok {
            for (g, val) in &slot.globals {
                if g.set(&mut slot.store, val.clone()).is_err() {
                    globals_ok = false;
                    break;
                }
            }
        }
        if mem_ok && globals_ok {
            if counted_in_pool {
                skill.warm_slots.lock().push(slot);
            } else {
                let mut cur = self.total_warm_slots.load(Ordering::Relaxed);
                let mut reserved = false;
                while cur < MAX_WARM_JIT_SLOTS {
                    match self.total_warm_slots.compare_exchange_weak(
                        cur,
                        cur + 1,
                        Ordering::Relaxed,
                        Ordering::Relaxed,
                    ) {
                        Ok(_) => {
                            reserved = true;
                            break;
                        }
                        Err(next) => cur = next,
                    }
                }
                if reserved {
                    skill.warm_slots.lock().push(slot);
                }
            }
        } else if counted_in_pool {
            self.total_warm_slots.fetch_sub(1, Ordering::Relaxed);
        }

        Ok((Some(ret), None, used, exec_us))
    }

    pub fn cached_skill_count(&self) -> usize {
        self.skill_cache.lock().len()
    }
}
