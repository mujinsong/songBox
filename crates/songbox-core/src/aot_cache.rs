use crate::error::{Result, SongBoxError};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use wasm_encoder::{ExportKind, ExportSection, Module as EncodedModule, RawSection};
use wasmparser::{ExternalKind, Parser, Payload};
use wasmtime::{Engine, Module};

pub const MUT_GLOBAL_EXPORT_PREFIX: &str = "__songbox_mut_global_";
static NEXT_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone)]
pub struct AotArtifactInfo {
    pub cache_key_hex: String,
    pub cwasm_path: PathBuf,
    pub wasm_bytes_len: usize,
    pub cwasm_bytes_len: usize,
    pub cache_hit: bool,
    pub exported_mut_globals: Vec<String>,
    pub can_fast_reset: bool,
}

/// Returns `true` when the module has at most 1 memory, no mutable imported globals,
/// no exception tags, and no bulk-memory/table mutation operators that cannot be reset
/// solely by restoring linear memory and exported mutable globals.
pub fn check_can_fast_reset(wasm_bytes: &[u8]) -> bool {
    let mut num_memories: u32 = 0;
    for payload in Parser::new(0).parse_all(wasm_bytes) {
        let Ok(payload) = payload else {
            return false;
        };
        match payload {
            Payload::ImportSection(reader) => {
                for imp in reader {
                    let Ok(imp) = imp else {
                        return false;
                    };
                    match imp.ty {
                        wasmparser::TypeRef::Memory(_) => num_memories += 1,
                        wasmparser::TypeRef::Global(g) if g.mutable => return false,
                        wasmparser::TypeRef::Tag(_) => return false,
                        _ => {}
                    }
                }
            }
            Payload::MemorySection(reader) => {
                num_memories = num_memories.saturating_add(reader.count());
            }
            Payload::TagSection(_) => return false,
            Payload::CodeSectionEntry(body) => {
                let Ok(mut ops) = body.get_operators_reader() else {
                    return false;
                };
                while !ops.eof() {
                    let Ok(op) = ops.read() else {
                        return false;
                    };
                    if matches!(
                        op,
                        wasmparser::Operator::MemoryInit { .. }
                            | wasmparser::Operator::DataDrop { .. }
                            | wasmparser::Operator::TableInit { .. }
                            | wasmparser::Operator::ElemDrop { .. }
                            | wasmparser::Operator::TableCopy { .. }
                            | wasmparser::Operator::TableFill { .. }
                            | wasmparser::Operator::TableSet { .. }
                            | wasmparser::Operator::TableGrow { .. }
                    ) {
                        return false;
                    }
                }
            }
            _ => {}
        }
    }
    num_memories <= 1
}

fn check_mutable_global_valtype(vt: wasmparser::ValType) -> Result<()> {
    match vt {
        wasmparser::ValType::I32
        | wasmparser::ValType::I64
        | wasmparser::ValType::F32
        | wasmparser::ValType::F64
        | wasmparser::ValType::V128 => Ok(()),
        wasmparser::ValType::Ref(_) => Err(SongBoxError::InstrumentationError(
            "unsupported mutable reference-type global".into(),
        )),
    }
}

/// Automatically exports every unexported mutable Wasm global as `__songbox_mut_global_{idx}`
/// so `TripletSnapshot` captures 100% of Wasm mutable globals (including MoonBit's internal
/// shadow stack pointer and Perceus allocator globals).
pub fn instrument_mutable_globals(wasm_bytes: &[u8]) -> Result<(Vec<u8>, Vec<String>)> {
    let mut num_imported_globals: u32 = 0;
    let mut mutable_global_indices: Vec<u32> = Vec::new();
    let mut already_exported_globals: HashSet<u32> = HashSet::new();
    let mut existing_export_names: HashSet<String> = HashSet::new();

    for payload in Parser::new(0).parse_all(wasm_bytes) {
        let payload = payload.map_err(|e| SongBoxError::InstrumentationError(e.to_string()))?;
        match payload {
            Payload::ImportSection(reader) => {
                for imp in reader {
                    let imp =
                        imp.map_err(|e| SongBoxError::InstrumentationError(e.to_string()))?;
                    if matches!(imp.ty, wasmparser::TypeRef::Global(_)) {
                        num_imported_globals += 1;
                    }
                }
            }
            Payload::GlobalSection(reader) => {
                for (i, g) in reader.into_iter().enumerate() {
                    let g = g.map_err(|e| SongBoxError::InstrumentationError(e.to_string()))?;
                    if g.ty.mutable {
                        check_mutable_global_valtype(g.ty.content_type)?;
                        mutable_global_indices.push(num_imported_globals + i as u32);
                    }
                }
            }
            Payload::ExportSection(reader) => {
                for exp in reader {
                    let exp =
                        exp.map_err(|e| SongBoxError::InstrumentationError(e.to_string()))?;
                    existing_export_names.insert(exp.name.to_string());
                    if exp.kind == ExternalKind::Global {
                        already_exported_globals.insert(exp.index);
                    }
                }
            }
            _ => {}
        }
    }

    let missing: Vec<u32> = mutable_global_indices
        .iter()
        .copied()
        .filter(|idx| !already_exported_globals.contains(idx))
        .collect();

    if missing.is_empty() {
        let names = collect_mutable_export_names(wasm_bytes)?;
        return Ok((wasm_bytes.to_vec(), names));
    }

    // Rewrite module preserving all sections verbatim and appending missing mutable global exports.
    let mut out = EncodedModule::new();
    let mut wrote_export_section = false;
    let mut added_names: Vec<String> = Vec::with_capacity(missing.len());

    for payload in Parser::new(0).parse_all(wasm_bytes) {
        let payload = payload.map_err(|e| SongBoxError::InstrumentationError(e.to_string()))?;
        if let Some((id, range)) = payload.as_section() {
            if id == wasm_encoder::SectionId::Export as u8 {
                let mut exports = ExportSection::new();
                if let Payload::ExportSection(reader) = payload {
                    for exp in reader {
                        let exp =
                            exp.map_err(|e| SongBoxError::InstrumentationError(e.to_string()))?;
                        let kind = match exp.kind {
                            ExternalKind::Func => ExportKind::Func,
                            ExternalKind::Table => ExportKind::Table,
                            ExternalKind::Memory => ExportKind::Memory,
                            ExternalKind::Global => ExportKind::Global,
                            ExternalKind::Tag => ExportKind::Tag,
                        };
                        exports.export(exp.name, kind, exp.index);
                    }
                }
                for idx in &missing {
                    let name = unique_export_name(*idx, &existing_export_names);
                    existing_export_names.insert(name.clone());
                    exports.export(&name, ExportKind::Global, *idx);
                    added_names.push(name);
                }
                out.section(&exports);
                wrote_export_section = true;
            } else {
                // If module had no ExportSection, emit one before Start/Element/Code/Data sections.
                if !wrote_export_section && id > wasm_encoder::SectionId::Export as u8 {
                    let mut exports = ExportSection::new();
                    for idx in &missing {
                        let name = unique_export_name(*idx, &existing_export_names);
                        existing_export_names.insert(name.clone());
                        exports.export(&name, ExportKind::Global, *idx);
                        added_names.push(name);
                    }
                    out.section(&exports);
                    wrote_export_section = true;
                }
                out.section(&RawSection {
                    id,
                    data: &wasm_bytes[range],
                });
            }
        }
    }

    if !wrote_export_section {
        let mut exports = ExportSection::new();
        for idx in &missing {
            let name = unique_export_name(*idx, &existing_export_names);
            existing_export_names.insert(name.clone());
            exports.export(&name, ExportKind::Global, *idx);
            added_names.push(name);
        }
        out.section(&exports);
    }

    let instrumented = out.finish();
    let all_mut_names = collect_mutable_export_names(&instrumented)?;
    Ok((instrumented, all_mut_names))
}

fn unique_export_name(idx: u32, existing: &HashSet<String>) -> String {
    let base = format!("{MUT_GLOBAL_EXPORT_PREFIX}{idx}");
    if !existing.contains(&base) {
        return base;
    }
    let mut suffix = 1u32;
    loop {
        let candidate = format!("{base}_{suffix}");
        if !existing.contains(&candidate) {
            return candidate;
        }
        suffix += 1;
    }
}

pub fn collect_mutable_export_names(wasm_bytes: &[u8]) -> Result<Vec<String>> {
    let mut num_imported_globals: u32 = 0;
    let mut mutable_set: HashSet<u32> = HashSet::new();
    let mut exports: Vec<(u32, String)> = Vec::new();
    for payload in Parser::new(0).parse_all(wasm_bytes) {
        let payload = payload.map_err(|e| SongBoxError::InstrumentationError(e.to_string()))?;
        match payload {
            Payload::ImportSection(reader) => {
                for imp in reader {
                    let imp =
                        imp.map_err(|e| SongBoxError::InstrumentationError(e.to_string()))?;
                    if matches!(imp.ty, wasmparser::TypeRef::Global(_)) {
                        num_imported_globals += 1;
                    }
                }
            }
            Payload::GlobalSection(reader) => {
                for (i, g) in reader.into_iter().enumerate() {
                    let g = g.map_err(|e| SongBoxError::InstrumentationError(e.to_string()))?;
                    if g.ty.mutable {
                        check_mutable_global_valtype(g.ty.content_type)?;
                        mutable_set.insert(num_imported_globals + i as u32);
                    }
                }
            }
            Payload::ExportSection(reader) => {
                for exp in reader {
                    let exp =
                        exp.map_err(|e| SongBoxError::InstrumentationError(e.to_string()))?;
                    if exp.kind == ExternalKind::Global && mutable_set.contains(&exp.index) {
                        exports.push((exp.index, exp.name.to_string()));
                    }
                }
            }
            _ => {}
        }
    }
    exports.sort_by_key(|(idx, _)| *idx);
    // Deduplicate by global index so each mutable global is captured/restored exactly once.
    exports.dedup_by_key(|(idx, _)| *idx);
    Ok(exports.into_iter().map(|(_, name)| name).collect())
}

pub(crate) fn ensure_secure_cache_dir(dir: &Path) -> Result<()> {
    if let Ok(meta) = fs::symlink_metadata(dir) {
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            return Err(SongBoxError::ProtocolError(format!(
                "refusing non-directory or symlinked cache path: {}",
                dir.display()
            )));
        }
    }
    fs::create_dir_all(dir)?;
    let meta = fs::symlink_metadata(dir)?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(SongBoxError::ProtocolError(format!(
            "refusing non-directory or symlinked cache path: {}",
            dir.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

pub(crate) fn write_private_new_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    file.write_all(bytes)?;
    Ok(())
}

pub(crate) fn is_safe_cached_file(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_file() {
        let _ = fs::remove_file(path);
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if (meta.permissions().mode() & 0o022) != 0 {
            let _ = fs::remove_file(path);
            return false;
        }
    }
    true
}

pub struct AotCacheManager {
    cache_dir: PathBuf,
    engine_config_tag: String,
}

impl AotCacheManager {
    pub fn new(cache_dir: impl AsRef<Path>, engine_config_tag: impl Into<String>) -> Result<Self> {
        let dir = cache_dir.as_ref().to_path_buf();
        ensure_secure_cache_dir(&dir)?;
        Ok(Self {
            cache_dir: dir,
            engine_config_tag: engine_config_tag.into(),
        })
    }

    pub fn load_or_compile(
        &self,
        engine: &Engine,
        wasm_bytes: &[u8],
    ) -> Result<(Module, AotArtifactInfo)> {
        let (instrumented, mut_global_names) = instrument_mutable_globals(wasm_bytes)?;
        let can_fast_reset = check_can_fast_reset(&instrumented);
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"songbox:cwasm:v1:");
        hasher.update(self.engine_config_tag.as_bytes());
        hasher.update(b":");
        hasher.update(&instrumented);
        let key_hex = hasher.finalize().to_hex().to_string();
        let cwasm_path = self.cache_dir.join(format!("{key_hex}.cwasm"));

        if is_safe_cached_file(&cwasm_path) {
            let cwasm_len = fs::symlink_metadata(&cwasm_path)?.len() as usize;
            // SAFETY: Cache file is verified to be a non-symlink regular file (not
            // group/world-writable) inside a 0700 cache directory keyed by BLAKE3 of
            // engine config tag and instrumented wasm produced atomically by this version.
            match unsafe { Module::deserialize_file(engine, &cwasm_path) } {
                Ok(module) => {
                    return Ok((
                        module,
                        AotArtifactInfo {
                            cache_key_hex: key_hex,
                            cwasm_path,
                            wasm_bytes_len: wasm_bytes.len(),
                            cwasm_bytes_len: cwasm_len,
                            cache_hit: true,
                            exported_mut_globals: mut_global_names,
                            can_fast_reset,
                        },
                    ));
                }
                Err(_) => {
                    let _ = fs::remove_file(&cwasm_path);
                }
            }
        }

        let module = Module::new(engine, &instrumented)?;
        let cwasm_bytes = module.serialize()?;
        let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_path = self
            .cache_dir
            .join(format!("{key_hex}.{}.{seq}.tmp", std::process::id()));
        write_private_new_file(&tmp_path, &cwasm_bytes)?;
        if let Err(e) = fs::rename(&tmp_path, &cwasm_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(e.into());
        }
        if !fs::symlink_metadata(&cwasm_path)?.file_type().is_file() {
            let _ = fs::remove_file(&cwasm_path);
            return Err(SongBoxError::ProtocolError(
                "refusing non-regular .cwasm cache file".into(),
            ));
        }

        // Reload via deserialize_file so OS mmap shares read-only native code pages.
        let mmap_module = unsafe { Module::deserialize_file(engine, &cwasm_path) }?;

        Ok((
            mmap_module,
            AotArtifactInfo {
                cache_key_hex: key_hex,
                cwasm_path,
                wasm_bytes_len: wasm_bytes.len(),
                cwasm_bytes_len: cwasm_bytes.len(),
                cache_hit: false,
                exported_mut_globals: mut_global_names,
                can_fast_reset,
            },
        ))
    }
}
