use crate::aot_cache::{ensure_secure_cache_dir, is_safe_cached_file, write_private_new_file};
use crate::codemode::{
    discover_moon_toolchain, format_moon_invoke_error, run_command_with_timeout,
    scrub_command_env, try_wasm_opt, SubprocessOutcome, DEFAULT_COMPILE_TIMEOUT_MS,
    MAX_COMPILER_OUTPUT_BYTES,
};
use crate::error::{Result, SongBoxError};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const BUILDER_CACHE_VERSION: &str = "songbox-env-builder-v7";
const ALLOWED_CAPABILITIES: &[&str] = &["clock", "rng", "memfs", "http_stub", "http", "outbox"];
static NEXT_BUILD_SEQ: AtomicU64 = AtomicU64::new(0);

// Embed the exact Guest SDK runtime packages so compiled specs are self-contained
// regardless of current working directory or installed wheel path.
const SDK_MOON_PKG: &str = include_str!("../../../moonbit/guest-sdk/src/sdk/moon.pkg");
const SDK_FFI_MBT: &str = include_str!("../../../moonbit/guest-sdk/src/sdk/ffi.mbt");
const SDK_ABI_RUNTIME_MBT: &str =
    include_str!("../../../moonbit/guest-sdk/src/sdk/abi_runtime.mbt");
const SDK_COMPLIANCE_DFA_MBT: &str =
    include_str!("../../../moonbit/guest-sdk/src/sdk/compliance_dfa.mbt");
const SDK_VERIFIER_MBT: &str = include_str!("../../../moonbit/guest-sdk/src/sdk/verifier.mbt");
const SDK_DIAGNOSTICS_MBT: &str =
    include_str!("../../../moonbit/guest-sdk/src/sdk/diagnostics.mbt");
const HOST_BUS_MOON_PKG: &str = include_str!("../../../moonbit/guest-sdk/src/host_bus/moon.pkg");
const HOST_BUS_MBT: &str = include_str!("../../../moonbit/guest-sdk/src/host_bus/host_bus.mbt");

fn default_version() -> String {
    "0.1.0".to_string()
}

fn default_max_pages() -> u32 {
    16
}

fn default_capabilities() -> Vec<String> {
    vec![
        "clock".to_string(),
        "rng".to_string(),
        "memfs".to_string(),
        "http_stub".to_string(),
        "outbox".to_string(),
    ]
}

fn default_true() -> bool {
    true
}

fn default_eq_op() -> CompareOp {
    CompareOp::Eq
}

fn default_set_op() -> MutationOp {
    MutationOp::Set
}

fn default_row_binding() -> String {
    "row".to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FieldType {
    #[serde(rename = "int", alias = "integer", alias = "i64")]
    Int,
    #[serde(rename = "bool", alias = "boolean")]
    Bool,
    #[serde(rename = "str", alias = "string")]
    Str,
}

impl FieldType {
    fn mbt_type(self) -> &'static str {
        match self {
            FieldType::Int => "Int64",
            FieldType::Bool => "Bool",
            FieldType::Str => "String",
        }
    }

    fn json_schema_type(self) -> &'static str {
        match self {
            FieldType::Int => "integer",
            FieldType::Bool => "boolean",
            FieldType::Str => "string",
        }
    }

    fn matches_value(self, v: &Value) -> bool {
        match self {
            FieldType::Int => v.as_i64().is_some(),
            FieldType::Bool => v.is_boolean(),
            FieldType::Str => v.is_string(),
        }
    }

    fn default_mbt_literal(self) -> &'static str {
        match self {
            FieldType::Int => "0L",
            FieldType::Bool => "false",
            FieldType::Str => "\"\"",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompareOp {
    #[serde(rename = "eq", alias = "==")]
    Eq,
    #[serde(rename = "ne", alias = "!=")]
    Ne,
    #[serde(rename = "gt", alias = ">")]
    Gt,
    #[serde(rename = "ge", alias = ">=")]
    Ge,
    #[serde(rename = "lt", alias = "<")]
    Lt,
    #[serde(rename = "le", alias = "<=")]
    Le,
}

impl CompareOp {
    fn mbt_op(self) -> &'static str {
        match self {
            CompareOp::Eq => "==",
            CompareOp::Ne => "!=",
            CompareOp::Gt => ">",
            CompareOp::Ge => ">=",
            CompareOp::Lt => "<",
            CompareOp::Le => "<=",
        }
    }

    fn is_ordering(self) -> bool {
        matches!(
            self,
            CompareOp::Gt | CompareOp::Ge | CompareOp::Lt | CompareOp::Le
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MutationOp {
    #[serde(rename = "set", alias = "=")]
    Set,
    #[serde(rename = "add", alias = "+=")]
    Add,
    #[serde(rename = "sub", alias = "-=")]
    Sub,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StateFieldSpec {
    pub name: String,
    #[serde(rename = "type", alias = "field_type")]
    pub field_type: FieldType,
    pub default: Value,
    #[serde(default)]
    pub enum_values: Vec<String>,
    #[serde(default)]
    pub protected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ColumnSpec {
    pub name: String,
    #[serde(rename = "type", alias = "field_type")]
    pub field_type: FieldType,
    pub default: Value,
    #[serde(default)]
    pub enum_values: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableSpec {
    pub name: String,
    pub key_field: String,
    pub columns: Vec<ColumnSpec>,
    #[serde(default)]
    pub rows: Vec<Map<String, Value>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConditionSpec {
    #[serde(default)]
    pub name: Option<String>,
    pub left: Value,
    #[serde(default = "default_eq_op")]
    pub op: CompareOp,
    pub right: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComplianceRuleMeta {
    pub id: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RequireMilestoneSpec {
    Name(String),
    Detailed {
        milestone: String,
        rule_id: String,
        #[serde(default)]
        reason: Option<String>,
    },
}

impl RequireMilestoneSpec {
    fn parts(&self) -> (&str, &str, String) {
        match self {
            RequireMilestoneSpec::Name(m) => (
                m.as_str(),
                "R_MILESTONE",
                format!("milestone '{m}' required"),
            ),
            RequireMilestoneSpec::Detailed {
                milestone,
                rule_id,
                reason,
            } => (
                milestone.as_str(),
                rule_id.as_str(),
                reason
                    .clone()
                    .unwrap_or_else(|| format!("milestone '{milestone}' required")),
            ),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComplianceGateSpec {
    pub rule_id: String,
    pub reason: String,
    #[serde(default)]
    pub severity: Option<String>,
    #[serde(default)]
    pub require: Option<ConditionSpec>,
    #[serde(default)]
    pub require_any: Vec<ConditionSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreconditionSpec {
    pub error: String,
    #[serde(default)]
    pub require: Option<ConditionSpec>,
    #[serde(default)]
    pub require_any: Vec<ConditionSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParamSpec {
    pub name: String,
    #[serde(rename = "type", alias = "param_type")]
    pub param_type: FieldType,
    #[serde(default = "default_true")]
    pub required: bool,
    #[serde(default)]
    pub default: Option<Value>,
    #[serde(default)]
    pub enum_values: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RowBindingSpec {
    #[serde(default = "default_row_binding")]
    pub binding: String,
    pub table: String,
    pub key_arg: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MutationSpec {
    pub target: String,
    #[serde(default = "default_set_op")]
    pub op: MutationOp,
    pub value: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HostEffectSpec {
    EmitOutbox {
        topic: String,
        #[serde(default)]
        fields: Map<String, Value>,
    },
    MemfsWrite {
        path: String,
        content: Value,
    },
    HttpStub {
        endpoint: String,
        #[serde(default)]
        query: Map<String, Value>,
        #[serde(default)]
        response_key: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub params: Vec<ParamSpec>,
    #[serde(default)]
    pub bind_rows: Vec<RowBindingSpec>,
    #[serde(default)]
    pub require_milestones: Vec<RequireMilestoneSpec>,
    #[serde(default)]
    pub compliance_gates: Vec<ComplianceGateSpec>,
    #[serde(default)]
    pub preconditions: Vec<PreconditionSpec>,
    #[serde(default)]
    pub mutations: Vec<MutationSpec>,
    #[serde(default)]
    pub set_milestones: Vec<String>,
    #[serde(default)]
    pub host_effects: Vec<HostEffectSpec>,
    #[serde(default)]
    pub response: Map<String, Value>,
    #[serde(default)]
    pub custom_moonbit: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScenarioSpec {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub state_overrides: Map<String, Value>,
    #[serde(default)]
    pub table_rows: BTreeMap<String, Vec<Map<String, Value>>>,
    #[serde(default)]
    pub protected_keys: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub init_response: Map<String, Value>,
    #[serde(default)]
    pub goals: Vec<ConditionSpec>,
    #[serde(default)]
    pub anti_hallucination: Vec<ConditionSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvSpec {
    pub name: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_capabilities")]
    pub capabilities: Vec<String>,
    #[serde(default = "default_max_pages")]
    pub memory_max_pages: u32,
    #[serde(default)]
    pub compliance_rules: Vec<ComplianceRuleMeta>,
    #[serde(default)]
    pub state: Vec<StateFieldSpec>,
    #[serde(default)]
    pub tables: Vec<TableSpec>,
    pub scenarios: Vec<ScenarioSpec>,
    pub tools: Vec<ToolSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeneratedEnvSources {
    pub env_core_mbt: String,
    pub custom_env_mbt: String,
    pub custom_env_moon_pkg: String,
    pub skill_md: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuildEnvOptions {
    pub output_wasm_path: PathBuf,
    #[serde(default)]
    pub cache_dir: Option<PathBuf>,
    #[serde(default)]
    pub skill_dir: Option<PathBuf>,
    #[serde(default)]
    pub emit_adjacent_skill_md: bool,
    #[serde(default)]
    pub keep_build_dir: Option<PathBuf>,
    #[serde(default)]
    pub moon_bin: Option<String>,
    #[serde(default)]
    pub moon_home: Option<PathBuf>,
    #[serde(default = "default_true")]
    pub optimize: bool,
    #[serde(default)]
    pub compile_timeout_ms: Option<u64>,
}

impl BuildEnvOptions {
    pub fn new(output_wasm_path: impl Into<PathBuf>) -> Self {
        Self {
            output_wasm_path: output_wasm_path.into(),
            cache_dir: None,
            skill_dir: None,
            emit_adjacent_skill_md: false,
            keep_build_dir: None,
            moon_bin: None,
            moon_home: None,
            optimize: true,
            compile_timeout_ms: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuiltEnvArtifact {
    pub wasm_path: PathBuf,
    pub skill_md_path: Option<PathBuf>,
    pub wasm_bytes_len: usize,
    pub spec_hash: String,
    pub cache_hit: bool,
    pub compile_ms: f64,
}

// ============================================================================
// Zero-dependency YAML 1.2 Core Subset + JSON parser
// ============================================================================

#[derive(Debug, Clone)]
struct YamlLine {
    line_no: usize,
    indent: usize,
    content: String,
    is_comment: bool,
    has_leading_tab: bool,
}

/// Parses either JSON (when starting with `{`) or a clean YAML 1.2 core subset
/// into `serde_json::Value` with zero external YAML crate dependencies.
pub fn parse_yaml_or_json(src: &str) -> Result<Value> {
    let src = src.strip_prefix('\u{FEFF}').unwrap_or(src);
    let trimmed = src.trim_start();
    if trimmed.is_empty() {
        return Err(SongBoxError::InvalidArgument(
            "environment spec is empty".into(),
        ));
    }
    let json_err = if trimmed.starts_with('{') || trimmed.starts_with('[') {
        match serde_json::from_str::<Value>(trimmed) {
            Ok(v) => return Ok(v),
            Err(e) => Some(e),
        }
    } else {
        None
    };

    let normalized = src.replace("\r\n", "\n");
    let mut lines: Vec<YamlLine> = Vec::new();
    for (idx, raw) in normalized.split('\n').enumerate() {
        let line_no = idx + 1;
        let indent = raw.bytes().take_while(|&b| b == b' ').count();
        let rest = &raw[indent..];
        if rest.is_empty() {
            lines.push(YamlLine {
                line_no,
                indent,
                content: String::new(),
                is_comment: false,
                has_leading_tab: false,
            });
            continue;
        }
        let has_leading_tab = rest.starts_with('\t');
        let is_comment = rest.trim_start_matches('\t').starts_with('#');
        if !is_comment && indent == 0 && !has_leading_tab {
            let doc_marker = strip_inline_comment(rest);
            if doc_marker == "---" || doc_marker == "..." {
                continue;
            }
        }
        lines.push(YamlLine {
            line_no,
            indent,
            content: rest.to_string(),
            is_comment,
            has_leading_tab,
        });
    }

    let mut pos = 0usize;
    skip_blank_lines(&lines, &mut pos);
    if pos >= lines.len() {
        return Err(match json_err {
            Some(e) => SongBoxError::InvalidArgument(format!("invalid JSON spec: {e}")),
            None => SongBoxError::InvalidArgument("YAML spec contains no data".into()),
        });
    }
    if let Err(tab_err) = ensure_no_tab_indent(&lines[pos]) {
        return Err(match json_err {
            Some(e) => SongBoxError::InvalidArgument(format!("invalid JSON spec: {e}")),
            None => tab_err,
        });
    }
    let min_indent = lines[pos].indent;
    let val = match parse_yaml_block(&lines, &mut pos, min_indent) {
        Ok(v) => v,
        Err(yaml_err) => {
            return Err(match json_err {
                Some(e) => SongBoxError::InvalidArgument(format!("invalid JSON spec: {e}")),
                None => yaml_err,
            });
        }
    };
    skip_blank_lines(&lines, &mut pos);
    if pos < lines.len() {
        if let Err(tab_err) = ensure_no_tab_indent(&lines[pos]) {
            return Err(match json_err {
                Some(e) => SongBoxError::InvalidArgument(format!("invalid JSON spec: {e}")),
                None => tab_err,
            });
        }
        return Err(match json_err {
            Some(e) => SongBoxError::InvalidArgument(format!("invalid JSON spec: {e}")),
            None => SongBoxError::InvalidArgument(format!(
                "YAML line {}: unexpected trailing content `{}`",
                lines[pos].line_no,
                lines[pos].content.trim()
            )),
        });
    }
    Ok(val)
}

fn ensure_no_tab_indent(line: &YamlLine) -> Result<()> {
    if line.has_leading_tab {
        return Err(SongBoxError::InvalidArgument(format!(
            "YAML line {}: tab indentation is not supported; use spaces",
            line.line_no
        )));
    }
    Ok(())
}

fn skip_blank_lines(lines: &[YamlLine], pos: &mut usize) {
    while *pos < lines.len() && (lines[*pos].content.trim().is_empty() || lines[*pos].is_comment) {
        *pos += 1;
    }
}

fn strip_inline_comment(s: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut prev_ws = true;
    let mut it = s.char_indices().peekable();
    while let Some((idx, ch)) = it.next() {
        if let Some(q) = quote {
            if q == '"' {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    quote = None;
                }
            } else if ch == '\'' {
                if matches!(it.peek(), Some(&(_, '\''))) {
                    it.next();
                } else {
                    quote = None;
                }
            }
            prev_ws = false;
            continue;
        }
        match ch {
            '"' | '\'' => {
                quote = Some(ch);
                prev_ws = false;
            }
            '#' if prev_ws => return s[..idx].trim_end(),
            c if c.is_whitespace() => prev_ws = true,
            _ => prev_ws = false,
        }
    }
    s.trim_end()
}

fn is_seq_item(content: &str) -> bool {
    content == "-" || content.starts_with("- ")
}

fn split_yaml_mapping(content: &str) -> Option<(&str, &str)> {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut depth = 0usize;
    let chars: Vec<(usize, char)> = content.char_indices().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let (idx, ch) = chars[i];
        if let Some(q) = quote {
            if q == '"' {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    quote = None;
                }
            } else if ch == '\'' {
                if i + 1 < chars.len() && chars[i + 1].1 == '\'' {
                    i += 2;
                    continue;
                }
                quote = None;
            }
            i += 1;
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '[' | '{' => depth += 1,
            ']' | '}' => depth = depth.saturating_sub(1),
            ':' if depth == 0 => {
                let is_sep = i + 1 == chars.len() || chars[i + 1].1.is_whitespace();
                if is_sep {
                    let key = content[..idx].trim();
                    let val = if idx + 1 < content.len() {
                        content[idx + 1..].trim()
                    } else {
                        ""
                    };
                    if !key.is_empty() {
                        return Some((key, val));
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn parse_yaml_block(lines: &[YamlLine], pos: &mut usize, expected_indent: usize) -> Result<Value> {
    skip_blank_lines(lines, pos);
    if *pos >= lines.len() {
        return Ok(Value::Null);
    }
    let line = &lines[*pos];
    ensure_no_tab_indent(line)?;
    if line.indent < expected_indent {
        return Ok(Value::Null);
    }
    let stripped = strip_inline_comment(&line.content);
    if is_seq_item(stripped) {
        parse_yaml_seq(lines, pos, line.indent)
    } else if split_yaml_mapping(stripped).is_some() {
        parse_yaml_map(lines, pos, line.indent)
    } else {
        *pos += 1;
        let flow_cow = collect_flow_lines_if_needed(stripped, lines, pos, line.line_no)?;
        parse_yaml_scalar_or_flow(&flow_cow, line.line_no)
    }
}

fn scan_flow_state(
    s: &str,
    quote: &mut Option<char>,
    escaped: &mut bool,
    depth: &mut usize,
) {
    let mut it = s.chars().peekable();
    while let Some(ch) = it.next() {
        if let Some(q) = *quote {
            if q == '"' {
                if *escaped {
                    *escaped = false;
                } else if ch == '\\' {
                    *escaped = true;
                } else if ch == '"' {
                    *quote = None;
                }
            } else if ch == '\'' {
                if matches!(it.peek(), Some(&'\'')) {
                    it.next();
                } else {
                    *quote = None;
                }
            }
            continue;
        }
        match ch {
            '"' | '\'' => *quote = Some(ch),
            '[' | '{' => *depth = depth.saturating_add(1),
            ']' | '}' => *depth = depth.saturating_sub(1),
            _ => {}
        }
    }
}

fn collect_flow_lines_if_needed<'a>(
    first: &'a str,
    lines: &[YamlLine],
    pos: &mut usize,
    start_line_no: usize,
) -> Result<std::borrow::Cow<'a, str>> {
    let trimmed = first.trim_start();
    if !(trimmed.starts_with('[') || trimmed.starts_with('{')) {
        return Ok(std::borrow::Cow::Borrowed(first));
    }
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut depth = 0usize;
    scan_flow_state(first, &mut quote, &mut escaped, &mut depth);
    if quote.is_none() && depth == 0 {
        return Ok(std::borrow::Cow::Borrowed(first));
    }
    let mut buf = String::from(first);
    while *pos < lines.len() {
        skip_blank_lines(lines, pos);
        if *pos >= lines.len() {
            break;
        }
        ensure_no_tab_indent(&lines[*pos])?;
        let next_s = strip_inline_comment(&lines[*pos].content);
        *pos += 1;
        buf.push(' ');
        buf.push_str(next_s);
        scan_flow_state(next_s, &mut quote, &mut escaped, &mut depth);
        if quote.is_none() && depth == 0 {
            return Ok(std::borrow::Cow::Owned(buf));
        }
    }
    Err(SongBoxError::InvalidArgument(format!(
        "YAML line {start_line_no}: unterminated flow collection"
    )))
}

fn parse_yaml_seq(lines: &[YamlLine], pos: &mut usize, seq_indent: usize) -> Result<Value> {
    let mut arr: Vec<Value> = Vec::new();
    while *pos < lines.len() {
        skip_blank_lines(lines, pos);
        if *pos >= lines.len() {
            break;
        }
        ensure_no_tab_indent(&lines[*pos])?;
        if lines[*pos].indent < seq_indent {
            break;
        }
        if lines[*pos].indent > seq_indent {
            return Err(SongBoxError::InvalidArgument(format!(
                "YAML line {}: unexpected indentation inside sequence",
                lines[*pos].line_no
            )));
        }
        let line_no = lines[*pos].line_no;
        let raw_content = lines[*pos].content.clone();
        let content = strip_inline_comment(&raw_content);
        if !is_seq_item(content) {
            break;
        }
        if content == "-" {
            *pos += 1;
            skip_blank_lines(lines, pos);
            if *pos >= lines.len() {
                arr.push(Value::Null);
            } else {
                ensure_no_tab_indent(&lines[*pos])?;
                if lines[*pos].indent <= seq_indent {
                    arr.push(Value::Null);
                } else {
                    let child_indent = lines[*pos].indent;
                    arr.push(parse_yaml_block(lines, pos, child_indent)?);
                }
            }
            continue;
        }
        // Starts with "- "
        let after_dash_raw = &raw_content[1..];
        let extra_spaces = after_dash_raw.bytes().take_while(|&b| b == b' ').count();
        let item_indent = seq_indent + 1 + extra_spaces;
        let after_dash = strip_inline_comment(&after_dash_raw[extra_spaces..]);
        if let Some(style) = parse_block_scalar_indicator(after_dash) {
            *pos += 1;
            let text = collect_block_scalar(lines, pos, seq_indent, style)?;
            arr.push(Value::String(text));
        } else if let Some((raw_k, raw_v)) = split_yaml_mapping(after_dash) {
            // Compact mapping item inside sequence: `- key: val\n  other: val2`
            let mut map = Map::new();
            let k = parse_yaml_key(raw_k, line_no)?;
            *pos += 1;
            let v = if raw_v.is_empty() {
                skip_blank_lines(lines, pos);
                if *pos < lines.len() {
                    ensure_no_tab_indent(&lines[*pos])?;
                }
                if *pos < lines.len() && lines[*pos].indent > item_indent {
                    let ci = lines[*pos].indent;
                    parse_yaml_block(lines, pos, ci)?
                } else if *pos < lines.len()
                    && lines[*pos].indent == item_indent
                    && is_seq_item(strip_inline_comment(&lines[*pos].content))
                {
                    parse_yaml_seq(lines, pos, item_indent)?
                } else {
                    Value::Null
                }
            } else if let Some(style) = parse_block_scalar_indicator(raw_v) {
                Value::String(collect_block_scalar(lines, pos, item_indent, style)?)
            } else {
                let flow_cow = collect_flow_lines_if_needed(raw_v, lines, pos, line_no)?;
                parse_yaml_scalar_or_flow(&flow_cow, line_no)?
            };
            map.insert(k, v);
            // Parse any sibling keys at `item_indent`.
            loop {
                skip_blank_lines(lines, pos);
                if *pos >= lines.len() {
                    break;
                }
                ensure_no_tab_indent(&lines[*pos])?;
                if lines[*pos].indent < item_indent {
                    break;
                }
                if lines[*pos].indent > item_indent {
                    return Err(SongBoxError::InvalidArgument(format!(
                        "YAML line {}: unexpected indentation in compact sequence mapping",
                        lines[*pos].line_no
                    )));
                }
                let next_content = strip_inline_comment(&lines[*pos].content).to_string();
                if is_seq_item(&next_content) {
                    break;
                }
                let next_line_no = lines[*pos].line_no;
                let Some((nk_raw, nv_raw)) = split_yaml_mapping(&next_content) else {
                    return Err(SongBoxError::InvalidArgument(format!(
                        "YAML line {next_line_no}: expected mapping entry `key: value`"
                    )));
                };
                let nk = parse_yaml_key(nk_raw, next_line_no)?;
                *pos += 1;
                let nv = if nv_raw.is_empty() {
                    skip_blank_lines(lines, pos);
                    if *pos < lines.len() {
                        ensure_no_tab_indent(&lines[*pos])?;
                    }
                    if *pos < lines.len() && lines[*pos].indent > item_indent {
                        let ci = lines[*pos].indent;
                        parse_yaml_block(lines, pos, ci)?
                    } else if *pos < lines.len()
                        && lines[*pos].indent == item_indent
                        && is_seq_item(strip_inline_comment(&lines[*pos].content))
                    {
                        parse_yaml_seq(lines, pos, item_indent)?
                    } else {
                        Value::Null
                    }
                } else if let Some(style) = parse_block_scalar_indicator(nv_raw) {
                    Value::String(collect_block_scalar(lines, pos, item_indent, style)?)
                } else {
                    let flow_cow = collect_flow_lines_if_needed(nv_raw, lines, pos, next_line_no)?;
                    parse_yaml_scalar_or_flow(&flow_cow, next_line_no)?
                };
                map.insert(nk, nv);
            }
            arr.push(Value::Object(map));
        } else {
            *pos += 1;
            let flow_cow = collect_flow_lines_if_needed(after_dash, lines, pos, line_no)?;
            arr.push(parse_yaml_scalar_or_flow(&flow_cow, line_no)?);
        }
    }
    Ok(Value::Array(arr))
}

fn parse_yaml_map(lines: &[YamlLine], pos: &mut usize, map_indent: usize) -> Result<Value> {
    let mut map = Map::new();
    while *pos < lines.len() {
        skip_blank_lines(lines, pos);
        if *pos >= lines.len() {
            break;
        }
        ensure_no_tab_indent(&lines[*pos])?;
        if lines[*pos].indent < map_indent {
            break;
        }
        if lines[*pos].indent > map_indent {
            return Err(SongBoxError::InvalidArgument(format!(
                "YAML line {}: unexpected indentation inside mapping",
                lines[*pos].line_no
            )));
        }
        let line_no = lines[*pos].line_no;
        let content = strip_inline_comment(&lines[*pos].content).to_string();
        if is_seq_item(&content) {
            break;
        }
        let Some((raw_k, raw_v)) = split_yaml_mapping(&content) else {
            return Err(SongBoxError::InvalidArgument(format!(
                "YAML line {line_no}: expected `key: value`, got `{content}`"
            )));
        };
        let key = parse_yaml_key(raw_k, line_no)?;
        *pos += 1;
        let val = if raw_v.is_empty() {
            skip_blank_lines(lines, pos);
            if *pos < lines.len() {
                ensure_no_tab_indent(&lines[*pos])?;
            }
            if *pos < lines.len() && lines[*pos].indent > map_indent {
                let child_indent = lines[*pos].indent;
                parse_yaml_block(lines, pos, child_indent)?
            } else if *pos < lines.len()
                && lines[*pos].indent == map_indent
                && is_seq_item(strip_inline_comment(&lines[*pos].content))
            {
                // YAML allows block sequence lines flush with the parent mapping key indent.
                parse_yaml_seq(lines, pos, map_indent)?
            } else {
                Value::Null
            }
        } else if let Some(style) = parse_block_scalar_indicator(raw_v) {
            Value::String(collect_block_scalar(lines, pos, map_indent, style)?)
        } else {
            let flow_cow = collect_flow_lines_if_needed(raw_v, lines, pos, line_no)?;
            parse_yaml_scalar_or_flow(&flow_cow, line_no)?
        };
        map.insert(key, val);
    }
    Ok(Value::Object(map))
}

#[derive(Clone, Copy)]
enum BlockScalarStyle {
    LiteralClip,
    LiteralStrip,
    LiteralKeep,
    FoldedClip,
    FoldedStrip,
    FoldedKeep,
}

fn parse_block_scalar_indicator(s: &str) -> Option<BlockScalarStyle> {
    match s.trim() {
        "|" => Some(BlockScalarStyle::LiteralClip),
        "|-" => Some(BlockScalarStyle::LiteralStrip),
        "|+" => Some(BlockScalarStyle::LiteralKeep),
        ">" => Some(BlockScalarStyle::FoldedClip),
        ">-" => Some(BlockScalarStyle::FoldedStrip),
        ">+" => Some(BlockScalarStyle::FoldedKeep),
        _ => None,
    }
}

fn collect_block_scalar(
    lines: &[YamlLine],
    pos: &mut usize,
    parent_indent: usize,
    style: BlockScalarStyle,
) -> Result<String> {
    let mut collected: Vec<(usize, String)> = Vec::new();
    let mut first_content_indent: Option<usize> = None;
    let mut min_content_indent: Option<usize> = None;
    while *pos < lines.len() {
        let l = &lines[*pos];
        if l.content.is_empty() {
            collected.push((0, String::new()));
            *pos += 1;
            continue;
        }
        if l.indent <= parent_indent {
            if l.content.trim().is_empty() {
                collected.push((0, String::new()));
                *pos += 1;
                continue;
            }
            if l.has_leading_tab {
                ensure_no_tab_indent(l)?;
            }
            break;
        }
        if let Some(fci) = first_content_indent {
            if l.indent < fci && l.has_leading_tab {
                if l.content.trim().is_empty() {
                    collected.push((0, String::new()));
                    *pos += 1;
                    continue;
                }
                ensure_no_tab_indent(l)?;
            }
        } else {
            first_content_indent = Some(l.indent);
        }
        min_content_indent = Some(min_content_indent.map_or(l.indent, |m| m.min(l.indent)));
        collected.push((l.indent, l.content.clone()));
        *pos += 1;
    }
    let mut trailing_blanks = 0usize;
    while matches!(collected.last(), Some((_, s)) if s.is_empty()) {
        collected.pop();
        trailing_blanks += 1;
    }
    let base = min_content_indent.unwrap_or(parent_indent + 2);
    let mut out_lines: Vec<String> = Vec::with_capacity(collected.len());
    for (ind, txt) in collected {
        if txt.is_empty() {
            out_lines.push(String::new());
        } else {
            let pad = " ".repeat(ind.saturating_sub(base));
            out_lines.push(format!("{pad}{txt}"));
        }
    }
    let mut joined = match style {
        BlockScalarStyle::LiteralClip
        | BlockScalarStyle::LiteralStrip
        | BlockScalarStyle::LiteralKeep => out_lines.join("\n"),
        BlockScalarStyle::FoldedClip
        | BlockScalarStyle::FoldedStrip
        | BlockScalarStyle::FoldedKeep => {
            let mut acc = String::new();
            for (i, line) in out_lines.iter().enumerate() {
                if i > 0 {
                    if line.is_empty() || out_lines[i - 1].is_empty() {
                        acc.push('\n');
                    } else {
                        acc.push(' ');
                    }
                }
                acc.push_str(line);
            }
            acc
        }
    };
    match style {
        BlockScalarStyle::LiteralClip | BlockScalarStyle::FoldedClip => {
            if !joined.is_empty() {
                joined.push('\n');
            }
        }
        BlockScalarStyle::LiteralKeep | BlockScalarStyle::FoldedKeep => {
            if !joined.is_empty() {
                joined.push('\n');
            }
            for _ in 0..trailing_blanks {
                joined.push('\n');
            }
        }
        BlockScalarStyle::LiteralStrip | BlockScalarStyle::FoldedStrip => {}
    }
    Ok(joined)
}

fn parse_yaml_key(raw: &str, line_no: usize) -> Result<String> {
    let t = raw.trim();
    if t.starts_with('"') {
        let mut chars = t.chars();
        let s = parse_double_quoted(&mut chars, line_no)?;
        if chars.as_str().trim().is_empty() {
            return Ok(s);
        }
        return Err(SongBoxError::InvalidArgument(format!(
            "YAML line {line_no}: invalid quoted key `{t}`"
        )));
    }
    if t.starts_with('\'') {
        let mut chars = t.chars();
        let s = parse_single_quoted(&mut chars, line_no)?;
        if chars.as_str().trim().is_empty() {
            return Ok(s);
        }
        return Err(SongBoxError::InvalidArgument(format!(
            "YAML line {line_no}: invalid quoted key `{t}`"
        )));
    }
    Ok(t.to_string())
}

fn parse_yaml_scalar_or_flow(s: &str, line_no: usize) -> Result<Value> {
    let t = s.trim();
    if t.is_empty() {
        return Ok(Value::Null);
    }
    if t.starts_with('[') || t.starts_with('{') {
        let mut rest = t;
        let v = parse_flow_value(&mut rest, line_no)?;
        if !rest.trim().is_empty() {
            return Err(SongBoxError::InvalidArgument(format!(
                "YAML line {line_no}: unexpected trailing tokens `{}`",
                rest.trim()
            )));
        }
        return Ok(v);
    }
    if t.starts_with('"') {
        let mut chars = t.chars();
        let out = parse_double_quoted(&mut chars, line_no)?;
        if !chars.as_str().trim().is_empty() {
            return Err(SongBoxError::InvalidArgument(format!(
                "YAML line {line_no}: trailing characters after double-quoted string"
            )));
        }
        return Ok(Value::String(out));
    }
    if t.starts_with('\'') {
        let mut chars = t.chars();
        let out = parse_single_quoted(&mut chars, line_no)?;
        if !chars.as_str().trim().is_empty() {
            return Err(SongBoxError::InvalidArgument(format!(
                "YAML line {line_no}: trailing characters after single-quoted string"
            )));
        }
        return Ok(Value::String(out));
    }
    Ok(parse_plain_scalar(t))
}

fn parse_plain_scalar(t: &str) -> Value {
    match t {
        "null" | "Null" | "NULL" | "~" => Value::Null,
        "true" | "True" | "TRUE" => Value::Bool(true),
        "false" | "False" | "FALSE" => Value::Bool(false),
        _ => {
            if let Ok(i) = t.parse::<i64>() {
                return Value::Number(Number::from(i));
            }
            if let Ok(u) = t.parse::<u64>() {
                return Value::Number(Number::from(u));
            }
            if t.contains('.') || t.contains('e') || t.contains('E') {
                if let Ok(f) = t.parse::<f64>() {
                    if let Some(n) = Number::from_f64(f) {
                        return Value::Number(n);
                    }
                }
            }
            Value::String(t.to_string())
        }
    }
}

fn parse_single_quoted(chars: &mut std::str::Chars<'_>, line_no: usize) -> Result<String> {
    if chars.next() != Some('\'') {
        return Err(SongBoxError::InvalidArgument(format!(
            "YAML line {line_no}: expected opening single quote"
        )));
    }
    let mut out = String::new();
    while let Some(ch) = chars.next() {
        if ch == '\'' {
            if chars.clone().next() == Some('\'') {
                chars.next();
                out.push('\'');
            } else {
                return Ok(out);
            }
        } else {
            out.push(ch);
        }
    }
    Err(SongBoxError::InvalidArgument(format!(
        "YAML line {line_no}: unterminated single-quoted string"
    )))
}

fn parse_double_quoted(chars: &mut std::str::Chars<'_>, line_no: usize) -> Result<String> {
    if chars.next() != Some('"') {
        return Err(SongBoxError::InvalidArgument(format!(
            "YAML line {line_no}: expected opening double quote"
        )));
    }
    let mut out = String::new();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => return Ok(out),
            '\\' => match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('/') => out.push('/'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('b') => out.push('\u{0008}'),
                Some('f') => out.push('\u{000C}'),
                Some('u') => {
                    let mut hex = String::with_capacity(4);
                    for _ in 0..4 {
                        match chars.next() {
                            Some(h) => hex.push(h),
                            None => {
                                return Err(SongBoxError::InvalidArgument(format!(
                                    "YAML line {line_no}: truncated \\uXXXX escape"
                                )));
                            }
                        }
                    }
                    let code = u32::from_str_radix(&hex, 16).map_err(|_| {
                        SongBoxError::InvalidArgument(format!(
                            "YAML line {line_no}: invalid \\u{hex} escape"
                        ))
                    })?;
                    let c = char::from_u32(code).ok_or_else(|| {
                        SongBoxError::InvalidArgument(format!(
                            "YAML line {line_no}: invalid Unicode scalar U+{code:04X}"
                        ))
                    })?;
                    out.push(c);
                }
                Some(other) => {
                    return Err(SongBoxError::InvalidArgument(format!(
                        "YAML line {line_no}: unsupported escape `\\{other}`"
                    )));
                }
                None => {
                    return Err(SongBoxError::InvalidArgument(format!(
                        "YAML line {line_no}: unterminated escape sequence"
                    )));
                }
            },
            other => out.push(other),
        }
    }
    Err(SongBoxError::InvalidArgument(format!(
        "YAML line {line_no}: unterminated double-quoted string"
    )))
}

fn parse_flow_value(rest: &mut &str, line_no: usize) -> Result<Value> {
    *rest = rest.trim_start();
    if let Some(after) = rest.strip_prefix('[') {
        *rest = after;
        let mut arr = Vec::new();
        loop {
            *rest = rest.trim_start();
            if let Some(tail) = rest.strip_prefix(']') {
                *rest = tail;
                return Ok(Value::Array(arr));
            }
            arr.push(parse_flow_value(rest, line_no)?);
            *rest = rest.trim_start();
            if let Some(tail) = rest.strip_prefix(',') {
                *rest = tail;
            } else if let Some(tail) = rest.strip_prefix(']') {
                *rest = tail;
                return Ok(Value::Array(arr));
            } else {
                return Err(SongBoxError::InvalidArgument(format!(
                    "YAML line {line_no}: expected `,` or `]` in flow sequence"
                )));
            }
        }
    }
    if let Some(after) = rest.strip_prefix('{') {
        *rest = after;
        let mut map = Map::new();
        loop {
            *rest = rest.trim_start();
            if let Some(tail) = rest.strip_prefix('}') {
                *rest = tail;
                return Ok(Value::Object(map));
            }
            let key = parse_flow_key(rest, line_no)?;
            *rest = rest.trim_start();
            let Some(after_colon) = rest.strip_prefix(':') else {
                return Err(SongBoxError::InvalidArgument(format!(
                    "YAML line {line_no}: expected `:` after key `{key}` in flow mapping"
                )));
            };
            *rest = after_colon;
            let val = parse_flow_value(rest, line_no)?;
            map.insert(key, val);
            *rest = rest.trim_start();
            if let Some(tail) = rest.strip_prefix(',') {
                *rest = tail;
            } else if let Some(tail) = rest.strip_prefix('}') {
                *rest = tail;
                return Ok(Value::Object(map));
            } else {
                return Err(SongBoxError::InvalidArgument(format!(
                    "YAML line {line_no}: expected `,` or `}}` in flow mapping"
                )));
            }
        }
    }
    if rest.starts_with('"') {
        let mut chars = rest.chars();
        let s = parse_double_quoted(&mut chars, line_no)?;
        *rest = chars.as_str();
        return Ok(Value::String(s));
    }
    if rest.starts_with('\'') {
        let mut chars = rest.chars();
        let s = parse_single_quoted(&mut chars, line_no)?;
        *rest = chars.as_str();
        return Ok(Value::String(s));
    }
    let end = rest
        .find(|c: char| matches!(c, ',' | ']' | '}'))
        .unwrap_or(rest.len());
    let token = rest[..end].trim();
    *rest = &rest[end..];
    Ok(parse_plain_scalar(token))
}

fn parse_flow_key(rest: &mut &str, line_no: usize) -> Result<String> {
    *rest = rest.trim_start();
    if rest.starts_with('"') {
        let mut chars = rest.chars();
        let s = parse_double_quoted(&mut chars, line_no)?;
        *rest = chars.as_str();
        return Ok(s);
    }
    if rest.starts_with('\'') {
        let mut chars = rest.chars();
        let s = parse_single_quoted(&mut chars, line_no)?;
        *rest = chars.as_str();
        return Ok(s);
    }
    let end = rest
        .find(|c: char| matches!(c, ':' | ',' | '}' | ']'))
        .unwrap_or(rest.len());
    let k = rest[..end].trim();
    if k.is_empty() {
        return Err(SongBoxError::InvalidArgument(format!(
            "YAML line {line_no}: empty key in flow mapping"
        )));
    }
    *rest = &rest[end..];
    Ok(k.to_string())
}

// ============================================================================
// Static Validation & Operand Resolution
// ============================================================================

fn is_valid_ident(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_lowercase() => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn is_valid_scenario_name(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

#[derive(Debug, Clone)]
enum ResolvedOperand {
    LitInt(i64),
    LitBool(bool),
    LitStr(String),
    StateField {
        field: String,
        ty: FieldType,
    },
    Arg {
        param: String,
        ty: FieldType,
    },
    RowCol {
        binding: String,
        table: String,
        col: String,
        ty: FieldType,
    },
    TableCell {
        table: String,
        key: String,
        col: String,
        ty: FieldType,
    },
    Milestone(String),
    MemfsStr(String),
    RandomRange(i64),
    ClockMs,
}

impl ResolvedOperand {
    fn field_type(&self) -> FieldType {
        match self {
            ResolvedOperand::LitInt(_)
            | ResolvedOperand::RandomRange(_)
            | ResolvedOperand::ClockMs => FieldType::Int,
            ResolvedOperand::LitBool(_) | ResolvedOperand::Milestone(_) => FieldType::Bool,
            ResolvedOperand::LitStr(_) | ResolvedOperand::MemfsStr(_) => FieldType::Str,
            ResolvedOperand::StateField { ty, .. }
            | ResolvedOperand::Arg { ty, .. }
            | ResolvedOperand::RowCol { ty, .. }
            | ResolvedOperand::TableCell { ty, .. } => *ty,
        }
    }

    fn emit_mbt(&self, ctx: &EmitCtx) -> String {
        self.emit_mbt_with_recv("self", ctx)
    }

    fn emit_mbt_with_recv(&self, recv: &str, ctx: &EmitCtx) -> String {
        match self {
            ResolvedOperand::LitInt(n) => format!("{n}L"),
            ResolvedOperand::LitBool(b) => {
                if *b {
                    "true".to_string()
                } else {
                    "false".to_string()
                }
            }
            ResolvedOperand::LitStr(s) => mbt_str_lit(s),
            ResolvedOperand::StateField { field, .. } => format!("{recv}.st_{field}"),
            ResolvedOperand::Arg { param, .. } => format!("arg_{param}"),
            ResolvedOperand::RowCol {
                binding,
                table,
                col,
                ..
            } => format!("{recv}.tbl_{table}[idx_{binding}].col_{col}"),
            ResolvedOperand::TableCell {
                table,
                key,
                col,
                ty,
            } => {
                let k_lit = mbt_str_lit(key);
                let def = ty.default_mbt_literal();
                format!("get_cell_{table}_{col}({recv}.tbl_{table}, {k_lit}, {def})")
            }
            ResolvedOperand::Milestone(m) => {
                format!("{recv}.dfa.has_milestone({})", mbt_str_lit(m))
            }
            ResolvedOperand::MemfsStr(path) => {
                if ctx.has_memfs {
                    format!(
                        "match (fx.fs_read)({}) {{ Some(s) => s; None => \"\" }}",
                        mbt_str_lit(path)
                    )
                } else {
                    "\"\"".to_string()
                }
            }
            ResolvedOperand::RandomRange(n) => {
                if ctx.has_rng {
                    format!("(((fx.random_u64)() % {}UL).reinterpret_as_int64())", *n as u64)
                } else {
                    "0L".to_string()
                }
            }
            ResolvedOperand::ClockMs => {
                if ctx.has_clock {
                    "(fx.now_ms)()".to_string()
                } else {
                    "0L".to_string()
                }
            }
        }
    }
}

struct EmitCtx {
    has_clock: bool,
    has_rng: bool,
    has_memfs: bool,
}

struct SchemaIndex<'a> {
    state_map: HashMap<&'a str, &'a StateFieldSpec>,
    table_map: HashMap<&'a str, &'a TableSpec>,
    col_maps: HashMap<&'a str, HashMap<&'a str, &'a ColumnSpec>>,
}

impl<'a> SchemaIndex<'a> {
    fn build(spec: &'a EnvSpec) -> Self {
        let mut state_map = HashMap::new();
        for f in &spec.state {
            state_map.insert(f.name.as_str(), f);
        }
        let mut table_map = HashMap::new();
        let mut col_maps = HashMap::new();
        for t in &spec.tables {
            table_map.insert(t.name.as_str(), t);
            let mut cm = HashMap::new();
            for c in &t.columns {
                cm.insert(c.name.as_str(), c);
            }
            col_maps.insert(t.name.as_str(), cm);
        }
        Self {
            state_map,
            table_map,
            col_maps,
        }
    }

    fn resolve_operand(
        &self,
        v: &Value,
        params: Option<&HashMap<&str, &ParamSpec>>,
        bindings: Option<&HashMap<&str, &RowBindingSpec>>,
        ctx_desc: &str,
    ) -> Result<ResolvedOperand> {
        match v {
            Value::Bool(b) => Ok(ResolvedOperand::LitBool(*b)),
            Value::Number(n) => {
                let i = n.as_i64().ok_or_else(|| {
                    SongBoxError::InvalidArgument(format!(
                        "{ctx_desc}: floating-point literal `{n}` is not supported; use integer"
                    ))
                })?;
                Ok(ResolvedOperand::LitInt(i))
            }
            Value::String(s) => {
                if let Some(escaped) = s.strip_prefix("$$") {
                    return Ok(ResolvedOperand::LitStr(format!("${escaped}")));
                }
                let Some(ref_str) = s.strip_prefix('$') else {
                    return Ok(ResolvedOperand::LitStr(s.clone()));
                };
                if ref_str == "clock_ms" {
                    return Ok(ResolvedOperand::ClockMs);
                }
                if let Some(bound_s) = ref_str.strip_prefix("random_range.") {
                    let n = bound_s.parse::<i64>().ok().filter(|&v| v >= 1).ok_or_else(|| {
                        SongBoxError::InvalidArgument(format!(
                            "{ctx_desc}: `$random_range.<N>` requires an integer N in 1..={} (got `{bound_s}`)",
                            i64::MAX
                        ))
                    })?;
                    return Ok(ResolvedOperand::RandomRange(n));
                }
                if let Some(path) = ref_str.strip_prefix("memfs.") {
                    if path.is_empty() {
                        return Err(SongBoxError::InvalidArgument(format!(
                            "{ctx_desc}: empty memfs reference `$memfs.`"
                        )));
                    }
                    return Ok(ResolvedOperand::MemfsStr(path.to_string()));
                }
                if let Some(m) = ref_str.strip_prefix("milestone.") {
                    if m.is_empty() {
                        return Err(SongBoxError::InvalidArgument(format!(
                            "{ctx_desc}: empty milestone reference `$milestone.`"
                        )));
                    }
                    return Ok(ResolvedOperand::Milestone(m.to_string()));
                }
                if let Some(field) = ref_str.strip_prefix("state.") {
                    let f = self.state_map.get(field).ok_or_else(|| {
                        SongBoxError::InvalidArgument(format!(
                            "{ctx_desc}: unknown state field `$state.{field}`"
                        ))
                    })?;
                    return Ok(ResolvedOperand::StateField {
                        field: f.name.clone(),
                        ty: f.field_type,
                    });
                }
                if let Some(param) = ref_str.strip_prefix("arg.") {
                    let pm = params.ok_or_else(|| {
                        SongBoxError::InvalidArgument(format!(
                            "{ctx_desc}: `$arg.{param}` is only valid inside a tool"
                        ))
                    })?;
                    let p = pm.get(param).ok_or_else(|| {
                        SongBoxError::InvalidArgument(format!(
                            "{ctx_desc}: unknown tool param `$arg.{param}`"
                        ))
                    })?;
                    return Ok(ResolvedOperand::Arg {
                        param: p.name.clone(),
                        ty: p.param_type,
                    });
                }
                if let Some(rest) = ref_str.strip_prefix("table.") {
                    let Some((table, after_table)) = rest.split_once('.') else {
                        return Err(SongBoxError::InvalidArgument(format!(
                            "{ctx_desc}: malformed `$table.<table>.<key>.<col>` reference `{s}`"
                        )));
                    };
                    let Some((key, col)) = after_table.rsplit_once('.') else {
                        return Err(SongBoxError::InvalidArgument(format!(
                            "{ctx_desc}: malformed `$table.<table>.<key>.<col>` reference `{s}`"
                        )));
                    };
                    if table.is_empty() || key.is_empty() || col.is_empty() {
                        return Err(SongBoxError::InvalidArgument(format!(
                            "{ctx_desc}: malformed `$table.<table>.<key>.<col>` reference `{s}`"
                        )));
                    }
                    let cm = self.col_maps.get(table).ok_or_else(|| {
                        SongBoxError::InvalidArgument(format!(
                            "{ctx_desc}: unknown table `{table}` in `{s}`"
                        ))
                    })?;
                    let c = cm.get(col).ok_or_else(|| {
                        SongBoxError::InvalidArgument(format!(
                            "{ctx_desc}: unknown column `{col}` in table `{table}`"
                        ))
                    })?;
                    return Ok(ResolvedOperand::TableCell {
                        table: table.to_string(),
                        key: key.to_string(),
                        col: col.to_string(),
                        ty: c.field_type,
                    });
                }
                if let Some((bind_name, col)) = ref_str.split_once('.') {
                    if let Some(bm) = bindings {
                        if let Some(rb) = bm.get(bind_name) {
                            let cm = self.col_maps.get(rb.table.as_str()).ok_or_else(|| {
                                SongBoxError::InvalidArgument(format!(
                                    "{ctx_desc}: unknown table `{}` for binding `{bind_name}`",
                                    rb.table
                                ))
                            })?;
                            let c = cm.get(col).ok_or_else(|| {
                                SongBoxError::InvalidArgument(format!(
                                    "{ctx_desc}: unknown column `{col}` in bound table `{}`",
                                    rb.table
                                ))
                            })?;
                            return Ok(ResolvedOperand::RowCol {
                                binding: rb.binding.clone(),
                                table: rb.table.clone(),
                                col: c.name.clone(),
                                ty: c.field_type,
                            });
                        }
                        if bind_name == "row" && bm.len() == 1 {
                            let rb = bm.values().next().unwrap();
                            let cm = self.col_maps.get(rb.table.as_str()).unwrap();
                            let c = cm.get(col).ok_or_else(|| {
                                SongBoxError::InvalidArgument(format!(
                                    "{ctx_desc}: unknown column `{col}` in bound table `{}`",
                                    rb.table
                                ))
                            })?;
                            return Ok(ResolvedOperand::RowCol {
                                binding: rb.binding.clone(),
                                table: rb.table.clone(),
                                col: c.name.clone(),
                                ty: c.field_type,
                            });
                        }
                    }
                }
                Err(SongBoxError::InvalidArgument(format!(
                    "{ctx_desc}: unknown reference `{s}`"
                )))
            }
            other => Err(SongBoxError::InvalidArgument(format!(
                "{ctx_desc}: unsupported operand value `{other}`"
            ))),
        }
    }

    fn resolve_condition(
        &self,
        cond: &ConditionSpec,
        params: Option<&HashMap<&str, &ParamSpec>>,
        bindings: Option<&HashMap<&str, &RowBindingSpec>>,
        ctx_desc: &str,
    ) -> Result<(ResolvedOperand, CompareOp, ResolvedOperand)> {
        let left = self.resolve_operand(&cond.left, params, bindings, ctx_desc)?;
        let right = self.resolve_operand(&cond.right, params, bindings, ctx_desc)?;
        if left.field_type() != right.field_type() {
            return Err(SongBoxError::InvalidArgument(format!(
                "{ctx_desc}: type mismatch between `{}` ({:?}) and `{}` ({:?})",
                cond.left,
                left.field_type(),
                cond.right,
                right.field_type()
            )));
        }
        if cond.op.is_ordering() && left.field_type() != FieldType::Int {
            return Err(SongBoxError::InvalidArgument(format!(
                "{ctx_desc}: ordering operator {:?} requires int operands",
                cond.op
            )));
        }
        Ok((left, cond.op, right))
    }
}

impl EnvSpec {
    pub fn from_yaml_or_json(src: &str) -> Result<Self> {
        let val = parse_yaml_or_json(src)?;
        let spec: EnvSpec = serde_json::from_value(val)
            .map_err(|e| SongBoxError::InvalidArgument(format!("invalid EnvSpec: {e}")))?;
        spec.validate()?;
        Ok(spec)
    }

    pub fn validate(&self) -> Result<()> {
        if self.name.trim().is_empty() {
            return Err(SongBoxError::InvalidArgument(
                "env spec `name` must not be empty".into(),
            ));
        }
        if self.memory_max_pages < 2 || self.memory_max_pages > 256 {
            return Err(SongBoxError::InvalidArgument(format!(
                "memory_max_pages ({}) must be in 2..=256",
                self.memory_max_pages
            )));
        }
        for cap in &self.capabilities {
            if !ALLOWED_CAPABILITIES.contains(&cap.as_str()) {
                return Err(SongBoxError::InvalidArgument(format!(
                    "unsupported capability `{cap}`; allowed: {}",
                    ALLOWED_CAPABILITIES.join(", ")
                )));
            }
        }
        if self.scenarios.is_empty() {
            return Err(SongBoxError::InvalidArgument(
                "env spec must define at least one scenario".into(),
            ));
        }
        if self.tools.is_empty() {
            return Err(SongBoxError::InvalidArgument(
                "env spec must define at least one tool".into(),
            ));
        }

        let mut state_names = HashSet::new();
        for f in &self.state {
            if !is_valid_ident(&f.name) {
                return Err(SongBoxError::InvalidArgument(format!(
                    "invalid state field name `{}`; expected ASCII snake_case",
                    f.name
                )));
            }
            if !state_names.insert(f.name.as_str()) {
                return Err(SongBoxError::InvalidArgument(format!(
                    "duplicate state field `{}`",
                    f.name
                )));
            }
            if !f.field_type.matches_value(&f.default) {
                return Err(SongBoxError::InvalidArgument(format!(
                    "state field `{}` default `{}` does not match type {:?}",
                    f.name, f.default, f.field_type
                )));
            }
            if !f.enum_values.is_empty() {
                if f.field_type != FieldType::Str {
                    return Err(SongBoxError::InvalidArgument(format!(
                        "state field `{}` enum_values require type `str`",
                        f.name
                    )));
                }
                if let Some(ds) = f.default.as_str() {
                    if !f.enum_values.iter().any(|e| e == ds) {
                        return Err(SongBoxError::InvalidArgument(format!(
                            "state field `{}` default `{ds}` not in enum_values",
                            f.name
                        )));
                    }
                }
            }
        }

        let mut table_names = HashSet::new();
        for t in &self.tables {
            if !is_valid_ident(&t.name) {
                return Err(SongBoxError::InvalidArgument(format!(
                    "invalid table name `{}`; expected ASCII snake_case",
                    t.name
                )));
            }
            if !table_names.insert(t.name.as_str()) {
                return Err(SongBoxError::InvalidArgument(format!(
                    "duplicate table `{}`",
                    t.name
                )));
            }
            let mut col_names = HashSet::new();
            let mut key_col_ty = None;
            for c in &t.columns {
                if !is_valid_ident(&c.name) {
                    return Err(SongBoxError::InvalidArgument(format!(
                        "invalid column name `{}` in table `{}`",
                        c.name, t.name
                    )));
                }
                if !col_names.insert(c.name.as_str()) {
                    return Err(SongBoxError::InvalidArgument(format!(
                        "duplicate column `{}` in table `{}`",
                        c.name, t.name
                    )));
                }
                if !c.field_type.matches_value(&c.default) {
                    return Err(SongBoxError::InvalidArgument(format!(
                        "column `{}.{}` default `{}` does not match type {:?}",
                        t.name, c.name, c.default, c.field_type
                    )));
                }
                if !c.enum_values.is_empty() {
                    if c.field_type != FieldType::Str {
                        return Err(SongBoxError::InvalidArgument(format!(
                            "column `{}.{}` enum_values require type `str`",
                            t.name, c.name
                        )));
                    }
                    if let Some(ds) = c.default.as_str() {
                        if !c.enum_values.iter().any(|e| e == ds) {
                            return Err(SongBoxError::InvalidArgument(format!(
                                "column `{}.{}` default `{ds}` not in enum_values",
                                t.name, c.name
                            )));
                        }
                    }
                }
                if c.name == t.key_field {
                    key_col_ty = Some(c.field_type);
                }
            }
            if key_col_ty != Some(FieldType::Str) {
                return Err(SongBoxError::InvalidArgument(format!(
                    "table `{}` key_field `{}` must exist and have type `str`",
                    t.name, t.key_field
                )));
            }
            validate_rows(t, &t.rows, &format!("table `{}`", t.name))?;
        }

        let idx = SchemaIndex::build(self);

        let mut scenario_names = HashSet::new();
        for sc in &self.scenarios {
            if !is_valid_scenario_name(&sc.name) {
                return Err(SongBoxError::InvalidArgument(format!(
                    "invalid scenario name `{}`",
                    sc.name
                )));
            }
            if !scenario_names.insert(sc.name.as_str()) {
                return Err(SongBoxError::InvalidArgument(format!(
                    "duplicate scenario `{}`",
                    sc.name
                )));
            }
            for (k, v) in &sc.state_overrides {
                let f = idx.state_map.get(k.as_str()).ok_or_else(|| {
                    SongBoxError::InvalidArgument(format!(
                        "scenario `{}` overrides unknown state field `{k}`",
                        sc.name
                    ))
                })?;
                if !f.field_type.matches_value(v) {
                    return Err(SongBoxError::InvalidArgument(format!(
                        "scenario `{}` override `{k}` value `{v}` does not match type {:?}",
                        sc.name, f.field_type
                    )));
                }
                if !f.enum_values.is_empty() {
                    if let Some(sv) = v.as_str() {
                        if !f.enum_values.iter().any(|e| e == sv) {
                            return Err(SongBoxError::InvalidArgument(format!(
                                "scenario `{}` override `{k}` value `{sv}` not in enum_values",
                                sc.name
                            )));
                        }
                    }
                }
            }
            for (tname, rows) in &sc.table_rows {
                let t = idx.table_map.get(tname.as_str()).ok_or_else(|| {
                    SongBoxError::InvalidArgument(format!(
                        "scenario `{}` references unknown table `{tname}`",
                        sc.name
                    ))
                })?;
                validate_rows(t, rows, &format!("scenario `{}` table `{tname}`", sc.name))?;
            }
            for (tname, pkeys) in &sc.protected_keys {
                let t = idx.table_map.get(tname.as_str()).ok_or_else(|| {
                    SongBoxError::InvalidArgument(format!(
                        "scenario `{}` protected_keys references unknown table `{tname}`",
                        sc.name
                    ))
                })?;
                let effective_rows = sc.table_rows.get(tname.as_str()).unwrap_or(&t.rows);
                for pk in pkeys {
                    let exists = effective_rows
                        .iter()
                        .any(|r| r.get(&t.key_field).and_then(Value::as_str) == Some(pk.as_str()));
                    if !exists {
                        return Err(SongBoxError::InvalidArgument(format!(
                            "scenario `{}` protected_keys references missing key `{pk}` in table `{tname}`",
                            sc.name
                        )));
                    }
                }
            }
            for (k, v) in &sc.init_response {
                if k == "scenario" {
                    return Err(SongBoxError::InvalidArgument(format!(
                        "scenario `{}` init_response cannot use reserved key `scenario`",
                        sc.name
                    )));
                }
                idx.resolve_operand(
                    v,
                    None,
                    None,
                    &format!("scenario `{}` init_response.{k}", sc.name),
                )?;
            }
            for (i, g) in sc.goals.iter().enumerate() {
                let (l, _, r) = idx.resolve_condition(
                    g,
                    None,
                    None,
                    &format!("scenario `{}` goals[{i}]", sc.name),
                )?;
                if matches!(l, ResolvedOperand::RandomRange(_))
                    || matches!(r, ResolvedOperand::RandomRange(_))
                {
                    return Err(SongBoxError::InvalidArgument(format!(
                        "scenario `{}` goals[{i}]: $random_range is not allowed in pure verifier assertions",
                        sc.name
                    )));
                }
            }
            for (i, h) in sc.anti_hallucination.iter().enumerate() {
                let (l, _, r) = idx.resolve_condition(
                    h,
                    None,
                    None,
                    &format!("scenario `{}` anti_hallucination[{i}]", sc.name),
                )?;
                if matches!(l, ResolvedOperand::RandomRange(_))
                    || matches!(r, ResolvedOperand::RandomRange(_))
                {
                    return Err(SongBoxError::InvalidArgument(format!(
                        "scenario `{}` anti_hallucination[{i}]: $random_range is not allowed in pure verifier assertions",
                        sc.name
                    )));
                }
            }
        }

        let mut tool_names = HashSet::new();
        for tool in &self.tools {
            if !is_valid_ident(&tool.name) {
                return Err(SongBoxError::InvalidArgument(format!(
                    "invalid tool name `{}`; expected ASCII snake_case",
                    tool.name
                )));
            }
            if !tool_names.insert(tool.name.as_str()) {
                return Err(SongBoxError::InvalidArgument(format!(
                    "duplicate tool `{}`",
                    tool.name
                )));
            }
            let mut param_map: HashMap<&str, &ParamSpec> = HashMap::new();
            for p in &tool.params {
                if !is_valid_ident(&p.name) {
                    return Err(SongBoxError::InvalidArgument(format!(
                        "invalid param name `{}` in tool `{}`",
                        p.name, tool.name
                    )));
                }
                if param_map.insert(p.name.as_str(), p).is_some() {
                    return Err(SongBoxError::InvalidArgument(format!(
                        "duplicate param `{}` in tool `{}`",
                        p.name, tool.name
                    )));
                }
                if let Some(ref def) = p.default {
                    if !p.param_type.matches_value(def) {
                        return Err(SongBoxError::InvalidArgument(format!(
                            "tool `{}` param `{}` default `{def}` does not match type {:?}",
                            tool.name, p.name, p.param_type
                        )));
                    }
                }
                if !p.enum_values.is_empty() {
                    if p.param_type != FieldType::Str {
                        return Err(SongBoxError::InvalidArgument(format!(
                            "tool `{}` param `{}` enum_values require type `str`",
                            tool.name, p.name
                        )));
                    }
                    if let Some(ds) = p.default.as_ref().and_then(Value::as_str) {
                        if !p.enum_values.iter().any(|e| e == ds) {
                            return Err(SongBoxError::InvalidArgument(format!(
                                "tool `{}` param `{}` default `{ds}` not in enum_values",
                                tool.name, p.name
                            )));
                        }
                    }
                }
            }
            let mut binding_map: HashMap<&str, &RowBindingSpec> = HashMap::new();
            for b in &tool.bind_rows {
                if !is_valid_ident(&b.binding) {
                    return Err(SongBoxError::InvalidArgument(format!(
                        "invalid binding name `{}` in tool `{}`",
                        b.binding, tool.name
                    )));
                }
                if !idx.table_map.contains_key(b.table.as_str()) {
                    return Err(SongBoxError::InvalidArgument(format!(
                        "tool `{}` bind_rows references unknown table `{}`",
                        tool.name, b.table
                    )));
                }
                let kp = param_map.get(b.key_arg.as_str()).ok_or_else(|| {
                    SongBoxError::InvalidArgument(format!(
                        "tool `{}` bind_rows key_arg `{}` is not a declared param",
                        tool.name, b.key_arg
                    ))
                })?;
                if kp.param_type != FieldType::Str {
                    return Err(SongBoxError::InvalidArgument(format!(
                        "tool `{}` bind_rows key_arg `{}` must have type `str`",
                        tool.name, b.key_arg
                    )));
                }
                if binding_map.insert(b.binding.as_str(), b).is_some() {
                    return Err(SongBoxError::InvalidArgument(format!(
                        "duplicate row binding `{}` in tool `{}`",
                        b.binding, tool.name
                    )));
                }
            }

            // Compliance gates without bound-row refs run BEFORE bind_rows (preserving zero-leak R1).
            // Gates referencing `$<binding>.<col>` / `$row.<col>` run right after bind_rows.
            for (i, gate) in tool.compliance_gates.iter().enumerate() {
                let ctx = format!("tool `{}` compliance_gates[{i}]", tool.name);
                if gate.require.is_none() && gate.require_any.is_empty() {
                    return Err(SongBoxError::InvalidArgument(format!(
                        "{ctx}: must specify `require` or `require_any`"
                    )));
                }
                let _ = gate_uses_row_binding(gate, &idx, &param_map, &binding_map, &ctx)?;
            }
            for (i, pre) in tool.preconditions.iter().enumerate() {
                let ctx = format!("tool `{}` preconditions[{i}]", tool.name);
                if pre.require.is_none() && pre.require_any.is_empty() {
                    return Err(SongBoxError::InvalidArgument(format!(
                        "{ctx}: must specify `require` or `require_any`"
                    )));
                }
                if let Some(ref c) = pre.require {
                    idx.resolve_condition(c, Some(&param_map), Some(&binding_map), &ctx)?;
                }
                for c in &pre.require_any {
                    idx.resolve_condition(c, Some(&param_map), Some(&binding_map), &ctx)?;
                }
            }
            for (i, mut_spec) in tool.mutations.iter().enumerate() {
                let ctx = format!("tool `{}` mutations[{i}]", tool.name);
                let target_op = idx.resolve_operand(
                    &Value::String(mut_spec.target.clone()),
                    None,
                    Some(&binding_map),
                    &ctx,
                )?;
                if !matches!(
                    target_op,
                    ResolvedOperand::StateField { .. }
                        | ResolvedOperand::RowCol { .. }
                        | ResolvedOperand::TableCell { .. }
                ) {
                    return Err(SongBoxError::InvalidArgument(format!(
                        "{ctx}: target `{}` must be $state.<f>, $<binding>.<c>, or $table.<table>.<key>.<c>",
                        mut_spec.target
                    )));
                }
                match &target_op {
                    ResolvedOperand::RowCol { table, col, .. }
                    | ResolvedOperand::TableCell { table, col, .. } => {
                        let tbl = idx.table_map[table.as_str()];
                        if col == &tbl.key_field {
                            return Err(SongBoxError::InvalidArgument(format!(
                                "{ctx}: cannot mutate primary key column `{}` of table `{}`",
                                tbl.key_field, tbl.name
                            )));
                        }
                    }
                    _ => {}
                }
                let val_op = idx.resolve_operand(
                    &mut_spec.value,
                    Some(&param_map),
                    Some(&binding_map),
                    &ctx,
                )?;
                if mut_spec.op == MutationOp::Set {
                    if target_op.field_type() != val_op.field_type() {
                        return Err(SongBoxError::InvalidArgument(format!(
                            "{ctx}: cannot assign {:?} to `{}` ({:?})",
                            val_op.field_type(),
                            mut_spec.target,
                            target_op.field_type()
                        )));
                    }
                    if let ResolvedOperand::LitStr(ref s) = val_op {
                        let enums = target_enum_values(&idx, &target_op);
                        if !enums.is_empty() && !enums.iter().any(|e| e == s) {
                            return Err(SongBoxError::InvalidArgument(format!(
                                "{ctx}: literal `{s}` not in enum_values for `{}`",
                                mut_spec.target
                            )));
                        }
                    }
                } else if target_op.field_type() != FieldType::Int
                    || val_op.field_type() != FieldType::Int
                {
                    return Err(SongBoxError::InvalidArgument(format!(
                        "{ctx}: {:?} requires int target and int value",
                        mut_spec.op
                    )));
                }
            }
            for (i, eff) in tool.host_effects.iter().enumerate() {
                let ctx = format!("tool `{}` host_effects[{i}]", tool.name);
                match eff {
                    HostEffectSpec::EmitOutbox { topic, fields } => {
                        if topic.is_empty() {
                            return Err(SongBoxError::InvalidArgument(format!(
                                "{ctx}: outbox topic must not be empty"
                            )));
                        }
                        for (k, v) in fields {
                            idx.resolve_operand(
                                v,
                                Some(&param_map),
                                Some(&binding_map),
                                &format!("{ctx}.fields.{k}"),
                            )?;
                        }
                    }
                    HostEffectSpec::MemfsWrite { path, content } => {
                        if path.is_empty() {
                            return Err(SongBoxError::InvalidArgument(format!(
                                "{ctx}: memfs path must not be empty"
                            )));
                        }
                        idx.resolve_operand(
                            content,
                            Some(&param_map),
                            Some(&binding_map),
                            &format!("{ctx}.content"),
                        )?;
                    }
                    HostEffectSpec::HttpStub {
                        endpoint, query, ..
                    } => {
                        if endpoint.is_empty() {
                            return Err(SongBoxError::InvalidArgument(format!(
                                "{ctx}: http_stub endpoint must not be empty"
                            )));
                        }
                        for (k, v) in query {
                            idx.resolve_operand(
                                v,
                                Some(&param_map),
                                Some(&binding_map),
                                &format!("{ctx}.query.{k}"),
                            )?;
                        }
                    }
                }
            }
            let mut resp_keys: HashSet<&str> = tool.response.keys().map(String::as_str).collect();
            for (k, v) in &tool.response {
                if k == "tool" || k == "prune_branch" {
                    return Err(SongBoxError::InvalidArgument(format!(
                        "tool `{}` response cannot use reserved key `{k}`",
                        tool.name
                    )));
                }
                idx.resolve_operand(
                    v,
                    Some(&param_map),
                    Some(&binding_map),
                    &format!("tool `{}` response.{k}", tool.name),
                )?;
            }
            for (i, eff) in tool.host_effects.iter().enumerate() {
                if let HostEffectSpec::HttpStub {
                    response_key: Some(ref rkey),
                    ..
                } = eff
                {
                    let ctx = format!("tool `{}` host_effects[{i}]", tool.name);
                    if rkey.is_empty() {
                        return Err(SongBoxError::InvalidArgument(format!(
                            "{ctx}: http_stub response_key must not be empty"
                        )));
                    }
                    if rkey == "tool" || rkey == "prune_branch" {
                        return Err(SongBoxError::InvalidArgument(format!(
                            "{ctx}: http_stub response_key cannot use reserved key `{rkey}`"
                        )));
                    }
                    if !resp_keys.insert(rkey.as_str()) {
                        return Err(SongBoxError::InvalidArgument(format!(
                            "{ctx}: duplicate response key `{rkey}` in tool `{}`",
                            tool.name
                        )));
                    }
                }
            }
        }
        Ok(())
    }

    pub fn render_sources(&self) -> Result<GeneratedEnvSources> {
        self.validate()?;
        Ok(GeneratedEnvSources {
            env_core_mbt: self.render_env_core_mbt()?,
            custom_env_mbt: self.render_custom_env_mbt(),
            custom_env_moon_pkg: self.render_custom_env_moon_pkg(),
            skill_md: self.render_skill_md(),
        })
    }

    fn render_custom_env_moon_pkg(&self) -> String {
        format!(
            "import {{\n  \"moonbitlang/core/json\",\n  \"songbox/sdk/env_core\",\n  \"songbox/sdk/host_bus\",\n  \"songbox/sdk/sdk\",\n}}\n\npkgtype(kind: \"foreign_library\")\n\noptions(\n  link: {{\n    \"wasm\": {{\n      \"export-memory-name\": \"memory\",\n      \"heap-start-address\": 65536,\n      \"memory-limits\": {{ \"min\": 2, \"max\": {} }},\n    }},\n  }},\n)\n",
            self.memory_max_pages
        )
    }

    fn render_skill_md(&self) -> String {
        let mut out = String::new();
        writeln!(out, "---").unwrap();
        writeln!(out, "name: {}", yaml_quote(&self.name)).unwrap();
        writeln!(out, "version: {}", yaml_quote(&self.version)).unwrap();
        let desc = if self.description.is_empty() {
            format!("Declarative SongBox environment: {}", self.name)
        } else {
            self.description
                .replace("\r\n", " ")
                .replace(['\r', '\n'], " ")
        };
        writeln!(out, "description: {}", yaml_quote(&desc)).unwrap();
        writeln!(out, "capabilities:").unwrap();
        for cap in &self.capabilities {
            writeln!(out, "  - {cap}").unwrap();
        }
        if !self.compliance_rules.is_empty() {
            writeln!(out, "compliance_rules:").unwrap();
            for rule in &self.compliance_rules {
                writeln!(out, "  - id: {}", yaml_quote(&rule.id)).unwrap();
                writeln!(
                    out,
                    "    description: {}",
                    yaml_quote(
                        &rule
                            .description
                            .replace("\r\n", " ")
                            .replace(['\r', '\n'], " ")
                    )
                )
                .unwrap();
            }
        }
        writeln!(out, "---\n").unwrap();
        writeln!(out, "# {}\n", self.name).unwrap();
        if !self.description.is_empty() {
            let body_desc = self.description.replace("\r\n", "\n").replace('\r', "\n");
            writeln!(out, "{body_desc}\n").unwrap();
        }
        writeln!(out, "## Tools\n").unwrap();
        for tool in &self.tools {
            let mut props = Map::new();
            let mut required = Vec::new();
            for p in &tool.params {
                let mut prop_obj = Map::new();
                prop_obj.insert(
                    "type".to_string(),
                    Value::String(p.param_type.json_schema_type().to_string()),
                );
                if !p.enum_values.is_empty() {
                    prop_obj.insert(
                        "enum".to_string(),
                        Value::Array(
                            p.enum_values
                                .iter()
                                .map(|s| Value::String(s.clone()))
                                .collect(),
                        ),
                    );
                }
                props.insert(p.name.clone(), Value::Object(prop_obj));
                if p.required && p.default.is_none() {
                    required.push(Value::String(p.name.clone()));
                }
            }
            let schema = serde_json::json!({
                "type": "object",
                "properties": props,
                "required": required,
            });
            let tdesc = tool
                .description
                .replace("\r\n", " ")
                .replace(['\r', '\n'], " ");
            writeln!(
                out,
                "- `{}`: `{}` — {}",
                tool.name,
                schema,
                if tdesc.is_empty() {
                    tool.name.as_str()
                } else {
                    tdesc.as_str()
                }
            )
            .unwrap();
        }
        out
    }

    fn render_custom_env_mbt(&self) -> String {
        let mut out = String::new();
        out.push_str(
            r#"///|
/// Generated SongBox Core Wasm foreign_library ABI wrapper.

///|
let env_ref : Ref[@env_core.EnvState?] = Ref(None)

///|
let live_fx : @env_core.HostEffects = {
  now_ms: @host_bus.now_ms,
  random_u64: @host_bus.random_u64,
  http_call: @host_bus.http_call_semantic,
  fs_read: @host_bus.fs_read_string,
  fs_write: @host_bus.fs_write_string,
  emit_outbox: @host_bus.emit_outbox,
}

///|
fn write_out_or_overflow(
  status : Int32,
  bytes : Bytes,
  prune_branch? : Bool = false,
) -> Int32 {
  if bytes.length() >= @sdk.OUT_BUF_CAP {
    @sdk.commit_overflow_bytes(status, bytes, prune_branch=prune_branch)
  } else {
    @sdk.write_output_bytes(status, bytes, prune_branch=prune_branch)
  }
}

///|
#export_name("guest_alloc")
pub fn guest_alloc(size : Int32) -> Int32 {
  @sdk.abi_alloc(size)
}

///|
#export_name("guest_free")
pub fn guest_free(ptr : Int32, size : Int32) -> Unit {
  @sdk.abi_free(ptr, size)
}

///|
#export_name("guest_init")
pub fn guest_init(ptr : Int32, len : Int32) -> Int32 {
  @sdk.abi_reset_header()
"#,
        );
        let default_scenario = mbt_str_lit(&self.scenarios[0].name);
        writeln!(out, "  let mut scenario = {default_scenario}").unwrap();
        out.push_str(
            r#"  let mut short_circuit = true
  if len > 0 {
    let is_empty_obj = (len == 2 &&
      @sdk.mem_load8_u(ptr) == 123 &&
      @sdk.mem_load8_u(ptr + 1) == 125) ||
      (len == 1 && @sdk.mem_load8_u(ptr) == 0x80)
    if !is_empty_obj {
      let raw = @sdk.read_payload_utf8(ptr, len)
      let parsed = @json.parse(raw, reject_duplicate_keys=true) catch {
        _ => {
          let err_len = @sdk.write_compact_error_to_mem(
            @sdk.OUT_BUF_BASE,
            @sdk.OUT_BUF_CAP,
            "PROTOCOL_ERROR",
            "guest_init",
            "invalid_json",
          )
          return @sdk.commit_mmio_output(@sdk.STATUS_PROTOCOL_ERR, err_len)
        }
      }
      match parsed {
        Json::Object(m) => {
          for k, _ in m {
            if k != "scenario" && k != "short_circuit_on_violation" {
              let err_len = @sdk.write_compact_error_to_mem(
                @sdk.OUT_BUF_BASE,
                @sdk.OUT_BUF_CAP,
                "PROTOCOL_ERROR",
                "guest_init",
                "unknown_init_config_key",
              )
              return @sdk.commit_mmio_output(@sdk.STATUS_PROTOCOL_ERR, err_len)
            }
          }
          match m.get("scenario") {
            Some(Json::Null) | None => ()
            Some(Json::String(s)) => scenario = s
            Some(_) => {
              let err_len = @sdk.write_compact_error_to_mem(
                @sdk.OUT_BUF_BASE,
                @sdk.OUT_BUF_CAP,
                "PROTOCOL_ERROR",
                "guest_init",
                "invalid_scenario",
              )
              return @sdk.commit_mmio_output(@sdk.STATUS_PROTOCOL_ERR, err_len)
            }
          }
          match m.get("short_circuit_on_violation") {
            Some(Json::Null) | None => ()
            Some(Json::True) => short_circuit = true
            Some(Json::False) => short_circuit = false
            Some(_) => {
              let err_len = @sdk.write_compact_error_to_mem(
                @sdk.OUT_BUF_BASE,
                @sdk.OUT_BUF_CAP,
                "PROTOCOL_ERROR",
                "guest_init",
                "invalid_short_circuit_on_violation",
              )
              return @sdk.commit_mmio_output(@sdk.STATUS_PROTOCOL_ERR, err_len)
            }
          }
        }
        _ => {
          let err_len = @sdk.write_compact_error_to_mem(
            @sdk.OUT_BUF_BASE,
            @sdk.OUT_BUF_CAP,
            "PROTOCOL_ERROR",
            "guest_init",
            "init_config_must_be_object",
          )
          return @sdk.commit_mmio_output(@sdk.STATUS_PROTOCOL_ERR, err_len)
        }
      }
    }
  }
  match @env_core.EnvState::init_scenario(scenario, live_fx, short_circuit=short_circuit) {
    Ok((state, init_bytes)) => {
      env_ref.val = Some(state)
      write_out_or_overflow(@sdk.STATUS_OK, init_bytes)
    }
    Err(msg) => {
      let err_len = @sdk.write_compact_error_to_mem(
        @sdk.OUT_BUF_BASE,
        @sdk.OUT_BUF_CAP,
        "PROTOCOL_ERROR",
        "guest_init",
        msg,
      )
      @sdk.commit_mmio_output(@sdk.STATUS_PROTOCOL_ERR, err_len)
    }
  }
}

///|
#export_name("guest_step")
pub fn guest_step(ptr : Int32, len : Int32) -> Int32 {
  let state = match env_ref.val {
    Some(s) => s
    None => {
"#,
        );
        writeln!(
            out,
            "      match @env_core.EnvState::init_scenario({default_scenario}, live_fx) {{"
        )
        .unwrap();
        out.push_str(
            r#"        Ok((s, _)) => {
          env_ref.val = Some(s)
          s
        }
        Err(msg) => {
          let err_len = @sdk.write_compact_error_to_mem(
            @sdk.OUT_BUF_BASE,
            @sdk.OUT_BUF_CAP,
            "PROTOCOL_ERROR",
            "guest_step",
            msg,
          )
          return @sdk.commit_mmio_output(@sdk.STATUS_PROTOCOL_ERR, err_len)
        }
      }
    }
  }
  let raw = @sdk.read_payload_utf8(ptr, len)
  let (status, out_bytes, prune) = state.exec_step(raw, live_fx)
  write_out_or_overflow(status, out_bytes, prune_branch=prune)
}

///|
#export_name("guest_verify")
pub fn guest_verify(_ptr : Int32, _len : Int32) -> Int32 {
  let state = match env_ref.val {
    Some(s) => s
    None => {
      let err_len = @sdk.write_compact_error_to_mem(
        @sdk.OUT_BUF_BASE,
        @sdk.OUT_BUF_CAP,
        "UNINITIALIZED",
        "guest_verify",
        "call guest_init",
      )
      return @sdk.commit_mmio_output(@sdk.STATUS_PROTOCOL_ERR, err_len)
    }
  }
  let (status, out_bytes, prune) = state.verify_bytes(live_fx)
  write_out_or_overflow(status, out_bytes, prune_branch=prune)
}

///|
#export_name("guest_canonical_state")
pub fn guest_canonical_state() -> Int32 {
  match env_ref.val {
    Some(s) => {
      let out_len = s.write_canonical_to_mem(
        @sdk.OUT_BUF_BASE,
        @sdk.OUT_BUF_CAP,
      )
      if out_len >= @sdk.OUT_BUF_CAP {
        return @sdk.commit_overflow_bytes(
          @sdk.STATUS_OK,
          s.encode_canonical_bytes(),
        )
      }
      @sdk.commit_mmio_output(@sdk.STATUS_OK, out_len)
    }
    None => @sdk.commit_mmio_output(@sdk.STATUS_OK, 0)
  }
}
"#,
        );
        out
    }

    fn render_env_core_mbt(&self) -> Result<String> {
        let idx = SchemaIndex::build(self);
        let ctx = EmitCtx {
            has_clock: self.capabilities.iter().any(|c| c == "clock"),
            has_rng: self.capabilities.iter().any(|c| c == "rng"),
            has_memfs: self.capabilities.iter().any(|c| c == "memfs"),
        };
        let mut out = String::new();
        // Emit table row structs and lookup helpers.
        for t in &self.tables {
            writeln!(out, "\n///|").unwrap();
            writeln!(out, "pub(all) struct Row_{} {{", t.name).unwrap();
            for c in &t.columns {
                writeln!(out, "  mut col_{} : {}", c.name, c.field_type.mbt_type()).unwrap();
            }
            writeln!(out, "}}").unwrap();

            writeln!(out, "\n///|").unwrap();
            writeln!(
                out,
                "fn clone_row_{}(r : Row_{}) -> Row_{} {{",
                t.name, t.name, t.name
            )
            .unwrap();
            writeln!(out, "  {{").unwrap();
            for c in &t.columns {
                writeln!(out, "    col_{}: r.col_{},", c.name, c.name).unwrap();
            }
            writeln!(out, "  }}").unwrap();
            writeln!(out, "}}").unwrap();

            writeln!(out, "\n///|").unwrap();
            writeln!(
                out,
                "fn find_row_{}(rows : Array[Row_{}], key : String) -> Int32 {{",
                t.name, t.name
            )
            .unwrap();
            writeln!(out, "  for i = 0; i < rows.length(); i = i + 1 {{").unwrap();
            writeln!(out, "    if rows[i].col_{} == key {{ return i }}", t.key_field).unwrap();
            writeln!(out, "  }}").unwrap();
            writeln!(out, "  -1").unwrap();
            writeln!(out, "}}").unwrap();
        }
        let mut cell_helpers = String::new();

        // Emit EnvState struct.
        writeln!(out, "\n///|").unwrap();
        writeln!(out, "pub(all) struct EnvState {{").unwrap();
        writeln!(out, "  scenario : String").unwrap();
        for f in &self.state {
            writeln!(out, "  mut st_{} : {}", f.name, f.field_type.mbt_type()).unwrap();
            if f.protected {
                writeln!(out, "  init_st_{} : {}", f.name, f.field_type.mbt_type()).unwrap();
            }
        }
        for t in &self.tables {
            writeln!(out, "  tbl_{} : Array[Row_{}]", t.name, t.name).unwrap();
            writeln!(out, "  init_tbl_{} : Array[Row_{}]", t.name, t.name).unwrap();
            writeln!(out, "  prot_{} : Array[String]", t.name).unwrap();
        }
        writeln!(out, "  dfa : @sdk.ComplianceDFA").unwrap();
        writeln!(out, "}}").unwrap();

        // Emit EnvState::init_scenario.
        writeln!(out, "\n///|").unwrap();
        writeln!(
            out,
            "pub fn EnvState::init_scenario(\n  scenario : String,\n  fx : HostEffects,\n  short_circuit? : Bool = true,\n) -> Result[(EnvState, Bytes), String] {{"
        )
        .unwrap();
        writeln!(out, "  ignore(fx)").unwrap();
        writeln!(out, "  match scenario {{").unwrap();
        for sc in &self.scenarios {
            writeln!(out, "    {} => {{", mbt_str_lit(&sc.name)).unwrap();
            for t in &self.tables {
                let rows = sc.table_rows.get(&t.name).unwrap_or(&t.rows);
                writeln!(out, "      let rows_{} : Array[Row_{}] = [", t.name, t.name).unwrap();
                for row in rows {
                    writeln!(out, "        {{").unwrap();
                    for c in &t.columns {
                        let rv = row.get(&c.name).unwrap_or(&c.default);
                        writeln!(out, "          col_{}: {},", c.name, mbt_value_lit(rv, c.field_type)).unwrap();
                    }
                    writeln!(out, "        }},").unwrap();
                }
                writeln!(out, "      ]").unwrap();
                writeln!(out, "      let init_rows_{} : Array[Row_{}] = []", t.name, t.name).unwrap();
                writeln!(
                    out,
                    "      for r in rows_{} {{ init_rows_{}.push(clone_row_{}(r)) }}",
                    t.name, t.name, t.name
                )
                .unwrap();
                let prot = sc.protected_keys.get(&t.name);
                writeln!(out, "      let prot_keys_{} : Array[String] = [", t.name).unwrap();
                if let Some(pkeys) = prot {
                    for pk in pkeys {
                        writeln!(out, "        {},", mbt_str_lit(pk)).unwrap();
                    }
                }
                writeln!(out, "      ]").unwrap();
            }
            writeln!(out, "      let state : EnvState = {{").unwrap();
            writeln!(out, "        scenario: {},", mbt_str_lit(&sc.name)).unwrap();
            for f in &self.state {
                let fv = sc.state_overrides.get(&f.name).unwrap_or(&f.default);
                let lit = mbt_value_lit(fv, f.field_type);
                writeln!(out, "        st_{}: {lit},", f.name).unwrap();
                if f.protected {
                    writeln!(out, "        init_st_{}: {lit},", f.name).unwrap();
                }
            }
            for t in &self.tables {
                writeln!(out, "        tbl_{}: rows_{},", t.name, t.name).unwrap();
                writeln!(out, "        init_tbl_{}: init_rows_{},", t.name, t.name).unwrap();
                writeln!(out, "        prot_{}: prot_keys_{},", t.name, t.name).unwrap();
            }
            writeln!(
                out,
                "        dfa: @sdk.ComplianceDFA::new(short_circuit_on_violation=short_circuit),"
            )
            .unwrap();
            writeln!(out, "      }}").unwrap();
            writeln!(out, "      ignore(state)").unwrap();
            writeln!(out, "      let ibuf = Buffer(capacity=160)").unwrap();
            if sc.init_response.contains_key("ok") {
                out.push_str(
                    r#"      @sdk.write_raw_ascii(ibuf, b"{\"scenario\":")
"#,
                );
            } else {
                out.push_str(
                    r#"      @sdk.write_raw_ascii(ibuf, b"{\"ok\":true,\"scenario\":")
"#,
                );
            }
            writeln!(
                out,
                "      @sdk.write_json_str_utf8(ibuf, {})",
                mbt_str_lit(&sc.name)
            )
            .unwrap();
            for (k, v) in &sc.init_response {
                let op = idx.resolve_operand(v, None, None, "init_response")?;
                emit_json_kv(&mut out, "      ", "ibuf", k, &op, "state", &ctx);
            }
            writeln!(out, "      ibuf.write_byte(b'}}')").unwrap();
            writeln!(out, "      Ok((state, ibuf.to_bytes()))").unwrap();
            writeln!(out, "    }}").unwrap();
        }
        writeln!(out, "    _ => Err(\"invalid_scenario\")").unwrap();
        writeln!(out, "  }}").unwrap();
        writeln!(out, "}}").unwrap();

        // Emit EnvState::exec_step.
        writeln!(out, "\n///|").unwrap();
        writeln!(
            out,
            "pub fn EnvState::exec_step(\n  self : EnvState,\n  raw_json : String,\n  fx : HostEffects,\n) -> (Int32, Bytes, Bool) {{"
        )
        .unwrap();
        writeln!(out, "  ignore(fx)").unwrap();
        writeln!(
            out,
            "  let root = @json.parse(raw_json, reject_duplicate_keys=true, preserve_number_repr=true) catch {{"
        )
        .unwrap();
        writeln!(
            out,
            "    _ => return (@sdk.STATUS_PROTOCOL_ERR, @sdk.format_compact_error_utf8(\"PROTOCOL_ERROR\", \"unknown\", \"invalid_json\"), false)"
        )
        .unwrap();
        writeln!(out, "  }}").unwrap();
        writeln!(out, "  let obj = match root {{").unwrap();
        writeln!(out, "    Json::Object(m) => m").unwrap();
        writeln!(
            out,
            "    _ => return (@sdk.STATUS_PROTOCOL_ERR, @sdk.format_compact_error_utf8(\"PROTOCOL_ERROR\", \"unknown\", \"action_must_be_object\"), false)"
        )
        .unwrap();
        writeln!(out, "  }}").unwrap();
        writeln!(out, "  let action_name = match get_str(obj, \"action\") {{").unwrap();
        writeln!(out, "    Some(s) => s").unwrap();
        writeln!(
            out,
            "    None => return (@sdk.STATUS_PROTOCOL_ERR, @sdk.format_compact_error_utf8(\"PROTOCOL_ERROR\", \"unknown\", \"missing_action_field\"), false)"
        )
        .unwrap();
        writeln!(out, "  }}").unwrap();
        writeln!(out, "  let args = match obj.get(\"args\") {{").unwrap();
        writeln!(out, "    Some(Json::Object(m)) => m").unwrap();
        writeln!(out, "    Some(Json::Null) => Map([])").unwrap();
        writeln!(out, "    None => obj").unwrap();
        writeln!(
            out,
            "    _ => return (@sdk.STATUS_PROTOCOL_ERR, @sdk.format_compact_error_utf8(\"PROTOCOL_ERROR\", action_name, \"args_must_be_object\"), false)"
        )
        .unwrap();
        writeln!(out, "  }}").unwrap();
        writeln!(out, "  ignore(args)").unwrap();
        writeln!(out, "  match action_name {{").unwrap();

        for tool in &self.tools {
            let mut param_map: HashMap<&str, &ParamSpec> = HashMap::new();
            for p in &tool.params {
                param_map.insert(p.name.as_str(), p);
            }
            let mut binding_map: HashMap<&str, &RowBindingSpec> = HashMap::new();
            for b in &tool.bind_rows {
                binding_map.insert(b.binding.as_str(), b);
            }
            writeln!(out, "    {} => {{", mbt_str_lit(&tool.name)).unwrap();

            // 1. Parse and validate tool arguments first so compliance gates may reference $arg.*.
            for p in &tool.params {
                let extractor = match p.param_type {
                    FieldType::Str => "get_str",
                    FieldType::Int => "get_i64",
                    FieldType::Bool => "get_bool",
                };
                if let Some(ref def) = p.default {
                    let def_lit = mbt_value_lit(def, p.param_type);
                    writeln!(
                        out,
                        "      let arg_{} : {} = match {extractor}(args, {}) {{ Some(v) => v; None => {def_lit} }}",
                        p.name,
                        p.param_type.mbt_type(),
                        mbt_str_lit(&p.name)
                    )
                    .unwrap();
                } else if p.required {
                    writeln!(
                        out,
                        "      let arg_{} : {} = match {extractor}(args, {}) {{ Some(v) => v; None => return (@sdk.STATUS_PROTOCOL_ERR, @sdk.format_compact_error_utf8(\"PROTOCOL_ERROR\", action_name, {}), false) }}",
                        p.name,
                        p.param_type.mbt_type(),
                        mbt_str_lit(&p.name),
                        mbt_str_lit(&format!("missing_or_invalid_{}", p.name))
                    )
                    .unwrap();
                } else {
                    writeln!(
                        out,
                        "      let arg_{} : {} = match {extractor}(args, {}) {{ Some(v) => v; None => {} }}",
                        p.name,
                        p.param_type.mbt_type(),
                        mbt_str_lit(&p.name),
                        p.param_type.default_mbt_literal()
                    )
                    .unwrap();
                }
                if !p.enum_values.is_empty() && p.param_type == FieldType::Str {
                    let allowed_list: Vec<String> =
                        p.enum_values.iter().map(|s| mbt_str_lit(s)).collect();
                    writeln!(
                        out,
                        "      if !str_contains([{}], arg_{}) {{ return (@sdk.STATUS_PROTOCOL_ERR, @sdk.format_compact_error_utf8(\"PROTOCOL_ERROR\", action_name, {}), false) }}",
                        allowed_list.join(", "),
                        p.name,
                        mbt_str_lit(&format!("invalid_enum_{}", p.name))
                    )
                    .unwrap();
                }
                writeln!(out, "      ignore(arg_{})", p.name).unwrap();
            }

            // 2. Record ComplianceDFA transition after argument validation so PROTOCOL_ERR never drifts step_idx.
            writeln!(out, "      self.dfa.record_transition(action_name)").unwrap();
            // Evaluate ComplianceDFA milestones and non-row-binding gates BEFORE bind_rows.
            for rm in &tool.require_milestones {
                let (milestone, rule_id, reason) = rm.parts();
                writeln!(
                    out,
                    "      if !self.dfa.has_milestone({}) {{ let _v = self.dfa.record_violation({}, action_name, {}); let prune = self.dfa.should_prune(); return (@sdk.STATUS_COMPLIANCE_VIOLATION, compliance_err_bytes({}, action_name, {}, prune), prune) }}",
                    mbt_str_lit(milestone),
                    mbt_str_lit(rule_id),
                    mbt_str_lit(&reason),
                    mbt_str_lit(rule_id),
                    mbt_str_lit(&reason)
                )
                .unwrap();
            }
            let mut post_bind_gates = Vec::new();
            for (gi, gate) in tool.compliance_gates.iter().enumerate() {
                let gctx = format!("tool `{}` compliance_gates[{gi}]", tool.name);
                let uses_row =
                    gate_uses_row_binding(gate, &idx, &param_map, &binding_map, &gctx)?;
                if uses_row {
                    post_bind_gates.push(gate);
                } else {
                    let expr = emit_gate_expr(
                        &idx,
                        gate.require.as_ref(),
                        &gate.require_any,
                        Some(&param_map),
                        None,
                        &ctx,
                    )?;
                    let sev = gate.severity.as_deref().unwrap_or("critical");
                    writeln!(
                        out,
                        "      if !({expr}) {{ let _v = self.dfa.record_violation({}, action_name, {}, severity={}); let prune = self.dfa.should_prune(); return (@sdk.STATUS_COMPLIANCE_VIOLATION, compliance_err_bytes({}, action_name, {}, prune), prune) }}",
                        mbt_str_lit(&gate.rule_id),
                        mbt_str_lit(&gate.reason),
                        mbt_str_lit(sev),
                        mbt_str_lit(&gate.rule_id),
                        mbt_str_lit(&gate.reason)
                    )
                    .unwrap();
                }
            }

            // 3. Bind table rows.
            for b in &tool.bind_rows {
                writeln!(
                    out,
                    "      let idx_{} = find_row_{}(self.tbl_{}, arg_{})",
                    b.binding, b.table, b.table, b.key_arg
                )
                .unwrap();
                writeln!(
                    out,
                    "      if idx_{} < 0 {{ return (@sdk.STATUS_DOMAIN_ERR, @sdk.format_compact_error_utf8(\"NOT_FOUND\", action_name, {}), false) }}",
                    b.binding,
                    mbt_str_lit(&format!("{} not found", b.table))
                )
                .unwrap();
                writeln!(out, "      ignore(idx_{})", b.binding).unwrap();
            }

            // 3b. Evaluate ComplianceDFA gates that reference bound table rows.
            for gate in post_bind_gates {
                let expr = emit_gate_expr(
                    &idx,
                    gate.require.as_ref(),
                    &gate.require_any,
                    Some(&param_map),
                    Some(&binding_map),
                    &ctx,
                )?;
                let sev = gate.severity.as_deref().unwrap_or("critical");
                writeln!(
                    out,
                    "      if !({expr}) {{ let _v = self.dfa.record_violation({}, action_name, {}, severity={}); let prune = self.dfa.should_prune(); return (@sdk.STATUS_COMPLIANCE_VIOLATION, compliance_err_bytes({}, action_name, {}, prune), prune) }}",
                    mbt_str_lit(&gate.rule_id),
                    mbt_str_lit(&gate.reason),
                    mbt_str_lit(sev),
                    mbt_str_lit(&gate.rule_id),
                    mbt_str_lit(&gate.reason)
                )
                .unwrap();
            }

            // 4. Preconditions.
            for pre in &tool.preconditions {
                let expr = emit_gate_expr(
                    &idx,
                    pre.require.as_ref(),
                    &pre.require_any,
                    Some(&param_map),
                    Some(&binding_map),
                    &ctx,
                )?;
                writeln!(
                    out,
                    "      if !({expr}) {{ return (@sdk.STATUS_DOMAIN_ERR, @sdk.format_compact_error_utf8(\"PRECONDITION_FAILED\", action_name, {}), false) }}",
                    mbt_str_lit(&pre.error)
                )
                .unwrap();
            }

            // 5. HttpStub effects run BEFORE mutations so stub misses leave state untouched.
            let mut http_res_idx = 0usize;
            for eff in &tool.host_effects {
                if let HostEffectSpec::HttpStub {
                    endpoint,
                    query,
                    response_key,
                } = eff
                {
                    writeln!(out, "      let qbuf_{http_res_idx} = Buffer(capacity=96)").unwrap();
                    writeln!(out, "      qbuf_{http_res_idx}.write_byte(b'{{')").unwrap();
                    for (qi, (k, v)) in query.iter().enumerate() {
                        if qi > 0 {
                            writeln!(out, "      qbuf_{http_res_idx}.write_byte(b',')").unwrap();
                        }
                        let op = idx.resolve_operand(
                            v,
                            Some(&param_map),
                            Some(&binding_map),
                            "http_stub.query",
                        )?;
                        let v_expr = op.emit_mbt(&ctx);
                        writeln!(
                            out,
                            "      @sdk.write_json_str_utf8(qbuf_{http_res_idx}, {})",
                            mbt_str_lit(k)
                        )
                        .unwrap();
                        writeln!(out, "      qbuf_{http_res_idx}.write_byte(b':')").unwrap();
                        emit_json_val(
                            &mut out,
                            "      ",
                            &format!("qbuf_{http_res_idx}"),
                            op.field_type(),
                            &v_expr,
                        );
                    }
                    writeln!(out, "      qbuf_{http_res_idx}.write_byte(b'}}')").unwrap();
                    writeln!(
                        out,
                        "      let qstr_{http_res_idx} = @utf8.decode_lossy(qbuf_{http_res_idx}.to_bytes()[:])"
                    )
                    .unwrap();
                    writeln!(
                        out,
                        "      let http_resp_{http_res_idx} = match (fx.http_call)({}, qstr_{http_res_idx}) {{ Ok(s) => s; Err(e) => return (@sdk.STATUS_DOMAIN_ERR, @sdk.format_compact_error_utf8(\"HTTP_STUB_ERROR\", action_name, e), false) }}",
                        mbt_str_lit(endpoint)
                    )
                    .unwrap();
                    if response_key.is_none() {
                        writeln!(out, "      ignore(http_resp_{http_res_idx})").unwrap();
                    }
                    http_res_idx += 1;
                }
            }

            // 6. All-or-nothing atomic mutations (Phase 6a preflight -> Phase 6b apply/rollback).
            struct ResolvedMutation {
                op: MutationOp,
                target_str: String,
                target: ResolvedOperand,
                val: ResolvedOperand,
                v_expr: String,
                enums: Vec<String>,
                needs_enum_check: bool,
                deferred_enum: bool,
            }
            fn operand_depends_on_targets(val: &ResolvedOperand, prior: &[&ResolvedOperand]) -> bool {
                prior.iter().any(|t| match (val, t) {
                    (
                        ResolvedOperand::StateField { field: vf, .. },
                        ResolvedOperand::StateField { field: tf, .. },
                    ) => vf == tf,
                    (
                        ResolvedOperand::RowCol { table: vt, col: vc, .. }
                        | ResolvedOperand::TableCell { table: vt, col: vc, .. },
                        ResolvedOperand::RowCol { table: tt, col: tc, .. }
                        | ResolvedOperand::TableCell { table: tt, col: tc, .. },
                    ) => vt == tt && vc == tc,
                    _ => false,
                })
            }
            fn mutation_lvalue(mi: usize, target: &ResolvedOperand) -> String {
                match target {
                    ResolvedOperand::StateField { field, .. } => format!("self.st_{field}"),
                    ResolvedOperand::RowCol {
                        binding,
                        table,
                        col,
                        ..
                    } => format!("self.tbl_{table}[idx_{binding}].col_{col}"),
                    ResolvedOperand::TableCell { table, col, .. } => {
                        format!("self.tbl_{table}[midx_{mi}].col_{col}")
                    }
                    _ => unreachable!(),
                }
            }
            let mut resolved_muts: Vec<ResolvedMutation> = Vec::with_capacity(tool.mutations.len());
            for mut_spec in &tool.mutations {
                let target = idx.resolve_operand(
                    &Value::String(mut_spec.target.clone()),
                    None,
                    Some(&binding_map),
                    "mutation.target",
                )?;
                let val = idx.resolve_operand(
                    &mut_spec.value,
                    Some(&param_map),
                    Some(&binding_map),
                    "mutation.value",
                )?;
                let v_expr = val.emit_mbt(&ctx);
                let enums = if mut_spec.op == MutationOp::Set
                    && !matches!(val, ResolvedOperand::LitStr(_))
                {
                    target_enum_values(&idx, &target).to_vec()
                } else {
                    Vec::new()
                };
                let needs_enum_check = !enums.is_empty();
                let deferred_enum = if needs_enum_check {
                    let prior_targets: Vec<&ResolvedOperand> =
                        resolved_muts.iter().map(|rm| &rm.target).collect();
                    operand_depends_on_targets(&val, &prior_targets)
                } else {
                    false
                };
                resolved_muts.push(ResolvedMutation {
                    op: mut_spec.op,
                    target_str: mut_spec.target.clone(),
                    target,
                    val,
                    v_expr,
                    enums,
                    needs_enum_check,
                    deferred_enum,
                });
            }
            // Phase 6a: Pre-validate all TableCell row lookups & non-dependent enum constraints.
            for (mi, rm) in resolved_muts.iter().enumerate() {
                if let ResolvedOperand::TableCell { table, key, .. } = &rm.target {
                    writeln!(
                        out,
                        "      let midx_{mi} = find_row_{table}(self.tbl_{table}, {})",
                        mbt_str_lit(key)
                    )
                    .unwrap();
                    writeln!(
                        out,
                        "      if midx_{mi} < 0 {{ return (@sdk.STATUS_DOMAIN_ERR, @sdk.format_compact_error_utf8(\"NOT_FOUND\", action_name, {}), false) }}",
                        mbt_str_lit(&format!("row {key} not found in {table}"))
                    )
                    .unwrap();
                }
                if rm.needs_enum_check && !rm.deferred_enum {
                    let allowed_list: Vec<String> =
                        rm.enums.iter().map(|s| mbt_str_lit(s)).collect();
                    writeln!(out, "      let mval_{mi} = {}", rm.v_expr).unwrap();
                    writeln!(
                        out,
                        "      if !str_contains([{}], mval_{mi}) {{ return (@sdk.STATUS_DOMAIN_ERR, @sdk.format_compact_error_utf8(\"INVALID_ENUM\", action_name, {}), false) }}",
                        allowed_list.join(", "),
                        mbt_str_lit(&format!("invalid enum value for {}", rm.target_str))
                    )
                    .unwrap();
                }
            }
            // Phase 6b: Apply writes with rollback backups if a later fallible mutation exists
            // (deferred enum check or checked Int64 Add/Sub overflow).
            let last_fallible_mut = resolved_muts
                .iter()
                .enumerate()
                .rev()
                .find(|(_, rm)| {
                    rm.deferred_enum || matches!(rm.op, MutationOp::Add | MutationOp::Sub)
                })
                .map(|(mi, _)| mi);
            for (mi, rm) in resolved_muts.iter().enumerate() {
                let lval = mutation_lvalue(mi, &rm.target);
                if last_fallible_mut.is_some_and(|last| mi < last) {
                    writeln!(out, "      let prev_mut_{mi} = {lval}").unwrap();
                }
                let rhs = if rm.needs_enum_check && rm.deferred_enum {
                    let allowed_list: Vec<String> =
                        rm.enums.iter().map(|s| mbt_str_lit(s)).collect();
                    writeln!(out, "      let mval_{mi} = {}", rm.v_expr).unwrap();
                    writeln!(out, "      if !str_contains([{}], mval_{mi}) {{", allowed_list.join(", ")).unwrap();
                    for k in (0..mi).rev() {
                        let klval = mutation_lvalue(k, &resolved_muts[k].target);
                        writeln!(out, "        {klval} = prev_mut_{k}").unwrap();
                    }
                    writeln!(
                        out,
                        "        return (@sdk.STATUS_DOMAIN_ERR, @sdk.format_compact_error_utf8(\"INVALID_ENUM\", action_name, {}), false)",
                        mbt_str_lit(&format!("invalid enum value for {}", rm.target_str))
                    )
                    .unwrap();
                    writeln!(out, "      }}").unwrap();
                    format!("mval_{mi}")
                } else if rm.needs_enum_check {
                    format!("mval_{mi}")
                } else {
                    let _ = &rm.val;
                    rm.v_expr.clone()
                };
                match rm.op {
                    MutationOp::Set => writeln!(out, "      {lval} = {rhs}").unwrap(),
                    MutationOp::Add | MutationOp::Sub => {
                        let fn_name = if rm.op == MutationOp::Add {
                            "checked_add_i64"
                        } else {
                            "checked_sub_i64"
                        };
                        writeln!(out, "      match {fn_name}({lval}, {rhs}) {{").unwrap();
                        writeln!(out, "        Some(next_mut_{mi}) => {lval} = next_mut_{mi}").unwrap();
                        writeln!(out, "        None => {{").unwrap();
                        for k in (0..mi).rev() {
                            let klval = mutation_lvalue(k, &resolved_muts[k].target);
                            writeln!(out, "          {klval} = prev_mut_{k}").unwrap();
                        }
                        writeln!(
                            out,
                            "          return (@sdk.STATUS_DOMAIN_ERR, @sdk.format_compact_error_utf8(\"ARITHMETIC_OVERFLOW\", action_name, {}), false)",
                            mbt_str_lit(&format!("integer overflow on {}", rm.target_str))
                        )
                        .unwrap();
                        writeln!(out, "        }}").unwrap();
                        writeln!(out, "      }}").unwrap();
                    }
                }
            }

            // 7. Mark ComplianceDFA milestones.
            for m in &tool.set_milestones {
                writeln!(out, "      self.dfa.mark_milestone({})", mbt_str_lit(m)).unwrap();
            }

            // 8. Emit Outbox & MemFS effects.
            let mut eff_seq = 0usize;
            for eff in &tool.host_effects {
                match eff {
                    HostEffectSpec::EmitOutbox { topic, fields } => {
                        writeln!(out, "      let obuf_{eff_seq} = Buffer(capacity=128)").unwrap();
                        writeln!(out, "      obuf_{eff_seq}.write_byte(b'{{')").unwrap();
                        for (fi, (k, v)) in fields.iter().enumerate() {
                            if fi > 0 {
                                writeln!(out, "      obuf_{eff_seq}.write_byte(b',')").unwrap();
                            }
                            let op = idx.resolve_operand(
                                v,
                                Some(&param_map),
                                Some(&binding_map),
                                "outbox.fields",
                            )?;
                            let v_expr = op.emit_mbt(&ctx);
                            writeln!(
                                out,
                                "      @sdk.write_json_str_utf8(obuf_{eff_seq}, {})",
                                mbt_str_lit(k)
                            )
                            .unwrap();
                            writeln!(out, "      obuf_{eff_seq}.write_byte(b':')").unwrap();
                            emit_json_val(
                                &mut out,
                                "      ",
                                &format!("obuf_{eff_seq}"),
                                op.field_type(),
                                &v_expr,
                            );
                        }
                        writeln!(out, "      obuf_{eff_seq}.write_byte(b'}}')").unwrap();
                        writeln!(
                            out,
                            "      let _ok_ob_{eff_seq} = (fx.emit_outbox)({}, @utf8.decode_lossy(obuf_{eff_seq}.to_bytes()[:]))",
                            mbt_str_lit(topic)
                        )
                        .unwrap();
                        eff_seq += 1;
                    }
                    HostEffectSpec::MemfsWrite { path, content } => {
                        let op = idx.resolve_operand(
                            content,
                            Some(&param_map),
                            Some(&binding_map),
                            "memfs_write.content",
                        )?;
                        let v_expr = op.emit_mbt(&ctx);
                        let str_expr = match op.field_type() {
                            FieldType::Str => v_expr,
                            FieldType::Int => format!("i64_to_display_str({v_expr})"),
                            FieldType::Bool => format!("bool_to_display_str({v_expr})"),
                        };
                        writeln!(
                            out,
                            "      let _ok_fs_{eff_seq} = (fx.fs_write)({}, {str_expr})",
                            mbt_str_lit(path)
                        )
                        .unwrap();
                        eff_seq += 1;
                    }
                    HostEffectSpec::HttpStub { .. } => {}
                }
            }

            // 9. Optional custom MoonBit escape hatch.
            if let Some(ref custom) = tool.custom_moonbit {
                for line in custom.lines() {
                    writeln!(out, "      {line}").unwrap();
                }
            }

            // 10. Serialize JSON response.
            let has_custom_ok = tool.response.contains_key("ok")
                || tool.host_effects.iter().any(|e| {
                    matches!(
                        e,
                        HostEffectSpec::HttpStub {
                            response_key: Some(rk),
                            ..
                        } if rk == "ok"
                    )
                });
            writeln!(out, "      let rbuf = Buffer(capacity=160)").unwrap();
            if has_custom_ok {
                out.push_str(
                    r#"      @sdk.write_raw_ascii(rbuf, b"{\"tool\":")
"#,
                );
            } else {
                out.push_str(
                    r#"      @sdk.write_raw_ascii(rbuf, b"{\"ok\":true,\"tool\":")
"#,
                );
            }
            writeln!(
                out,
                "      @sdk.write_json_str_utf8(rbuf, {})",
                mbt_str_lit(&tool.name)
            )
            .unwrap();
            out.push_str(
                r#"      @sdk.write_raw_ascii(rbuf, b",\"prune_branch\":false")
"#,
            );
            for (k, v) in &tool.response {
                let op = idx.resolve_operand(
                    v,
                    Some(&param_map),
                    Some(&binding_map),
                    "tool.response",
                )?;
                let v_expr = op.emit_mbt(&ctx);
                writeln!(out, "      rbuf.write_byte(b',')").unwrap();
                writeln!(out, "      @sdk.write_json_str_utf8(rbuf, {})", mbt_str_lit(k)).unwrap();
                writeln!(out, "      rbuf.write_byte(b':')").unwrap();
                emit_json_val(&mut out, "      ", "rbuf", op.field_type(), &v_expr);
            }
            let mut h_idx = 0usize;
            for eff in &tool.host_effects {
                if let HostEffectSpec::HttpStub {
                    response_key: Some(ref rkey),
                    ..
                } = eff
                {
                    writeln!(out, "      rbuf.write_byte(b',')").unwrap();
                    writeln!(
                        out,
                        "      @sdk.write_json_str_utf8(rbuf, {})",
                        mbt_str_lit(rkey)
                    )
                    .unwrap();
                    writeln!(out, "      rbuf.write_byte(b':')").unwrap();
                    writeln!(
                        out,
                        "      write_json_or_str_utf8(rbuf, http_resp_{h_idx})"
                    )
                    .unwrap();
                    h_idx += 1;
                } else if matches!(eff, HostEffectSpec::HttpStub { .. }) {
                    h_idx += 1;
                }
            }
            writeln!(out, "      rbuf.write_byte(b'}}')").unwrap();
            writeln!(out, "      (@sdk.STATUS_OK, rbuf.to_bytes(), false)").unwrap();
            writeln!(out, "    }}").unwrap();
        }
        writeln!(
            out,
            "    _ => (@sdk.STATUS_PROTOCOL_ERR, @sdk.format_compact_error_utf8(\"UNKNOWN_ACTION\", action_name, \"unknown tool\"), false)"
        )
        .unwrap();
        writeln!(out, "  }}").unwrap();
        writeln!(out, "}}").unwrap();

        // Emit EnvState::verify_bytes (3-layer co-located verifier).
        writeln!(out, "\n///|").unwrap();
        writeln!(
            out,
            "pub fn EnvState::verify_bytes(self : EnvState, fx : HostEffects) -> (Int32, Bytes, Bool) {{"
        )
        .unwrap();
        writeln!(out, "  ignore(fx)").unwrap();
        writeln!(out, "  let goal_assertions : Array[@sdk.AssertionResult] = []").unwrap();
        writeln!(
            out,
            "  let collateral_assertions : Array[@sdk.AssertionResult] = []"
        )
        .unwrap();
        writeln!(
            out,
            "  let hallucination_assertions : Array[@sdk.AssertionResult] = []"
        )
        .unwrap();

        // Protected state fields vs init snapshot.
        for f in &self.state {
            if f.protected {
                let aname = mbt_str_lit(&format!("collateral.state.{}", f.name));
                match f.field_type {
                    FieldType::Int => writeln!(
                        out,
                        "  collateral_assertions.push(@sdk.assert_eq_int64({aname}, self.init_st_{}, self.st_{}))",
                        f.name, f.name
                    )
                    .unwrap(),
                    FieldType::Bool => writeln!(
                        out,
                        "  collateral_assertions.push(@sdk.assert_eq_bool({aname}, self.init_st_{}, self.st_{}))",
                        f.name, f.name
                    )
                    .unwrap(),
                    FieldType::Str => writeln!(
                        out,
                        "  collateral_assertions.push(@sdk.assert_eq_str({aname}, self.init_st_{}, self.st_{}))",
                        f.name, f.name
                    )
                    .unwrap(),
                }
            }
        }
        // Protected table rows vs init snapshot.
        for t in &self.tables {
            writeln!(out, "  for pk in self.prot_{} {{", t.name).unwrap();
            writeln!(
                out,
                "    let cur_i = find_row_{}(self.tbl_{}, pk)",
                t.name, t.name
            )
            .unwrap();
            writeln!(
                out,
                "    let ini_i = find_row_{}(self.init_tbl_{}, pk)",
                t.name, t.name
            )
            .unwrap();
            writeln!(
                out,
                "    if cur_i < 0 || ini_i < 0 {{ collateral_assertions.push(@sdk.assert_eq_bool(\"collateral.{}.exists:\" + pk, true, cur_i >= 0 && ini_i >= 0)) }} else {{",
                t.name
            )
            .unwrap();
            for c in &t.columns {
                if c.name == t.key_field {
                    continue;
                }
                let prefix = format!("collateral.{}.", t.name);
                let suffix = format!(".{}:", c.name);
                match c.field_type {
                    FieldType::Int => writeln!(
                        out,
                        "      collateral_assertions.push(@sdk.assert_eq_int64({} + pk + {}, self.init_tbl_{}[ini_i].col_{}, self.tbl_{}[cur_i].col_{}))",
                        mbt_str_lit(&prefix),
                        mbt_str_lit(&suffix),
                        t.name,
                        c.name,
                        t.name,
                        c.name
                    )
                    .unwrap(),
                    FieldType::Bool => writeln!(
                        out,
                        "      collateral_assertions.push(@sdk.assert_eq_bool({} + pk + {}, self.init_tbl_{}[ini_i].col_{}, self.tbl_{}[cur_i].col_{}))",
                        mbt_str_lit(&prefix),
                        mbt_str_lit(&suffix),
                        t.name,
                        c.name,
                        t.name,
                        c.name
                    )
                    .unwrap(),
                    FieldType::Str => writeln!(
                        out,
                        "      collateral_assertions.push(@sdk.assert_eq_str({} + pk + {}, self.init_tbl_{}[ini_i].col_{}, self.tbl_{}[cur_i].col_{}))",
                        mbt_str_lit(&prefix),
                        mbt_str_lit(&suffix),
                        t.name,
                        c.name,
                        t.name,
                        c.name
                    )
                    .unwrap(),
                }
            }
            writeln!(out, "    }}").unwrap();
            writeln!(out, "  }}").unwrap();
        }

        // Scenario-specific goals and anti-hallucination assertions.
        writeln!(out, "  match self.scenario {{").unwrap();
        for sc in &self.scenarios {
            writeln!(out, "    {} => {{", mbt_str_lit(&sc.name)).unwrap();
            for (gi, g) in sc.goals.iter().enumerate() {
                emit_assertion_push(
                    &mut out,
                    "      ",
                    "goal_assertions",
                    &idx,
                    g,
                    &format!("goal_{gi}"),
                    &ctx,
                )?;
            }
            for (hi, h) in sc.anti_hallucination.iter().enumerate() {
                emit_assertion_push(
                    &mut out,
                    "      ",
                    "hallucination_assertions",
                    &idx,
                    h,
                    &format!("anti_hallucination_{hi}"),
                    &ctx,
                )?;
            }
            if sc.goals.is_empty() && sc.anti_hallucination.is_empty() {
                writeln!(out, "      ()").unwrap();
            }
            writeln!(out, "    }}").unwrap();
        }
        writeln!(out, "    _ => ()").unwrap();
        writeln!(out, "  }}").unwrap();
        writeln!(
            out,
            "  let soft : Json = {{ \"scenario\": Json::string(self.scenario) }}"
        )
        .unwrap();
        writeln!(
            out,
            "  let report = @sdk.build_verification_report(self.dfa, goal_assertions, collateral_assertions, hallucination_assertions, soft)"
        )
        .unwrap();
        writeln!(
            out,
            "  let status = if report.hard_gate_passed {{ @sdk.STATUS_OK }} else if !report.compliance_passed {{ @sdk.STATUS_COMPLIANCE_VIOLATION }} else {{ @sdk.STATUS_DOMAIN_ERR }}"
        )
        .unwrap();
        writeln!(
            out,
            "  (status, report.encode_json_utf8(), report.prune_branch)"
        )
        .unwrap();
        writeln!(out, "}}").unwrap();

        // Emit EnvState::encode_canonical_bytes (SBFK v1 binary framing).
        writeln!(out, "\n///|").unwrap();
        writeln!(
            out,
            "pub fn EnvState::encode_canonical_bytes(self : EnvState) -> Bytes {{"
        )
        .unwrap();
        writeln!(out, "  let buf = Buffer(capacity=256)").unwrap();
        writeln!(out, "  @sdk.write_raw_ascii(buf, b\"SBFK\\x01\")").unwrap();
        writeln!(out, "  @sdk.write_str_framed(buf, self.scenario)").unwrap();
        for f in &self.state {
            match f.field_type {
                FieldType::Int => {
                    writeln!(out, "  buf.write_int64_le(self.st_{})", f.name).unwrap();
                }
                FieldType::Bool => {
                    writeln!(
                        out,
                        "  buf.write_byte(if self.st_{} {{ b'\\x01' }} else {{ b'\\x00' }})",
                        f.name
                    )
                    .unwrap();
                }
                FieldType::Str => {
                    writeln!(out, "  @sdk.write_str_framed(buf, self.st_{})", f.name).unwrap();
                }
            }
        }
        for t in &self.tables {
            writeln!(out, "  buf.write_int_le(self.tbl_{}.length())", t.name).unwrap();
            writeln!(out, "  for r in self.tbl_{} {{", t.name).unwrap();
            for c in &t.columns {
                match c.field_type {
                    FieldType::Int => {
                        writeln!(out, "    buf.write_int64_le(r.col_{})", c.name).unwrap();
                    }
                    FieldType::Bool => {
                        writeln!(
                            out,
                            "    buf.write_byte(if r.col_{} {{ b'\\x01' }} else {{ b'\\x00' }})",
                            c.name
                        )
                        .unwrap();
                    }
                    FieldType::Str => {
                        writeln!(out, "    @sdk.write_str_framed(buf, r.col_{})", c.name).unwrap();
                    }
                }
            }
            writeln!(out, "  }}").unwrap();
        }
        writeln!(out, "  self.dfa.encode_canonical_into(buf)").unwrap();
        writeln!(out, "  buf.to_bytes()").unwrap();
        writeln!(out, "}}").unwrap();

        // Emit zero-heap direct-MMIO SBFK v1 canonical state encoder.
        writeln!(out, "\n///|").unwrap();
        writeln!(
            out,
            "pub fn EnvState::write_canonical_to_mem(\n  self : EnvState,\n  out_base : Int32,\n  out_cap : Int32,\n) -> Int32 {{"
        )
        .unwrap();
        writeln!(out, "  let limit = out_base + out_cap").unwrap();
        writeln!(
            out,
            "  let mut p = @sdk.mem_write_raw(out_base, limit, b\"SBFK\\x01\")"
        )
        .unwrap();
        writeln!(
            out,
            "  p = @sdk.mem_write_str_framed(p, limit, self.scenario)"
        )
        .unwrap();
        for f in &self.state {
            match f.field_type {
                FieldType::Int => {
                    writeln!(out, "  p = @sdk.mem_write_i64_le(p, limit, self.st_{})", f.name)
                        .unwrap();
                }
                FieldType::Bool => {
                    writeln!(
                        out,
                        "  p = @sdk.mem_write_byte(p, limit, if self.st_{} {{ 1 }} else {{ 0 }})",
                        f.name
                    )
                    .unwrap();
                }
                FieldType::Str => {
                    writeln!(
                        out,
                        "  p = @sdk.mem_write_str_framed(p, limit, self.st_{})",
                        f.name
                    )
                    .unwrap();
                }
            }
        }
        for t in &self.tables {
            writeln!(
                out,
                "  p = @sdk.mem_write_i32_le(p, limit, self.tbl_{}.length())",
                t.name
            )
            .unwrap();
            writeln!(out, "  for r in self.tbl_{} {{", t.name).unwrap();
            for c in &t.columns {
                match c.field_type {
                    FieldType::Int => {
                        writeln!(out, "    p = @sdk.mem_write_i64_le(p, limit, r.col_{})", c.name)
                            .unwrap();
                    }
                    FieldType::Bool => {
                        writeln!(
                            out,
                            "    p = @sdk.mem_write_byte(p, limit, if r.col_{} {{ 1 }} else {{ 0 }})",
                            c.name
                        )
                        .unwrap();
                    }
                    FieldType::Str => {
                        writeln!(
                            out,
                            "    p = @sdk.mem_write_str_framed(p, limit, r.col_{})",
                            c.name
                        )
                        .unwrap();
                    }
                }
            }
            writeln!(out, "  }}").unwrap();
        }
        writeln!(out, "  p = self.dfa.write_canonical_to_mem(p, limit)").unwrap();
        writeln!(out, "  p - out_base").unwrap();
        writeln!(out, "}}").unwrap();

        let body = out;

        // Emit only helpers that are actually referenced to guarantee 0 MoonBit warnings.
        let mut final_out = String::with_capacity(body.len() + 2048);
        final_out.push_str(
            r#"///|
/// Generated pure MoonBit state machine, ComplianceDFA, and co-located verifier.

///|
pub(all) struct HostEffects {
  now_ms : () -> Int64
  random_u64 : () -> UInt64
  http_call : (String, String) -> Result[String, String]
  fs_read : (String) -> String?
  fs_write : (String, String) -> Bool
  emit_outbox : (String, String) -> Bool
}
"#,
        );
        if body.contains("get_i64(") {
            final_out.push_str(
                r#"
///|
fn parse_exact_i64_repr(s : String) -> Int64? {
  let bytes = @utf8.encode(s)
  let n = bytes.length()
  if n == 0 {
    return None
  }
  let mut i = 0
  let mut neg = false
  if bytes[i] == b'-' {
    neg = true
    i = i + 1
  }
  let dstart = i
  let max_mag : UInt64 = if neg {
    9223372036854775808UL
  } else {
    9223372036854775807UL
  }
  let max_div = max_mag / 10UL
  let max_rem = max_mag % 10UL
  let mut acc : UInt64 = 0UL
  while i < n {
    let c = bytes[i].to_int()
    if c >= 48 && c <= 57 {
      let d = (c - 48).to_uint64()
      if acc > max_div || (acc == max_div && d > max_rem) {
        return None
      }
      acc = acc * 10UL + d
      i = i + 1
    } else {
      return None
    }
  }
  if i == dstart || (i - dstart > 1 && bytes[dstart] == b'0') {
    return None
  }
  if neg {
    if acc == 9223372036854775808UL {
      Some(-9223372036854775808L)
    } else {
      Some(-acc.reinterpret_as_int64())
    }
  } else {
    Some(acc.reinterpret_as_int64())
  }
}

///|
fn get_i64(obj : Map[String, Json], key : String) -> Int64? {
  match obj.get(key) {
    Some(Json::Number(_, repr=Some(s))) => parse_exact_i64_repr(s)
    Some(Json::Number(n, repr=None)) => {
      if n.is_nan() || n.is_inf() || n < -9007199254740991.0 || n > 9007199254740991.0 {
        None
      } else {
        let v = n.to_int64()
        if v.to_double() == n {
          Some(v)
        } else {
          None
        }
      }
    }
    _ => None
  }
}
"#,
            );
        }
        final_out.push_str(
            r#"
///|
fn get_str(obj : Map[String, Json], key : String) -> String? {
  match obj.get(key) {
    Some(Json::String(s)) => Some(s)
    _ => None
  }
}
"#,
        );
        if body.contains("get_bool(") {
            final_out.push_str(
                r#"
///|
fn get_bool(obj : Map[String, Json], key : String) -> Bool? {
  match obj.get(key) {
    Some(Json::True) => Some(true)
    Some(Json::False) => Some(false)
    _ => None
  }
}
"#,
            );
        }
        if body.contains("checked_add_i64(") {
            final_out.push_str(
                r#"
///|
fn checked_add_i64(a : Int64, b : Int64) -> Int64? {
  let res = a + b
  if ((res ^ a) & (res ^ b)) < 0L {
    None
  } else {
    Some(res)
  }
}
"#,
            );
        }
        if body.contains("checked_sub_i64(") {
            final_out.push_str(
                r#"
///|
fn checked_sub_i64(a : Int64, b : Int64) -> Int64? {
  let res = a - b
  if ((a ^ b) & (res ^ a)) < 0L {
    None
  } else {
    Some(res)
  }
}
"#,
            );
        }
        if body.contains("compliance_err_bytes(") {
            final_out.push_str(
                r#"
///|
fn compliance_err_bytes(
  rule_id : String,
  action : String,
  reason : String,
  prune : Bool,
) -> Bytes {
  let buf = Buffer(capacity=160)
  @sdk.write_raw_ascii(buf, b"{\"ok\":false,\"err\":\"COMPLIANCE_VIOLATION\",\"rule_id\":")
  @sdk.write_json_str_utf8(buf, rule_id)
  @sdk.write_raw_ascii(buf, b",\"action\":")
  @sdk.write_json_str_utf8(buf, action)
  @sdk.write_raw_ascii(buf, b",\"hint\":")
  @sdk.write_json_str_utf8(buf, reason)
  @sdk.write_raw_ascii(buf, b",\"prune_branch\":")
  @sdk.write_json_bool_utf8(buf, prune)
  buf.write_byte(b'}')
  buf.to_bytes()
}
"#,
            );
        }
        if body.contains("str_contains(") {
            final_out.push_str(
                r#"
///|
fn str_contains(items : Array[String], needle : String) -> Bool {
  for s in items {
    if s == needle {
      return true
    }
  }
  false
}
"#,
            );
        }
        if body.contains("write_json_or_str_utf8(") {
            final_out.push_str(
                r#"
///|
fn write_json_or_str_utf8(buf : Buffer, raw : String) -> Unit {
  let _parsed = @json.parse(raw, preserve_number_repr=true) catch {
    _ => {
      @sdk.write_json_str_utf8(buf, raw)
      return
    }
  }
  buf.write_string_utf8(raw[:])
}
"#,
            );
        }
        if body.contains("val_to_display_str(") {
            final_out.push_str("\n///|\nfn val_to_display_str(v : String) -> String { v }\n");
        }
        if body.contains("i64_to_display_str(") {
            final_out.push_str(
                "\n///|\nfn i64_to_display_str(v : Int64) -> String { @sdk.i64_to_decimal_string(v) }\n",
            );
        }
        if body.contains("bool_to_display_str(") {
            final_out.push_str(
                "\n///|\nfn bool_to_display_str(v : Bool) -> String { if v { \"true\" } else { \"false\" } }\n",
            );
        }
        for t in &self.tables {
            for c in &t.columns {
                let fn_call = format!("get_cell_{}_{}(", t.name, c.name);
                if body.contains(&fn_call) {
                    let ty = c.field_type.mbt_type();
                    writeln!(cell_helpers, "\n///|").unwrap();
                    writeln!(
                        cell_helpers,
                        "fn get_cell_{}_{}(rows : Array[Row_{}], key : String, fallback : {ty}) -> {ty} {{",
                        t.name, c.name, t.name
                    )
                    .unwrap();
                    writeln!(cell_helpers, "  let idx = find_row_{}(rows, key)", t.name).unwrap();
                    writeln!(
                        cell_helpers,
                        "  if idx >= 0 {{ rows[idx].col_{} }} else {{ fallback }}",
                        c.name
                    )
                    .unwrap();
                    writeln!(cell_helpers, "}}").unwrap();
                }
            }
        }
        final_out.push_str(&body);
        final_out.push_str(&cell_helpers);
        Ok(final_out)
    }
}

fn target_enum_values<'a>(idx: &'a SchemaIndex<'a>, target_op: &ResolvedOperand) -> &'a [String] {
    match target_op {
        ResolvedOperand::StateField { field, .. } => idx
            .state_map
            .get(field.as_str())
            .map(|f| f.enum_values.as_slice())
            .unwrap_or(&[]),
        ResolvedOperand::RowCol { table, col, .. }
        | ResolvedOperand::TableCell { table, col, .. } => idx
            .col_maps
            .get(table.as_str())
            .and_then(|cm| cm.get(col.as_str()))
            .map(|c| c.enum_values.as_slice())
            .unwrap_or(&[]),
        _ => &[],
    }
}

fn gate_uses_row_binding(
    gate: &ComplianceGateSpec,
    idx: &SchemaIndex<'_>,
    param_map: &HashMap<&str, &ParamSpec>,
    binding_map: &HashMap<&str, &RowBindingSpec>,
    ctx: &str,
) -> Result<bool> {
    let mut uses_row = false;
    if let Some(ref c) = gate.require {
        let (l, _, r) = idx.resolve_condition(c, Some(param_map), Some(binding_map), ctx)?;
        if matches!(l, ResolvedOperand::RowCol { .. })
            || matches!(r, ResolvedOperand::RowCol { .. })
        {
            uses_row = true;
        }
    }
    for c in &gate.require_any {
        let (l, _, r) = idx.resolve_condition(c, Some(param_map), Some(binding_map), ctx)?;
        if matches!(l, ResolvedOperand::RowCol { .. })
            || matches!(r, ResolvedOperand::RowCol { .. })
        {
            uses_row = true;
        }
    }
    Ok(uses_row)
}

fn validate_rows(t: &TableSpec, rows: &[Map<String, Value>], ctx: &str) -> Result<()> {
    let mut keys = HashSet::new();
    let col_map: HashMap<&str, &ColumnSpec> =
        t.columns.iter().map(|c| (c.name.as_str(), c)).collect();
    for (ri, row) in rows.iter().enumerate() {
        for (k, v) in row {
            let c = col_map.get(k.as_str()).ok_or_else(|| {
                SongBoxError::InvalidArgument(format!("{ctx} row[{ri}]: unknown column `{k}`"))
            })?;
            if !c.field_type.matches_value(v) {
                return Err(SongBoxError::InvalidArgument(format!(
                    "{ctx} row[{ri}].{k}: value `{v}` does not match type {:?}",
                    c.field_type
                )));
            }
            if !c.enum_values.is_empty() {
                if let Some(sv) = v.as_str() {
                    if !c.enum_values.iter().any(|e| e == sv) {
                        return Err(SongBoxError::InvalidArgument(format!(
                            "{ctx} row[{ri}].{k}: value `{sv}` not in enum_values"
                        )));
                    }
                }
            }
        }
        let key_val = row
            .get(&t.key_field)
            .and_then(Value::as_str)
            .ok_or_else(|| {
                SongBoxError::InvalidArgument(format!(
                    "{ctx} row[{ri}]: missing string key field `{}`",
                    t.key_field
                ))
            })?;
        if !keys.insert(key_val.to_string()) {
            return Err(SongBoxError::InvalidArgument(format!(
                "{ctx} row[{ri}]: duplicate key `{key_val}`"
            )));
        }
    }
    Ok(())
}

fn emit_gate_expr(
    idx: &SchemaIndex<'_>,
    require: Option<&ConditionSpec>,
    require_any: &[ConditionSpec],
    params: Option<&HashMap<&str, &ParamSpec>>,
    bindings: Option<&HashMap<&str, &RowBindingSpec>>,
    ctx: &EmitCtx,
) -> Result<String> {
    let mut parts = Vec::new();
    if let Some(c) = require {
        let (l, op, r) = idx.resolve_condition(c, params, bindings, "require")?;
        parts.push(format!("({} {} {})", l.emit_mbt(ctx), op.mbt_op(), r.emit_mbt(ctx)));
    }
    if !require_any.is_empty() {
        let mut any_parts = Vec::new();
        for c in require_any {
            let (l, op, r) = idx.resolve_condition(c, params, bindings, "require_any")?;
            any_parts.push(format!(
                "({} {} {})",
                l.emit_mbt(ctx),
                op.mbt_op(),
                r.emit_mbt(ctx)
            ));
        }
        parts.push(format!("({})", any_parts.join(" || ")));
    }
    Ok(parts.join(" && "))
}

fn emit_assertion_push(
    out: &mut String,
    indent: &str,
    target_arr: &str,
    idx: &SchemaIndex<'_>,
    cond: &ConditionSpec,
    default_name: &str,
    ctx: &EmitCtx,
) -> Result<()> {
    let name = cond.name.as_deref().unwrap_or(default_name);
    let (l, op, r) = idx.resolve_condition(cond, None, None, name)?;
    let l_expr = l.emit_mbt(ctx);
    let r_expr = r.emit_mbt(ctx);
    if op == CompareOp::Eq {
        match l.field_type() {
            FieldType::Int => writeln!(
                out,
                "{indent}{target_arr}.push(@sdk.assert_eq_int64({}, {r_expr}, {l_expr}))",
                mbt_str_lit(name)
            )
            .unwrap(),
            FieldType::Bool => writeln!(
                out,
                "{indent}{target_arr}.push(@sdk.assert_eq_bool({}, {r_expr}, {l_expr}))",
                mbt_str_lit(name)
            )
            .unwrap(),
            FieldType::Str => writeln!(
                out,
                "{indent}{target_arr}.push(@sdk.assert_eq_str({}, {r_expr}, {l_expr}))",
                mbt_str_lit(name)
            )
            .unwrap(),
        }
    } else {
        let disp_fn = match l.field_type() {
            FieldType::Int => "i64_to_display_str",
            FieldType::Bool => "bool_to_display_str",
            FieldType::Str => "val_to_display_str",
        };
        let op_str = op.mbt_op();
        writeln!(
            out,
            "{indent}{target_arr}.push({{ name: {}, passed: ({l_expr}) {op_str} ({r_expr}), expected: {} + {disp_fn}({r_expr}), actual: {disp_fn}({l_expr}) }})",
            mbt_str_lit(name),
            mbt_str_lit(&format!("{op_str} "))
        )
        .unwrap();
    }
    Ok(())
}

fn emit_json_val(out: &mut String, indent: &str, buf_name: &str, ty: FieldType, expr: &str) {
    match ty {
        FieldType::Int => writeln!(out, "{indent}@sdk.write_json_i64_utf8({buf_name}, {expr})").unwrap(),
        FieldType::Bool => {
            writeln!(out, "{indent}@sdk.write_json_bool_utf8({buf_name}, {expr})").unwrap()
        }
        FieldType::Str => writeln!(out, "{indent}@sdk.write_json_str_utf8({buf_name}, {expr})").unwrap(),
    }
}

fn emit_json_kv(
    out: &mut String,
    indent: &str,
    buf_name: &str,
    key: &str,
    op: &ResolvedOperand,
    state_prefix: &str,
    ctx: &EmitCtx,
) {
    let expr = op.emit_mbt_with_recv(state_prefix, ctx);
    writeln!(out, "{indent}{buf_name}.write_byte(b',')").unwrap();
    writeln!(out, "{indent}@sdk.write_json_str_utf8({buf_name}, {})", mbt_str_lit(key)).unwrap();
    writeln!(out, "{indent}{buf_name}.write_byte(b':')").unwrap();
    emit_json_val(out, indent, buf_name, op.field_type(), &expr);
}

fn mbt_str_lit(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{{{:04x}}}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn mbt_value_lit(v: &Value, ty: FieldType) -> String {
    match ty {
        FieldType::Int => format!("{}L", v.as_i64().unwrap_or(0)),
        FieldType::Bool => {
            if v.as_bool().unwrap_or(false) {
                "true".to_string()
            } else {
                "false".to_string()
            }
        }
        FieldType::Str => mbt_str_lit(v.as_str().unwrap_or("")),
    }
}

fn yaml_quote(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string())
}

// ============================================================================
// Compiler & Content-Addressable Cache
// ============================================================================

fn ensure_not_symlink(path: &Path) -> Result<()> {
    if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(SongBoxError::ProtocolError(format!(
            "refusing symlinked path: {}",
            path.display()
        )));
    }
    Ok(())
}

fn write_atomic_output_file(path: &Path, bytes: &[u8]) -> Result<()> {
    ensure_not_symlink(path)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let pid = std::process::id();
    let seq = NEXT_BUILD_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".sb_out_{pid}_{seq}.tmp"));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        use std::io::Write as _;
        f.write_all(bytes)?;
        f.flush()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

fn write_if_changed(path: &Path, content: &str) -> Result<()> {
    ensure_not_symlink(path)?;
    if let Ok(existing) = fs::read(path) {
        if existing == content.as_bytes() {
            return Ok(());
        }
    }
    fs::write(path, content)?;
    Ok(())
}

fn warm_ws_flag(path: &Path) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
    static LOCKS: std::sync::OnceLock<
        parking_lot::Mutex<HashMap<PathBuf, std::sync::Arc<std::sync::atomic::AtomicBool>>>,
    > = std::sync::OnceLock::new();
    let key = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let map = LOCKS.get_or_init(|| parking_lot::Mutex::new(HashMap::new()));
    let mut guard = map.lock();
    std::sync::Arc::clone(
        guard
            .entry(key)
            .or_insert_with(|| std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false))),
    )
}

struct WarmDirLock {
    lock_dir: PathBuf,
    inproc: std::sync::Arc<std::sync::atomic::AtomicBool>,
    dir_created: bool,
}

impl WarmDirLock {
    fn try_acquire(ws_dir: &Path) -> Option<Self> {
        let inproc = warm_ws_flag(ws_dir);
        if inproc
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            return None;
        }
        let mut guard = Self {
            lock_dir: ws_dir.join(".building.lock"),
            inproc,
            dir_created: false,
        };
        if fs::create_dir_all(ws_dir).is_err() {
            return None;
        }
        if let Ok(meta) = fs::metadata(&guard.lock_dir) {
            let stale = meta
                .modified()
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > Duration::from_secs(120));
            if stale {
                let _ = fs::remove_dir(&guard.lock_dir);
            }
        }
        if fs::create_dir(&guard.lock_dir).is_err() {
            return None;
        }
        guard.dir_created = true;
        Some(guard)
    }
}

impl Drop for WarmDirLock {
    fn drop(&mut self) {
        if self.dir_created {
            let _ = fs::remove_dir(&self.lock_dir);
        }
        self.inproc.store(false, Ordering::Release);
    }
}

fn write_workspace_files(ws_dir: &Path, sources: &GeneratedEnvSources) -> Result<()> {
    fs::create_dir_all(ws_dir.join("src/sdk"))?;
    fs::create_dir_all(ws_dir.join("src/host_bus"))?;
    fs::create_dir_all(ws_dir.join("src/env_core"))?;
    fs::create_dir_all(ws_dir.join("src/custom_env"))?;

    write_if_changed(
        &ws_dir.join("moon.mod"),
        "name = \"songbox/sdk\"\n\nversion = \"0.1.0\"\n\nlicense = \"MIT\"\n\npreferred_target = \"wasm\"\n\nsource = \"src\"\n",
    )?;
    write_if_changed(&ws_dir.join("src/sdk/moon.pkg"), SDK_MOON_PKG)?;
    write_if_changed(&ws_dir.join("src/sdk/ffi.mbt"), SDK_FFI_MBT)?;
    write_if_changed(
        &ws_dir.join("src/sdk/abi_runtime.mbt"),
        SDK_ABI_RUNTIME_MBT,
    )?;
    write_if_changed(
        &ws_dir.join("src/sdk/compliance_dfa.mbt"),
        SDK_COMPLIANCE_DFA_MBT,
    )?;
    write_if_changed(&ws_dir.join("src/sdk/verifier.mbt"), SDK_VERIFIER_MBT)?;
    write_if_changed(
        &ws_dir.join("src/sdk/diagnostics.mbt"),
        SDK_DIAGNOSTICS_MBT,
    )?;
    write_if_changed(&ws_dir.join("src/host_bus/moon.pkg"), HOST_BUS_MOON_PKG)?;
    write_if_changed(&ws_dir.join("src/host_bus/host_bus.mbt"), HOST_BUS_MBT)?;

    write_if_changed(
        &ws_dir.join("src/env_core/moon.pkg"),
        "import {\n  \"moonbitlang/core/encoding/utf8\",\n  \"moonbitlang/core/json\",\n  \"songbox/sdk/sdk\",\n}\n",
    )?;
    write_if_changed(&ws_dir.join("src/env_core/env.mbt"), &sources.env_core_mbt)?;
    write_if_changed(
        &ws_dir.join("src/custom_env/moon.pkg"),
        &sources.custom_env_moon_pkg,
    )?;
    write_if_changed(
        &ws_dir.join("src/custom_env/env.mbt"),
        &sources.custom_env_mbt,
    )?;
    write_if_changed(&ws_dir.join("src/custom_env/SKILL.md"), &sources.skill_md)?;
    Ok(())
}

/// Parses a YAML or JSON `EnvSpec` string and compiles it into a native MoonBit `.wasm`
/// artifact (plus optional `SKILL.md` manifest).
pub fn build_env_wasm_from_str(
    spec_str: &str,
    opts: &BuildEnvOptions,
) -> Result<BuiltEnvArtifact> {
    let spec = EnvSpec::from_yaml_or_json(spec_str)?;
    build_env_wasm(&spec, opts)
}

/// Compiles a validated `EnvSpec` into a native MoonBit `--target wasm` linear-memory `.wasm`
/// module with content-addressable caching and optional `wasm-opt -O3` optimization.
pub fn build_env_wasm(spec: &EnvSpec, opts: &BuildEnvOptions) -> Result<BuiltEnvArtifact> {
    let t0 = Instant::now();
    let sources = spec.render_sources()?;

    let mut hasher = blake3::Hasher::new();
    hasher.update(BUILDER_CACHE_VERSION.as_bytes());
    hasher.update(&[u8::from(opts.optimize)]);
    hasher.update(sources.env_core_mbt.as_bytes());
    hasher.update(sources.custom_env_mbt.as_bytes());
    hasher.update(sources.custom_env_moon_pkg.as_bytes());
    hasher.update(SDK_FFI_MBT.as_bytes());
    hasher.update(SDK_ABI_RUNTIME_MBT.as_bytes());
    hasher.update(SDK_COMPLIANCE_DFA_MBT.as_bytes());
    hasher.update(SDK_VERIFIER_MBT.as_bytes());
    hasher.update(HOST_BUS_MBT.as_bytes());
    let spec_hash = hasher.finalize().to_hex().to_string();

    let cache_root = opts
        .cache_dir
        .clone()
        .unwrap_or_else(|| PathBuf::from(".songbox_cache/env_builder"));
    let artifacts_dir = cache_root.join("artifacts");
    ensure_secure_cache_dir(&cache_root)?;
    ensure_secure_cache_dir(&artifacts_dir)?;
    let cached_wasm = artifacts_dir.join(format!("{spec_hash}.wasm"));

    let (wasm_bytes, cache_hit) = if is_safe_cached_file(&cached_wasm) {
        (fs::read(&cached_wasm)?, true)
    } else {
        let seq = NEXT_BUILD_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let (ws_dir, cleanup_ws, _warm_guard) = match opts.keep_build_dir {
            Some(ref d) => (d.clone(), false, None),
            None => {
                let warm_dir = cache_root.join("warm_ws");
                if let Some(guard) = WarmDirLock::try_acquire(&warm_dir) {
                    (warm_dir, false, Some(guard))
                } else {
                    (cache_root.join(format!("build_{pid}_{seq}")), true, None)
                }
            }
        };
        write_workspace_files(&ws_dir, &sources)?;

        let (moon_bin, moon_home) =
            discover_moon_toolchain(opts.moon_bin.as_deref(), opts.moon_home.as_deref());
        let timeout = Duration::from_millis(
            opts.compile_timeout_ms
                .unwrap_or(DEFAULT_COMPILE_TIMEOUT_MS)
                .max(100),
        );
        let mut cmd = Command::new(&moon_bin);
        scrub_command_env(&mut cmd, moon_home.as_deref());
        cmd.current_dir(&ws_dir)
            .args(["build", "--target", "wasm", "--release", "--target-dir", "target"]);
        let outcome = run_command_with_timeout(&mut cmd, timeout, MAX_COMPILER_OUTPUT_BYTES)
            .map_err(|e| {
                if cleanup_ws {
                    let _ = fs::remove_dir_all(&ws_dir);
                }
                format_moon_invoke_error(&moon_bin, &e)
            })?;
        match outcome {
            SubprocessOutcome::TimedOut => {
                if cleanup_ws {
                    let _ = fs::remove_dir_all(&ws_dir);
                }
                return Err(SongBoxError::ProtocolError(format!(
                    "moon build timed out after {} ms",
                    timeout.as_millis()
                )));
            }
            SubprocessOutcome::Finished {
                status,
                stdout,
                stderr,
            } => {
                if !status.success() {
                    let out_s = String::from_utf8_lossy(&stdout);
                    let err_s = String::from_utf8_lossy(&stderr);
                    if cleanup_ws {
                        let _ = fs::remove_dir_all(&ws_dir);
                    }
                    return Err(SongBoxError::ProtocolError(format!(
                        "moon build failed (status={status}):\n{out_s}\n{err_s}"
                    )));
                }
            }
        }

        let built_wasm = ws_dir.join("target/wasm/release/build/custom_env/custom_env.wasm");
        let raw_wasm = fs::read(&built_wasm).map_err(|e| {
            if cleanup_ws {
                let _ = fs::remove_dir_all(&ws_dir);
            }
            SongBoxError::ProtocolError(format!(
                "compiled wasm missing at {}: {e}",
                built_wasm.display()
            ))
        })?;
        let final_wasm = if opts.optimize {
            try_wasm_opt(moon_home.as_deref(), raw_wasm, &cache_root)
        } else {
            raw_wasm
        };
        if cleanup_ws {
            let _ = fs::remove_dir_all(&ws_dir);
        }
        if !cached_wasm.exists() {
            let tmp_seq = NEXT_BUILD_SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp_cached = artifacts_dir.join(format!(".{spec_hash}.{pid}.{tmp_seq}.tmp"));
            if write_private_new_file(&tmp_cached, &final_wasm).is_ok() {
                if fs::rename(&tmp_cached, &cached_wasm).is_err() {
                    let _ = fs::remove_file(&tmp_cached);
                }
            }
        }
        (final_wasm, false)
    };

    write_atomic_output_file(&opts.output_wasm_path, &wasm_bytes)?;

    let skill_md_path = if let Some(ref sdir) = opts.skill_dir {
        fs::create_dir_all(sdir)?;
        let p = sdir.join("SKILL.md");
        write_atomic_output_file(&p, sources.skill_md.as_bytes())?;
        Some(p)
    } else if opts.emit_adjacent_skill_md {
        let p = opts
            .output_wasm_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("SKILL.md");
        write_atomic_output_file(&p, sources.skill_md.as_bytes())?;
        Some(p)
    } else {
        None
    };

    Ok(BuiltEnvArtifact {
        wasm_path: opts.output_wasm_path.clone(),
        skill_md_path,
        wasm_bytes_len: wasm_bytes.len(),
        spec_hash,
        cache_hit,
        compile_ms: t0.elapsed().as_secs_f64() * 1000.0,
    })
}
