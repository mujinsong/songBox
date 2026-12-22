use crate::host_bus::HostCtx;
use serde::{Deserialize, Serialize};
use smallvec::SmallVec;
use std::sync::Arc;
use wasmtime::Val;

pub const WASM_PAGE_SIZE: usize = 65_536;
pub const SMALL_SNAPSHOT_THRESHOLD_BYTES: usize = 256 * 1024;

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

/// Two-tier adaptive linear memory snapshot:
/// - `SmallTrimmed`: <= 256 KiB active state, trims trailing zero words into compact `Arc<[u8]>`.
/// - `LargeCowPages`: > 256 KiB linear memory, stores 64 KiB page-level Copy-on-Write blocks
///   sharing unchanged `Arc<[u8; 65536]>` pointers with the parent snapshot.
#[derive(Debug, Clone)]
pub enum MemorySnapshot {
    SmallTrimmed {
        wasm_page_count: u32,
        trimmed_data: Arc<[u8]>,
    },
    LargeCowPages {
        wasm_page_count: u32,
        pages: Arc<[Arc<[u8; WASM_PAGE_SIZE]>]>,
        reused_pages_from_parent: usize,
    },
}

impl MemorySnapshot {
    pub fn capture(mem: &[u8], parent: Option<&MemorySnapshot>) -> Self {
        let wasm_page_count = (mem.len() / WASM_PAGE_SIZE) as u32;
        if mem.len() <= SMALL_SNAPSHOT_THRESHOLD_BYTES {
            let trimmed_len = trimmed_active_len(mem);
            let trimmed_data: Arc<[u8]> = Arc::from(&mem[..trimmed_len]);
            return Self::SmallTrimmed {
                wasm_page_count,
                trimmed_data,
            };
        }

        let parent_pages = match parent {
            Some(Self::LargeCowPages { pages, .. }) => Some(pages.as_ref()),
            _ => None,
        };
        let mut out_pages = Vec::with_capacity(wasm_page_count as usize);
        let mut reused = 0usize;
        for page_idx in 0..(wasm_page_count as usize) {
            let start = page_idx * WASM_PAGE_SIZE;
            let slice = &mem[start..start + WASM_PAGE_SIZE];
            if let Some(pp) = parent_pages {
                if let Some(existing) = pp.get(page_idx) {
                    if existing.as_slice() == slice {
                        out_pages.push(Arc::clone(existing));
                        reused += 1;
                        continue;
                    }
                }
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
            Self::SmallTrimmed {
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
            Self::SmallTrimmed { trimmed_data, .. } => trimmed_data.len(),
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
            Self::SmallTrimmed { .. } => 0,
            Self::LargeCowPages {
                reused_pages_from_parent,
                ..
            } => *reused_pages_from_parent,
        }
    }

    /// Zero-`madvise` userspace restore directly into a pre-allocated Wasm linear memory slice.
    pub fn restore_into(
        &self,
        dst: &mut [u8],
        prev_dirty_high_water: usize,
        prev_page_ptrs: &mut Vec<usize>,
    ) -> usize {
        match self {
            Self::SmallTrimmed { trimmed_data, .. } => {
                let n = trimmed_data.len().min(dst.len());
                dst[..n].copy_from_slice(&trimmed_data[..n]);
                let clear_end = prev_dirty_high_water.max(n).min(dst.len());
                if clear_end > n {
                    dst[n..clear_end].fill(0);
                }
                prev_page_ptrs.clear();
                n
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
                        // Identical shared CoW Arc page already resident in this worker slot.
                        continue;
                    }
                    dst[start..start + WASM_PAGE_SIZE].copy_from_slice(page.as_slice());
                }
                let clear_end = prev_dirty_high_water.max(max_len).min(dst.len());
                if clear_end > max_len {
                    dst[max_len..clear_end].fill(0);
                }
                prev_page_ptrs.clear();
                prev_page_ptrs.extend(pages.iter().map(|p| Arc::as_ptr(p) as usize));
                max_len
            }
        }
    }

    pub fn hash_into(&self, hasher: &mut blake3::Hasher) {
        hasher.update(&self.wasm_page_count().to_le_bytes());
        match self {
            Self::SmallTrimmed { trimmed_data, .. } => {
                hasher.update(&(trimmed_data.len() as u64).to_le_bytes());
                hasher.update(trimmed_data.as_ref());
            }
            Self::LargeCowPages { pages, .. } => {
                for p in pages.iter() {
                    hasher.update(p.as_slice());
                }
            }
        }
    }
}

/// Fast word-aligned trailing zero scan so compact small snapshots skip untouched heap tails.
pub fn trimmed_active_len(mem: &[u8]) -> usize {
    let mut end = mem.len();
    while end >= 8 {
        let word = u64::from_ne_bytes(mem[end - 8..end].try_into().unwrap());
        if word != 0 {
            break;
        }
        end -= 8;
    }
    while end > 0 && mem[end - 1] == 0 {
        end -= 1;
    }
    // Round up to 8-byte boundary inside buffer for fast aligned copies.
    (end + 7) & !7
}

#[derive(Debug, Clone)]
pub struct TripletSnapshot {
    pub memory: MemorySnapshot,
    pub globals: SmallVec<[GlobalValue; 8]>,
    pub host_ctx: HostCtx,
    pub canonical_state_hash: [u8; 32],
    pub raw_memory_hash: [u8; 32],
}

impl TripletSnapshot {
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
