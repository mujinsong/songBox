use crate::host_bus::HostCtx;
use serde::{Deserialize, Serialize};
use smallvec::SmallVec;
use std::sync::{Arc, LazyLock, OnceLock};
use wasmtime::Val;

pub const WASM_PAGE_SIZE: usize = 65_536;
pub const SMALL_CHUNK_SIZE: usize = 4_096;
pub const SMALL_SNAPSHOT_THRESHOLD_BYTES: usize = 256 * 1024;

static ZERO_CHUNK_4K: LazyLock<Arc<[u8; SMALL_CHUNK_SIZE]>> =
    LazyLock::new(|| Arc::new([0u8; SMALL_CHUNK_SIZE]));
static ZERO_PAGE_64K: LazyLock<Arc<[u8; WASM_PAGE_SIZE]>> =
    LazyLock::new(|| Arc::from(Box::new([0u8; WASM_PAGE_SIZE])));

#[inline]
pub fn zero_chunk_4k_ptr() -> usize {
    Arc::as_ptr(&ZERO_CHUNK_4K) as usize
}

#[inline]
pub fn zero_page_64k_ptr() -> usize {
    Arc::as_ptr(&ZERO_PAGE_64K) as usize
}

#[inline]
fn is_all_zero(slice: &[u8]) -> bool {
    let mut chunks = slice.chunks_exact(8);
    for w in &mut chunks {
        if u64::from_ne_bytes(w.try_into().unwrap()) != 0 {
            return false;
        }
    }
    chunks.remainder().iter().all(|&b| b == 0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GlobalValue {
    I32(i32),
    I64(i64),
    F32(u32),
    F64(u64),
}

impl GlobalValue {
    pub fn from_val(v: &Val) -> Option<Self> {
        match v {
            Val::I32(x) => Some(Self::I32(*x)),
            Val::I64(x) => Some(Self::I64(*x)),
            Val::F32(x) => Some(Self::F32(*x)),
            Val::F64(x) => Some(Self::F64(*x)),
            _ => None,
        }
    }

    pub fn to_val(self) -> Val {
        match self {
            Self::I32(x) => Val::I32(x),
            Self::I64(x) => Val::I64(x),
            Self::F32(x) => Val::F32(x),
            Self::F64(x) => Val::F64(x),
        }
    }

    pub fn hash_into(&self, hasher: &mut blake3::Hasher) {
        match self {
            Self::I32(x) => {
                hasher.update(&[1]);
                hasher.update(&x.to_le_bytes());
            }
            Self::I64(x) => {
                hasher.update(&[2]);
                hasher.update(&x.to_le_bytes());
            }
            Self::F32(x) => {
                hasher.update(&[3]);
                hasher.update(&x.to_le_bytes());
            }
            Self::F64(x) => {
                hasher.update(&[4]);
                hasher.update(&x.to_le_bytes());
            }
        }
    }
}

/// Two-tier adaptive Copy-on-Write linear memory snapshot:
/// - `SmallCowChunks`: <= 256 KiB linear memory, deduplicates 4 KiB sub-pages against a global
///   zero chunk (`ZERO_CHUNK_4K`) and unchanged parent chunks (`Arc::clone`).
/// - `LargeCowPages`: > 256 KiB linear memory, deduplicates 64 KiB Wasm pages against
///   `ZERO_PAGE_64K` and unchanged parent pages (`Arc::clone`).
#[derive(Debug, Clone)]
pub enum MemorySnapshot {
    SmallCowChunks {
        wasm_page_count: u32,
        chunks: Arc<[Arc<[u8; SMALL_CHUNK_SIZE]>]>,
        reused_or_zero_chunks: usize,
    },
    LargeCowPages {
        wasm_page_count: u32,
        pages: Arc<[Arc<[u8; WASM_PAGE_SIZE]>]>,
        reused_pages_from_parent: usize,
    },
}

impl MemorySnapshot {
    pub fn capture(mem: &[u8], parent: Option<&MemorySnapshot>) -> Self {
        Self::capture_with_zero_prefix(mem, parent, 0)
    }

    pub fn capture_with_zero_prefix(
        mem: &[u8],
        parent: Option<&MemorySnapshot>,
        known_zero_prefix_bytes: usize,
    ) -> Self {
        let wasm_page_count = (mem.len() / WASM_PAGE_SIZE) as u32;
        if mem.len() <= SMALL_SNAPSHOT_THRESHOLD_BYTES {
            let num_chunks = mem.len() / SMALL_CHUNK_SIZE;
            let zero_prefix_chunks = (known_zero_prefix_bytes / SMALL_CHUNK_SIZE).min(num_chunks);
            let parent_chunks = match parent {
                Some(Self::SmallCowChunks { chunks, .. }) => Some(chunks.as_ref()),
                _ => None,
            };
            let mut out_chunks = Vec::with_capacity(num_chunks);
            let mut reused_or_zero = 0usize;
            for idx in 0..num_chunks {
                let start = idx * SMALL_CHUNK_SIZE;
                let slice = &mem[start..start + SMALL_CHUNK_SIZE];
                if idx < zero_prefix_chunks {
                    debug_assert!(is_all_zero(slice));
                    out_chunks.push(Arc::clone(&ZERO_CHUNK_4K));
                    reused_or_zero += 1;
                    continue;
                }
                if is_all_zero(slice) {
                    out_chunks.push(Arc::clone(&ZERO_CHUNK_4K));
                    reused_or_zero += 1;
                    continue;
                }
                if let Some(pc) = parent_chunks {
                    if let Some(existing) = pc.get(idx) {
                        if existing.as_slice() == slice {
                            out_chunks.push(Arc::clone(existing));
                            reused_or_zero += 1;
                            continue;
                        }
                    }
                }
                let mut boxed = Box::new([0u8; SMALL_CHUNK_SIZE]);
                boxed.copy_from_slice(slice);
                out_chunks.push(Arc::from(boxed));
            }
            return Self::SmallCowChunks {
                wasm_page_count,
                chunks: Arc::from(out_chunks),
                reused_or_zero_chunks: reused_or_zero,
            };
        }

        let zero_prefix_pages =
            (known_zero_prefix_bytes / WASM_PAGE_SIZE).min(wasm_page_count as usize);
        let parent_pages = match parent {
            Some(Self::LargeCowPages { pages, .. }) => Some(pages.as_ref()),
            _ => None,
        };
        let mut out_pages = Vec::with_capacity(wasm_page_count as usize);
        let mut reused = 0usize;
        for page_idx in 0..(wasm_page_count as usize) {
            let start = page_idx * WASM_PAGE_SIZE;
            let slice = &mem[start..start + WASM_PAGE_SIZE];
            if page_idx < zero_prefix_pages {
                debug_assert!(is_all_zero(slice));
                if let Some(pp) = parent_pages {
                    if let Some(existing) = pp.get(page_idx) {
                        if Arc::ptr_eq(existing, &ZERO_PAGE_64K) {
                            reused += 1;
                        }
                    }
                }
                out_pages.push(Arc::clone(&ZERO_PAGE_64K));
                continue;
            }
            if let Some(pp) = parent_pages {
                if let Some(existing) = pp.get(page_idx) {
                    if existing.as_slice() == slice {
                        out_pages.push(Arc::clone(existing));
                        reused += 1;
                        continue;
                    }
                }
            }
            if is_all_zero(slice) {
                out_pages.push(Arc::clone(&ZERO_PAGE_64K));
                continue;
            }
            let mut boxed = Box::new([0u8; WASM_PAGE_SIZE]);
            boxed.copy_from_slice(slice);
            out_pages.push(Arc::from(boxed));
        }
        Self::LargeCowPages {
            wasm_page_count,
            pages: Arc::from(out_pages),
            reused_pages_from_parent: reused,
        }
    }

    pub fn wasm_page_count(&self) -> u32 {
        match self {
            Self::SmallCowChunks {
                wasm_page_count, ..
            } => *wasm_page_count,
            Self::LargeCowPages {
                wasm_page_count, ..
            } => *wasm_page_count,
        }
    }

    pub fn total_logical_bytes(&self) -> usize {
        self.wasm_page_count() as usize * WASM_PAGE_SIZE
    }

    pub fn stored_bytes(&self) -> usize {
        match self {
            Self::SmallCowChunks {
                chunks,
                reused_or_zero_chunks,
                ..
            } => (chunks.len().saturating_sub(*reused_or_zero_chunks)) * SMALL_CHUNK_SIZE,
            Self::LargeCowPages {
                pages,
                reused_pages_from_parent,
                ..
            } => (pages.len().saturating_sub(*reused_pages_from_parent)) * WASM_PAGE_SIZE,
        }
    }

    pub fn is_cow_tier(&self) -> bool {
        matches!(self, Self::LargeCowPages { .. })
    }

    pub fn reused_pages(&self) -> usize {
        match self {
            Self::SmallCowChunks {
                reused_or_zero_chunks,
                ..
            } => *reused_or_zero_chunks,
            Self::LargeCowPages {
                reused_pages_from_parent,
                ..
            } => *reused_pages_from_parent,
        }
    }

    pub fn populate_loaded_ptrs(
        &self,
        loaded_small_ptrs: &mut Vec<usize>,
        loaded_page_ptrs: &mut Vec<usize>,
    ) {
        match self {
            Self::SmallCowChunks { chunks, .. } => {
                loaded_page_ptrs.clear();
                loaded_small_ptrs.clear();
                loaded_small_ptrs.extend(chunks.iter().map(|c| Arc::as_ptr(c) as usize));
            }
            Self::LargeCowPages { pages, .. } => {
                loaded_small_ptrs.clear();
                loaded_page_ptrs.clear();
                loaded_page_ptrs.extend(pages.iter().map(|p| Arc::as_ptr(p) as usize));
            }
        }
    }

    /// Zero-`madvise` userspace restore directly into a pre-allocated Wasm linear memory slice.
    /// Skips any 4 KiB chunk or 64 KiB page whose `Arc` pointer is already resident in this worker.
    pub fn restore_into(
        &self,
        dst: &mut [u8],
        prev_dirty_high_water: usize,
        prev_small_ptrs: &mut Vec<usize>,
        prev_page_ptrs: &mut Vec<usize>,
    ) -> usize {
        match self {
            Self::SmallCowChunks { chunks, .. } => {
                let total = chunks.len() * SMALL_CHUNK_SIZE;
                let max_len = total.min(dst.len());
                let check_ptrs = prev_small_ptrs.len() == chunks.len();
                for (i, chunk) in chunks.iter().enumerate() {
                    let start = i * SMALL_CHUNK_SIZE;
                    if start + SMALL_CHUNK_SIZE > dst.len() {
                        break;
                    }
                    let ptr = Arc::as_ptr(chunk) as usize;
                    if check_ptrs && prev_small_ptrs[i] == ptr {
                        continue;
                    }
                    dst[start..start + SMALL_CHUNK_SIZE].copy_from_slice(chunk.as_slice());
                }
                let clear_end = prev_dirty_high_water.max(max_len).min(dst.len());
                if clear_end > max_len {
                    dst[max_len..clear_end].fill(0);
                }
                prev_page_ptrs.clear();
                prev_small_ptrs.clear();
                prev_small_ptrs.extend(chunks.iter().map(|c| Arc::as_ptr(c) as usize));
                max_len
            }
            Self::LargeCowPages { pages, .. } => {
                let total = pages.len() * WASM_PAGE_SIZE;
                let max_len = total.min(dst.len());
                let check_ptrs = prev_page_ptrs.len() == pages.len();
                for (i, page) in pages.iter().enumerate() {
                    let start = i * WASM_PAGE_SIZE;
                    if start + WASM_PAGE_SIZE > dst.len() {
                        break;
                    }
                    let ptr = Arc::as_ptr(page) as usize;
                    if check_ptrs && prev_page_ptrs[i] == ptr {
                        continue;
                    }
                    dst[start..start + WASM_PAGE_SIZE].copy_from_slice(page.as_slice());
                }
                let clear_end = prev_dirty_high_water.max(max_len).min(dst.len());
                if clear_end > max_len {
                    dst[max_len..clear_end].fill(0);
                }
                prev_small_ptrs.clear();
                prev_page_ptrs.clear();
                prev_page_ptrs.extend(pages.iter().map(|p| Arc::as_ptr(p) as usize));
                max_len
            }
        }
    }

    pub fn hash_into(&self, hasher: &mut blake3::Hasher) {
        hasher.update(&self.wasm_page_count().to_le_bytes());
        match self {
            Self::SmallCowChunks { chunks, .. } => {
                for c in chunks.iter() {
                    hasher.update(c.as_slice());
                }
            }
            Self::LargeCowPages { pages, .. } => {
                for p in pages.iter() {
                    hasher.update(p.as_slice());
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct TripletSnapshot {
    pub memory: MemorySnapshot,
    pub globals: SmallVec<[GlobalValue; 8]>,
    pub host_ctx: HostCtx,
    pub canonical_state_hash: OnceLock<[u8; 32]>,
    pub raw_memory_hash: OnceLock<[u8; 32]>,
}

impl TripletSnapshot {
    pub fn clone_with_host_ctx(&self, host_ctx: HostCtx) -> Self {
        Self {
            memory: self.memory.clone(),
            globals: self.globals.clone(),
            host_ctx,
            canonical_state_hash: OnceLock::new(),
            raw_memory_hash: OnceLock::new(),
        }
    }

    pub fn compute_raw_memory_hash(
        memory: &MemorySnapshot,
        globals: &[GlobalValue],
        host_ctx: &HostCtx,
    ) -> [u8; 32] {
        let mut h = blake3::Hasher::new();
        memory.hash_into(&mut h);
        h.update(&(globals.len() as u64).to_le_bytes());
        for g in globals {
            g.hash_into(&mut h);
        }
        host_ctx.update_canonical_hash(&mut h);
        *h.finalize().as_bytes()
    }

    pub fn compute_canonical_state_hash(
        canonical_guest_json: &[u8],
        host_ctx: &HostCtx,
    ) -> [u8; 32] {
        let mut h = blake3::Hasher::new();
        h.update(b"songbox:state:v1:");
        h.update(canonical_guest_json);
        h.update(b":host:");
        host_ctx.update_canonical_hash(&mut h);
        *h.finalize().as_bytes()
    }
}
