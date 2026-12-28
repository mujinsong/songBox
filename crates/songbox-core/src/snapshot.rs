use crate::error::{Result, SongBoxError};
use crate::host_bus::{CapabilityPolicy, HostCtx, OutboxEvent, SemanticStubRegistry};
use rand::SeedableRng;
use rand_chacha::ChaCha8Rng;
use serde::{Deserialize, Serialize};
use smallvec::SmallVec;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use wasmtime::Val;

pub const WASM_PAGE_SIZE: usize = 65_536;
pub const SMALL_CHUNK_SIZE: usize = 4_096;
pub const SMALL_SNAPSHOT_THRESHOLD_BYTES: usize = 256 * 1024;
pub const SNAPSHOT_WIRE_MAGIC: &[u8; 4] = b"SBSN";
pub const SNAPSHOT_WIRE_VERSION: u8 = 1;
const MAX_SNAPSHOT_PAGES: u32 = 1024; // 64 MiB hard wire sanity cap

/// Resident version stamp stored in `HotWorker::loaded_*_stamps`:
/// - `0` = unknown/dirty (must overwrite)
/// - `1` (`ZERO_STAMP_SENTINEL`) = resident all-zero chunk/page
/// - `>= 2` = globally unique monotonic version stamp for a `CowChunk<N>`
///
/// Using monotonic 64-bit stamps instead of raw heap pointers eliminates allocator ABA
/// bugs and stays sound when unshared chunks are mutated in place via `Arc::get_mut`.
pub const ZERO_STAMP_SENTINEL: u64 = 1;
static NEXT_CHUNK_STAMP: AtomicU64 = AtomicU64::new(2);

#[inline]
pub fn next_chunk_stamp() -> u64 {
    NEXT_CHUNK_STAMP.fetch_add(1, Ordering::Relaxed)
}

#[derive(Debug, Clone)]
pub struct CowChunk<const N: usize> {
    pub stamp: u64,
    pub data: [u8; N],
}

#[inline]
fn new_cow_chunk<const N: usize>(slice: &[u8]) -> Arc<CowChunk<N>> {
    let mut boxed = Box::new(CowChunk {
        stamp: next_chunk_stamp(),
        data: [0u8; N],
    });
    boxed.data.copy_from_slice(slice);
    Arc::from(boxed)
}

static ZERO_BYTES_4K: [u8; SMALL_CHUNK_SIZE] = [0u8; SMALL_CHUNK_SIZE];
static ZERO_BYTES_64K: [u8; WASM_PAGE_SIZE] = [0u8; WASM_PAGE_SIZE];

#[inline]
pub(crate) fn is_all_zero(slice: &[u8]) -> bool {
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
    V128(u128),
}

impl GlobalValue {
    pub fn from_val(v: &Val) -> Option<Self> {
        match v {
            Val::I32(x) => Some(Self::I32(*x)),
            Val::I64(x) => Some(Self::I64(*x)),
            Val::F32(x) => Some(Self::F32(*x)),
            Val::F64(x) => Some(Self::F64(*x)),
            Val::V128(x) => Some(Self::V128(x.as_u128())),
            _ => None,
        }
    }

    pub fn to_val(self) -> Val {
        match self {
            Self::I32(x) => Val::I32(x),
            Self::I64(x) => Val::I64(x),
            Self::F32(x) => Val::F32(x),
            Self::F64(x) => Val::F64(x),
            Self::V128(x) => Val::V128(wasmtime::V128::from(x)),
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
            Self::V128(x) => {
                hasher.update(&[5]);
                hasher.update(&x.to_le_bytes());
            }
        }
    }
}

/// Two-tier adaptive Copy-on-Write linear memory snapshot using `None` for all-zero blocks
/// to eliminate cross-core atomic refcount traffic on a global zero `Arc`.
#[derive(Debug, Clone)]
pub enum MemorySnapshot {
    SmallCowChunks {
        wasm_page_count: u32,
        chunks: Arc<[Option<Arc<CowChunk<SMALL_CHUNK_SIZE>>>]>,
        reused_or_zero_chunks: usize,
    },
    LargeCowPages {
        wasm_page_count: u32,
        pages: Arc<[Option<Arc<CowChunk<WASM_PAGE_SIZE>>>]>,
        reused_pages_from_parent: usize,
    },
}

impl MemorySnapshot {
    pub fn capture(mem: &[u8], parent: Option<&MemorySnapshot>) -> Self {
        Self::capture_with_zero_prefix(mem, parent, 0)
    }

    /// Updates this snapshot in place with zero heap allocations when both the outer chunk
    /// slice and individual modified 4 KiB chunks are uniquely owned (`Arc::strong_count == 1`).
    /// Shared entries (`strong_count > 1`) fall back cleanly to Copy-on-Write allocation with
    /// fresh monotonic `CowChunk::stamp` values.
    pub fn update_in_place_with_zero_prefix(
        &mut self,
        mem: &[u8],
        known_zero_prefix_bytes: usize,
    ) {
    match self {
        Self::SmallCowChunks {
            wasm_page_count,
            chunks,
            reused_or_zero_chunks,
        } => {
            if mem.len() <= SMALL_SNAPSHOT_THRESHOLD_BYTES
                && (*wasm_page_count as usize) * WASM_PAGE_SIZE == mem.len()
            {
                if let Some(slice_mut) = Arc::get_mut(chunks) {
                    let num_chunks = mem.len() / SMALL_CHUNK_SIZE;
                    let zero_prefix_chunks =
                        (known_zero_prefix_bytes / SMALL_CHUNK_SIZE).min(num_chunks);
                    for slot in &mut slice_mut[..zero_prefix_chunks] {
                        *slot = None;
                    }
                    let mut zero_count = zero_prefix_chunks;
                    for (idx, slot) in slice_mut
                        .iter_mut()
                        .enumerate()
                        .skip(zero_prefix_chunks)
                        .take(num_chunks.saturating_sub(zero_prefix_chunks))
                    {
                        let start = idx * SMALL_CHUNK_SIZE;
                        let slice = &mem[start..start + SMALL_CHUNK_SIZE];
                        match slot {
                            Some(arc) => {
                                if arc.data.as_slice() == slice {
                                    if Arc::strong_count(arc) > 1 {
                                        zero_count += 1;
                                    }
                                    continue;
                                }
                                if is_all_zero(slice) {
                                    *slot = None;
                                    zero_count += 1;
                                } else if let Some(c_mut) = Arc::get_mut(arc) {
                                    c_mut.data.copy_from_slice(slice);
                                    c_mut.stamp = next_chunk_stamp();
                                } else {
                                    *slot = Some(new_cow_chunk::<SMALL_CHUNK_SIZE>(slice));
                                }
                            }
                            None => {
                                if is_all_zero(slice) {
                                    zero_count += 1;
                                } else {
                                    *slot = Some(new_cow_chunk::<SMALL_CHUNK_SIZE>(slice));
                                }
                            }
                        }
                    }
                    *reused_or_zero_chunks = zero_count;
                    return;
                }
            }
        }
        Self::LargeCowPages {
            wasm_page_count,
            pages,
            reused_pages_from_parent,
        } => {
            if mem.len() > SMALL_SNAPSHOT_THRESHOLD_BYTES
                && (*wasm_page_count as usize) * WASM_PAGE_SIZE == mem.len()
            {
                if let Some(slice_mut) = Arc::get_mut(pages) {
                    let num_pages = mem.len() / WASM_PAGE_SIZE;
                    let zero_prefix_pages =
                        (known_zero_prefix_bytes / WASM_PAGE_SIZE).min(num_pages);
                    for slot in &mut slice_mut[..zero_prefix_pages] {
                        *slot = None;
                    }
                    let mut reused = zero_prefix_pages;
                    for (idx, slot) in slice_mut
                        .iter_mut()
                        .enumerate()
                        .skip(zero_prefix_pages)
                        .take(num_pages.saturating_sub(zero_prefix_pages))
                    {
                        let start = idx * WASM_PAGE_SIZE;
                        let slice = &mem[start..start + WASM_PAGE_SIZE];
                        match slot {
                            Some(arc) => {
                                if arc.data.as_slice() == slice {
                                    reused += 1;
                                    continue;
                                }
                                if is_all_zero(slice) {
                                    *slot = None;
                                    reused += 1;
                                } else if let Some(p_mut) = Arc::get_mut(arc) {
                                    p_mut.data.copy_from_slice(slice);
                                    p_mut.stamp = next_chunk_stamp();
                                } else {
                                    *slot = Some(new_cow_chunk::<WASM_PAGE_SIZE>(slice));
                                }
                            }
                            None => {
                                if is_all_zero(slice) {
                                    reused += 1;
                                } else {
                                    *slot = Some(new_cow_chunk::<WASM_PAGE_SIZE>(slice));
                                }
                            }
                        }
                    }
                    *reused_pages_from_parent = reused;
                    return;
                }
            }
        }
    }
        *self = Self::capture_with_zero_prefix(mem, Some(self), known_zero_prefix_bytes);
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
                Some(Self::SmallCowChunks {
                    wasm_page_count: p_pages,
                    chunks,
                    ..
                }) if *p_pages == wasm_page_count => Some(chunks),
                _ => None,
            };
            if let Some(p_chunks) = parent_chunks {
                if p_chunks.len() == num_chunks
                    && p_chunks[..zero_prefix_chunks].iter().all(Option::is_none)
                {
                    let mut first_diff = None;
                    for idx in zero_prefix_chunks..num_chunks {
                        let start = idx * SMALL_CHUNK_SIZE;
                        let slice = &mem[start..start + SMALL_CHUNK_SIZE];
                        let same = match &p_chunks[idx] {
                            Some(existing) => existing.data.as_slice() == slice,
                            None => is_all_zero(slice),
                        };
                        if !same {
                            first_diff = Some(idx);
                            break;
                        }
                    }
                    let Some(first_idx) = first_diff else {
                        return Self::SmallCowChunks {
                            wasm_page_count,
                            chunks: Arc::clone(p_chunks),
                            reused_or_zero_chunks: num_chunks,
                        };
                    };
                    let mut out_chunks = Vec::with_capacity(num_chunks);
                    for existing in &p_chunks[..first_idx] {
                        out_chunks.push(existing.as_ref().map(Arc::clone));
                    }
                    let mut reused_or_zero = first_idx;
                    for idx in first_idx..num_chunks {
                        let start = idx * SMALL_CHUNK_SIZE;
                        let slice = &mem[start..start + SMALL_CHUNK_SIZE];
                        if idx > first_idx {
                            match &p_chunks[idx] {
                                Some(existing) => {
                                    if existing.data.as_slice() == slice {
                                        out_chunks.push(Some(Arc::clone(existing)));
                                        reused_or_zero += 1;
                                        continue;
                                    }
                                    if is_all_zero(slice) {
                                        out_chunks.push(None);
                                        reused_or_zero += 1;
                                        continue;
                                    }
                                }
                                None => {
                                    if is_all_zero(slice) {
                                        out_chunks.push(None);
                                        reused_or_zero += 1;
                                        continue;
                                    }
                                }
                            }
                        } else if is_all_zero(slice) {
                            out_chunks.push(None);
                            reused_or_zero += 1;
                            continue;
                        }
                        out_chunks.push(Some(new_cow_chunk::<SMALL_CHUNK_SIZE>(slice)));
                    }
                    return Self::SmallCowChunks {
                        wasm_page_count,
                        chunks: Arc::from(out_chunks),
                        reused_or_zero_chunks: reused_or_zero,
                    };
                }
            }
            let mut out_chunks = Vec::with_capacity(num_chunks);
            let mut reused_or_zero = 0usize;
            for idx in 0..num_chunks {
                let start = idx * SMALL_CHUNK_SIZE;
                let slice = &mem[start..start + SMALL_CHUNK_SIZE];
                if idx < zero_prefix_chunks {
                    debug_assert!(is_all_zero(slice));
                    out_chunks.push(None);
                    reused_or_zero += 1;
                    continue;
                }
                match parent_chunks.and_then(|pc| pc.get(idx)) {
                    Some(Some(existing)) => {
                        if existing.data.as_slice() == slice {
                            out_chunks.push(Some(Arc::clone(existing)));
                            reused_or_zero += 1;
                            continue;
                        }
                        if is_all_zero(slice) {
                            out_chunks.push(None);
                            reused_or_zero += 1;
                            continue;
                        }
                    }
                    Some(None) | None => {
                        if is_all_zero(slice) {
                            out_chunks.push(None);
                            reused_or_zero += 1;
                            continue;
                        }
                    }
                }
                out_chunks.push(Some(new_cow_chunk::<SMALL_CHUNK_SIZE>(slice)));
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
                if parent_pages.is_some() {
                    reused += 1;
                }
                out_pages.push(None);
                continue;
            }
            if let Some(pp) = parent_pages {
                match pp.get(page_idx) {
                    Some(Some(existing)) => {
                        if existing.data.as_slice() == slice {
                            out_pages.push(Some(Arc::clone(existing)));
                            reused += 1;
                            continue;
                        }
                    }
                    Some(None) => {
                        if is_all_zero(slice) {
                            out_pages.push(None);
                            reused += 1;
                            continue;
                        }
                    }
                    None => {}
                }
            }
            if is_all_zero(slice) {
                if parent_pages.is_some() {
                    reused += 1;
                }
                out_pages.push(None);
                continue;
            }
            out_pages.push(Some(new_cow_chunk::<WASM_PAGE_SIZE>(slice)));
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
            } => {
                let allocated_pages = if *reused_pages_from_parent == 0 {
                    pages.iter().filter(|p| p.is_some()).count()
                } else {
                    pages.len().saturating_sub(*reused_pages_from_parent)
                };
                allocated_pages * WASM_PAGE_SIZE
            }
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

    pub fn populate_loaded_stamps(
        &self,
        loaded_small_stamps: &mut Vec<u64>,
        loaded_page_stamps: &mut Vec<u64>,
    ) {
        match self {
            Self::SmallCowChunks { chunks, .. } => {
                loaded_page_stamps.clear();
                loaded_small_stamps.resize(chunks.len(), 0);
                for (slot, c) in loaded_small_stamps.iter_mut().zip(chunks.iter()) {
                    *slot = match c {
                        Some(arc) => arc.stamp,
                        None => ZERO_STAMP_SENTINEL,
                    };
                }
            }
            Self::LargeCowPages { pages, .. } => {
                loaded_small_stamps.clear();
                loaded_page_stamps.resize(pages.len(), 0);
                for (slot, p) in loaded_page_stamps.iter_mut().zip(pages.iter()) {
                    *slot = match p {
                        Some(arc) => arc.stamp,
                        None => ZERO_STAMP_SENTINEL,
                    };
                }
            }
        }
    }

    /// Zero-`madvise` userspace restore directly into a pre-allocated Wasm linear memory slice.
    /// Skips any 4 KiB chunk or 64 KiB page whose monotonic stamp or `ZERO_STAMP_SENTINEL` is already resident.
    pub fn restore_into(
        &self,
        dst: &mut [u8],
        prev_dirty_high_water: usize,
        prev_small_stamps: &mut Vec<u64>,
        prev_page_stamps: &mut Vec<u64>,
    ) -> usize {
        match self {
            Self::SmallCowChunks { chunks, .. } => {
                let total = chunks.len() * SMALL_CHUNK_SIZE;
                let max_len = total.min(dst.len());
                let check_stamps = prev_small_stamps.len() == chunks.len();
                for (i, chunk) in chunks.iter().enumerate() {
                    let start = i * SMALL_CHUNK_SIZE;
                    if start + SMALL_CHUNK_SIZE > dst.len() {
                        break;
                    }
                    match chunk {
                        None => {
                            if !(check_stamps && prev_small_stamps[i] == ZERO_STAMP_SENTINEL) {
                                dst[start..start + SMALL_CHUNK_SIZE].fill(0);
                            }
                        }
                        Some(arc) => {
                            if !(check_stamps && prev_small_stamps[i] == arc.stamp) {
                                dst[start..start + SMALL_CHUNK_SIZE]
                                    .copy_from_slice(arc.data.as_slice());
                            }
                        }
                    }
                }
                let clear_end = prev_dirty_high_water.max(max_len).min(dst.len());
                if clear_end > max_len {
                    dst[max_len..clear_end].fill(0);
                }
                prev_page_stamps.clear();
                prev_small_stamps.resize(chunks.len(), 0);
                for (slot, c) in prev_small_stamps.iter_mut().zip(chunks.iter()) {
                    *slot = match c {
                        Some(arc) => arc.stamp,
                        None => ZERO_STAMP_SENTINEL,
                    };
                }
                max_len
            }
            Self::LargeCowPages { pages, .. } => {
                let total = pages.len() * WASM_PAGE_SIZE;
                let max_len = total.min(dst.len());
                let check_stamps = prev_page_stamps.len() == pages.len();
                for (i, page) in pages.iter().enumerate() {
                    let start = i * WASM_PAGE_SIZE;
                    if start + WASM_PAGE_SIZE > dst.len() {
                        break;
                    }
                    match page {
                        None => {
                            if !(check_stamps && prev_page_stamps[i] == ZERO_STAMP_SENTINEL) {
                                dst[start..start + WASM_PAGE_SIZE].fill(0);
                            }
                        }
                        Some(arc) => {
                            if !(check_stamps && prev_page_stamps[i] == arc.stamp) {
                                dst[start..start + WASM_PAGE_SIZE]
                                    .copy_from_slice(arc.data.as_slice());
                            }
                        }
                    }
                }
                let clear_end = prev_dirty_high_water.max(max_len).min(dst.len());
                if clear_end > max_len {
                    dst[max_len..clear_end].fill(0);
                }
                prev_small_stamps.clear();
                prev_page_stamps.resize(pages.len(), 0);
                for (slot, p) in prev_page_stamps.iter_mut().zip(pages.iter()) {
                    *slot = match p {
                        Some(arc) => arc.stamp,
                        None => ZERO_STAMP_SENTINEL,
                    };
                }
                max_len
            }
        }
    }

    /// Refreshes monotonic resident stamps after a non-trapping read-only guest call
    /// (`guest_verify` / `guest_canonical_state`), zeroing only dirty bytes in the reserved
    /// MMIO prefix and keeping untouched clean CoW chunks/pages stamped for subsequent swaps.
    pub fn refresh_clean_stamps(
        &self,
        dst: &mut [u8],
        zero_prefix_bytes: usize,
        loaded_small_stamps: &mut Vec<u64>,
        loaded_page_stamps: &mut Vec<u64>,
    ) {
        match self {
            Self::SmallCowChunks { chunks, .. } => {
                loaded_page_stamps.clear();
                loaded_small_stamps.resize(chunks.len(), 0);
                let zero_chunks = (zero_prefix_bytes / SMALL_CHUNK_SIZE).min(chunks.len());
                for (i, chunk) in chunks.iter().enumerate() {
                    let start = i * SMALL_CHUNK_SIZE;
                    if start + SMALL_CHUNK_SIZE > dst.len() {
                        loaded_small_stamps[i] = 0;
                        continue;
                    }
                    let slice = &mut dst[start..start + SMALL_CHUNK_SIZE];
                    if i < zero_chunks {
                        if !is_all_zero(slice) {
                            slice.fill(0);
                        }
                        loaded_small_stamps[i] = ZERO_STAMP_SENTINEL;
                    } else {
                        loaded_small_stamps[i] = match chunk {
                            None => {
                                if is_all_zero(slice) {
                                    ZERO_STAMP_SENTINEL
                                } else {
                                    0
                                }
                            }
                            Some(arc) => {
                                // Unshared chunks cannot match any other env's stamp; skip memcmp.
                                if Arc::strong_count(arc) > 1 && slice == arc.data.as_slice() {
                                    arc.stamp
                                } else {
                                    0
                                }
                            }
                        };
                    }
                }
            }
            Self::LargeCowPages { pages, .. } => {
                loaded_small_stamps.clear();
                loaded_page_stamps.resize(pages.len(), 0);
                let zero_pages = (zero_prefix_bytes / WASM_PAGE_SIZE).min(pages.len());
                for (i, page) in pages.iter().enumerate() {
                    let start = i * WASM_PAGE_SIZE;
                    if start + WASM_PAGE_SIZE > dst.len() {
                        loaded_page_stamps[i] = 0;
                        continue;
                    }
                    let slice = &mut dst[start..start + WASM_PAGE_SIZE];
                    if i < zero_pages {
                        if !is_all_zero(slice) {
                            slice.fill(0);
                        }
                        loaded_page_stamps[i] = ZERO_STAMP_SENTINEL;
                    } else {
                        loaded_page_stamps[i] = match page {
                            None => {
                                if is_all_zero(slice) {
                                    ZERO_STAMP_SENTINEL
                                } else {
                                    0
                                }
                            }
                            Some(arc) => {
                                // Unshared pages cannot match any other env's stamp; skip memcmp.
                                if Arc::strong_count(arc) > 1 && slice == arc.data.as_slice() {
                                    arc.stamp
                                } else {
                                    0
                                }
                            }
                        };
                    }
                }
            }
        }
    }

    /// Repairs only dirty heap chunks/pages after a non-trapping read-only guest call
    /// (`guest_verify` / `guest_canonical_state`), preserving the already-zeroed MMIO prefix.
    pub fn repair_dirty_tail(&self, dst: &mut [u8], clean_prefix_bytes: usize) {
        match self {
            Self::SmallCowChunks { chunks, .. } => {
                let start_idx = (clean_prefix_bytes / SMALL_CHUNK_SIZE).min(chunks.len());
                for (i, chunk) in chunks.iter().enumerate().skip(start_idx) {
                    let start = i * SMALL_CHUNK_SIZE;
                    if start + SMALL_CHUNK_SIZE > dst.len() {
                        break;
                    }
                    let slice = &mut dst[start..start + SMALL_CHUNK_SIZE];
                    match chunk {
                        None => {
                            if !is_all_zero(slice) {
                                slice.fill(0);
                            }
                        }
                        Some(arc) => {
                            if slice != arc.data.as_slice() {
                                slice.copy_from_slice(arc.data.as_slice());
                            }
                        }
                    }
                }
            }
            Self::LargeCowPages { pages, .. } => {
                let start_idx = (clean_prefix_bytes / WASM_PAGE_SIZE).min(pages.len());
                for (i, page) in pages.iter().enumerate().skip(start_idx) {
                    let start = i * WASM_PAGE_SIZE;
                    if start + WASM_PAGE_SIZE > dst.len() {
                        break;
                    }
                    let slice = &mut dst[start..start + WASM_PAGE_SIZE];
                    match page {
                        None => {
                            if !is_all_zero(slice) {
                                slice.fill(0);
                            }
                        }
                        Some(arc) => {
                            if slice != arc.data.as_slice() {
                                slice.copy_from_slice(arc.data.as_slice());
                            }
                        }
                    }
                }
            }
        }
    }

    pub fn hash_into(&self, hasher: &mut blake3::Hasher) {
        hasher.update(&self.wasm_page_count().to_le_bytes());
        match self {
            Self::SmallCowChunks { chunks, .. } => {
                for c in chunks.iter() {
                    match c {
                        Some(arc) => hasher.update(arc.data.as_slice()),
                        None => hasher.update(&ZERO_BYTES_4K),
                    };
                }
            }
            Self::LargeCowPages { pages, .. } => {
                for p in pages.iter() {
                    match p {
                        Some(arc) => hasher.update(arc.data.as_slice()),
                        None => hasher.update(&ZERO_BYTES_64K),
                    };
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
        h.update(&host_ctx.logical_clock_ms.to_le_bytes());
        h.update(&host_ctx.clock_step_delta_ms.to_le_bytes());
        h.update(&host_ctx.rng_seed.to_le_bytes());
        h.update(&host_ctx.rng.get_seed());
        h.update(&host_ctx.rng.get_stream().to_le_bytes());
        h.update(&host_ctx.rng.get_word_pos().to_le_bytes());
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

    /// Exports this `TripletSnapshot` as a sparse zero-suppressed binary blob (`SBSN` v1)
    /// protected by a trailing 32-byte BLAKE3 integrity checksum.
    pub fn to_sparse_bytes(&self) -> Vec<u8> {
        let mut non_zero_4k: Vec<(u32, &[u8])> = Vec::new();
        match &self.memory {
            MemorySnapshot::SmallCowChunks { chunks, .. } => {
                for (i, c) in chunks.iter().enumerate() {
                    if let Some(arc) = c {
                        if !is_all_zero(arc.data.as_slice()) {
                            non_zero_4k.push((i as u32, arc.data.as_slice()));
                        }
                    }
                }
            }
            MemorySnapshot::LargeCowPages { pages, .. } => {
                let subs_per_page = WASM_PAGE_SIZE / SMALL_CHUNK_SIZE;
                for (p_idx, p) in pages.iter().enumerate() {
                    if let Some(arc) = p {
                        let base = p_idx * subs_per_page;
                        for s_idx in 0..subs_per_page {
                            let start = s_idx * SMALL_CHUNK_SIZE;
                            let sub = &arc.data.as_slice()[start..start + SMALL_CHUNK_SIZE];
                            if !is_all_zero(sub) {
                                non_zero_4k.push(((base + s_idx) as u32, sub));
                            }
                        }
                    }
                }
            }
        }

        let est_cap = 64 + non_zero_4k.len() * (4 + SMALL_CHUNK_SIZE) + 256;
        let mut buf = Vec::with_capacity(est_cap);
        buf.extend_from_slice(SNAPSHOT_WIRE_MAGIC);
        buf.push(SNAPSHOT_WIRE_VERSION);
        buf.extend_from_slice(&self.memory.wasm_page_count().to_le_bytes());
        buf.extend_from_slice(&(non_zero_4k.len() as u32).to_le_bytes());
        for (idx, slice) in non_zero_4k {
            buf.extend_from_slice(&idx.to_le_bytes());
            buf.extend_from_slice(slice);
        }

        buf.extend_from_slice(&(self.globals.len() as u16).to_le_bytes());
        for g in &self.globals {
            match g {
                GlobalValue::I32(x) => {
                    buf.push(1);
                    buf.extend_from_slice(&x.to_le_bytes());
                }
                GlobalValue::I64(x) => {
                    buf.push(2);
                    buf.extend_from_slice(&x.to_le_bytes());
                }
                GlobalValue::F32(x) => {
                    buf.push(3);
                    buf.extend_from_slice(&x.to_le_bytes());
                }
                GlobalValue::F64(x) => {
                    buf.push(4);
                    buf.extend_from_slice(&x.to_le_bytes());
                }
                GlobalValue::V128(x) => {
                    buf.push(5);
                    buf.extend_from_slice(&x.to_le_bytes());
                }
            }
        }

        let hc = &self.host_ctx;
        buf.extend_from_slice(&hc.logical_clock_ms.to_le_bytes());
        buf.extend_from_slice(&hc.clock_step_delta_ms.to_le_bytes());
        buf.extend_from_slice(&hc.rng_seed.to_le_bytes());
        buf.extend_from_slice(&hc.rng.get_seed());
        buf.extend_from_slice(&hc.rng.get_stream().to_le_bytes());
        buf.extend_from_slice(&hc.rng.get_word_pos().to_le_bytes());

        buf.extend_from_slice(&(hc.memfs.len() as u32).to_le_bytes());
        for (k, v) in hc.memfs.iter() {
            buf.extend_from_slice(&(k.len() as u32).to_le_bytes());
            buf.extend_from_slice(k.as_bytes());
            buf.extend_from_slice(&(v.len() as u32).to_le_bytes());
            buf.extend_from_slice(v.as_ref());
        }

        let committed_len = hc.committed_outbox_cursor.min(hc.outbox.len());
        buf.extend_from_slice(&(committed_len as u32).to_le_bytes());
        for ev in &hc.outbox[..committed_len] {
            buf.extend_from_slice(&(ev.topic.len() as u32).to_le_bytes());
            buf.extend_from_slice(ev.topic.as_bytes());
            buf.extend_from_slice(&(ev.payload_json.len() as u32).to_le_bytes());
            buf.extend_from_slice(ev.payload_json.as_bytes());
            buf.extend_from_slice(&ev.logical_ts_ms.to_le_bytes());
        }

        let digest = blake3::hash(&buf);
        buf.extend_from_slice(digest.as_bytes());
        buf
    }

    /// Parses and validates a sparse `SBSN` v1 binary snapshot blob produced by `to_sparse_bytes`.
    pub fn from_sparse_bytes(
        blob: &[u8],
        http_stubs: Arc<SemanticStubRegistry>,
        policy: Arc<CapabilityPolicy>,
    ) -> Result<Self> {
        if blob.len() < 5 + 32 {
            return Err(SongBoxError::ProtocolError(
                "snapshot blob too short".into(),
            ));
        }
        let (payload, checksum) = blob.split_at(blob.len() - 32);
        if &payload[..4] != SNAPSHOT_WIRE_MAGIC {
            return Err(SongBoxError::ProtocolError(
                "invalid snapshot magic".into(),
            ));
        }
        if payload[4] != SNAPSHOT_WIRE_VERSION {
            return Err(SongBoxError::ProtocolError(format!(
                "unsupported snapshot version: {}",
                payload[4]
            )));
        }
        let expected = blake3::hash(payload);
        if expected.as_bytes() != checksum {
            return Err(SongBoxError::ProtocolError(
                "snapshot checksum mismatch or corrupted blob".into(),
            ));
        }

        let mut cur = ByteCursor::new(&payload[5..]);
        let wasm_page_count = cur.read_u32()?;
        if wasm_page_count == 0 || wasm_page_count > MAX_SNAPSHOT_PAGES {
            return Err(SongBoxError::ProtocolError(format!(
                "invalid wasm_page_count in snapshot: {wasm_page_count}"
            )));
        }
        let total_bytes = wasm_page_count as usize * WASM_PAGE_SIZE;
        let total_4k_chunks = total_bytes / SMALL_CHUNK_SIZE;
        let non_zero_count = cur.read_u32()? as usize;
        if non_zero_count > total_4k_chunks {
            return Err(SongBoxError::ProtocolError(
                "non_zero_count exceeds logical snapshot size".into(),
            ));
        }

        let memory = if total_bytes <= SMALL_SNAPSHOT_THRESHOLD_BYTES {
            let mut chunks: Vec<Option<Arc<CowChunk<SMALL_CHUNK_SIZE>>>> =
                vec![None; total_4k_chunks];
            let mut prev_idx: Option<usize> = None;
            for _ in 0..non_zero_count {
                let idx = cur.read_u32()? as usize;
                if idx >= total_4k_chunks {
                    return Err(SongBoxError::ProtocolError(
                        "snapshot 4k chunk index out of range".into(),
                    ));
                }
                if prev_idx.is_some_and(|p| idx <= p) {
                    return Err(SongBoxError::ProtocolError(
                        "snapshot 4k chunk indices must be strictly ascending".into(),
                    ));
                }
                prev_idx = Some(idx);
                let data = cur.read_bytes(SMALL_CHUNK_SIZE)?;
                if !is_all_zero(data) {
                    chunks[idx] = Some(new_cow_chunk::<SMALL_CHUNK_SIZE>(data));
                }
            }
            let zero_count = chunks.iter().filter(|c| c.is_none()).count();
            MemorySnapshot::SmallCowChunks {
                wasm_page_count,
                chunks: Arc::from(chunks),
                reused_or_zero_chunks: zero_count,
            }
        } else {
            let subs_per_page = WASM_PAGE_SIZE / SMALL_CHUNK_SIZE;
            let mut pages_buf: Vec<Option<Box<CowChunk<WASM_PAGE_SIZE>>>> =
                (0..wasm_page_count as usize).map(|_| None).collect();
            let mut prev_idx: Option<usize> = None;
            for _ in 0..non_zero_count {
                let idx = cur.read_u32()? as usize;
                if idx >= total_4k_chunks {
                    return Err(SongBoxError::ProtocolError(
                        "snapshot 4k chunk index out of range".into(),
                    ));
                }
                if prev_idx.is_some_and(|p| idx <= p) {
                    return Err(SongBoxError::ProtocolError(
                        "snapshot 4k chunk indices must be strictly ascending".into(),
                    ));
                }
                prev_idx = Some(idx);
                let data = cur.read_bytes(SMALL_CHUNK_SIZE)?;
                if !is_all_zero(data) {
                    let p_idx = idx / subs_per_page;
                    let s_off = (idx % subs_per_page) * SMALL_CHUNK_SIZE;
                    let page = pages_buf[p_idx].get_or_insert_with(|| {
                        Box::new(CowChunk {
                            stamp: next_chunk_stamp(),
                            data: [0u8; WASM_PAGE_SIZE],
                        })
                    });
                    page.data[s_off..s_off + SMALL_CHUNK_SIZE].copy_from_slice(data);
                }
            }
            let pages: Vec<Option<Arc<CowChunk<WASM_PAGE_SIZE>>>> = pages_buf
                .into_iter()
                .map(|opt| opt.map(Arc::from))
                .collect();
            MemorySnapshot::LargeCowPages {
                wasm_page_count,
                pages: Arc::from(pages),
                reused_pages_from_parent: 0,
            }
        };

        let global_count = cur.read_u16()? as usize;
        if global_count.saturating_mul(5) > cur.remaining() {
            return Err(SongBoxError::ProtocolError(
                "snapshot globals truncated".into(),
            ));
        }
        let mut globals: SmallVec<[GlobalValue; 8]> = SmallVec::with_capacity(global_count);
        for _ in 0..global_count {
            let tag = cur.read_u8()?;
            let gv = match tag {
                1 => GlobalValue::I32(cur.read_u32()? as i32),
                2 => GlobalValue::I64(cur.read_u64()? as i64),
                3 => GlobalValue::F32(cur.read_u32()?),
                4 => GlobalValue::F64(cur.read_u64()?),
                5 => GlobalValue::V128(cur.read_u128()?),
                _ => {
                    return Err(SongBoxError::ProtocolError(format!(
                        "invalid global tag in snapshot: {tag}"
                    )));
                }
            };
            globals.push(gv);
        }

        let logical_clock_ms = cur.read_u64()?;
        let clock_step_delta_ms = cur.read_u64()?;
        let rng_seed = cur.read_u64()?;
        let seed_slice = cur.read_bytes(32)?;
        let seed32: [u8; 32] = seed_slice.try_into().unwrap();
        let stream = cur.read_u64()?;
        let word_pos = cur.read_u128()?;
        let mut rng = ChaCha8Rng::from_seed(seed32);
        rng.set_stream(stream);
        rng.set_word_pos(word_pos);

        let memfs_count = cur.read_u32()? as usize;
        if memfs_count > 0 && !policy.allow_memfs {
            return Err(SongBoxError::ProtocolError(
                "snapshot contains memfs entries disallowed by policy".into(),
            ));
        }
        if memfs_count.saturating_mul(8) > cur.remaining() {
            return Err(SongBoxError::ProtocolError(
                "snapshot memfs truncated".into(),
            ));
        }
        let mut memfs_map: BTreeMap<String, Arc<[u8]>> = BTreeMap::new();
        let mut memfs_bytes = 0usize;
        let mut prev_key: Option<String> = None;
        for _ in 0..memfs_count {
            let k_len = cur.read_u32()? as usize;
            let k_bytes = cur.read_bytes(k_len)?;
            let key = std::str::from_utf8(k_bytes)
                .map_err(|e| SongBoxError::ProtocolError(format!("invalid memfs key utf8: {e}")))?
                .to_string();
            if prev_key.as_deref().is_some_and(|p| key.as_str() <= p) {
                return Err(SongBoxError::ProtocolError(
                    "snapshot memfs keys must be strictly ascending".into(),
                ));
            }
            prev_key = Some(key.clone());
            let v_len = cur.read_u32()? as usize;
            let v_bytes = cur.read_bytes(v_len)?;
            memfs_bytes = memfs_bytes.saturating_add(v_len);
            if memfs_bytes > policy.max_memfs_bytes {
                return Err(SongBoxError::ProtocolError(
                    "snapshot memfs exceeds policy max_memfs_bytes".into(),
                ));
            }
            memfs_map.insert(key, Arc::from(v_bytes.to_vec()));
        }

        let outbox_count = cur.read_u32()? as usize;
        if outbox_count > 0 && !policy.allow_outbox {
            return Err(SongBoxError::ProtocolError(
                "snapshot contains outbox entries disallowed by policy".into(),
            ));
        }
        if outbox_count > policy.max_outbox_entries {
            return Err(SongBoxError::ProtocolError(
                "snapshot outbox exceeds policy max_outbox_entries".into(),
            ));
        }
        if outbox_count.saturating_mul(16) > cur.remaining() {
            return Err(SongBoxError::ProtocolError(
                "snapshot outbox truncated".into(),
            ));
        }
        let mut outbox = Vec::with_capacity(outbox_count);
        for _ in 0..outbox_count {
            let t_len = cur.read_u32()? as usize;
            let t_bytes = cur.read_bytes(t_len)?;
            let topic = std::str::from_utf8(t_bytes)
                .map_err(|e| SongBoxError::ProtocolError(format!("invalid outbox topic utf8: {e}")))?
                .to_string();
            let p_len = cur.read_u32()? as usize;
            let p_bytes = cur.read_bytes(p_len)?;
            let payload_json = std::str::from_utf8(p_bytes)
                .map_err(|e| {
                    SongBoxError::ProtocolError(format!("invalid outbox payload utf8: {e}"))
                })?
                .to_string();
            let logical_ts_ms = cur.read_u64()?;
            outbox.push(OutboxEvent {
                topic,
                payload_json,
                logical_ts_ms,
            });
        }
        if cur.remaining() != 0 {
            return Err(SongBoxError::ProtocolError(
                "unexpected trailing bytes in snapshot payload".into(),
            ));
        }

        let host_ctx = HostCtx {
            logical_clock_ms,
            clock_step_delta_ms,
            rng_seed,
            rng,
            memfs: Arc::new(memfs_map),
            memfs_bytes,
            http_stubs,
            http_stubs_version: 0,
            committed_outbox_cursor: outbox.len(),
            outbox,
            policy,
        };

        Ok(Self {
            memory,
            globals,
            host_ctx,
            canonical_state_hash: OnceLock::new(),
            raw_memory_hash: OnceLock::new(),
        })
    }
}

struct ByteCursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> ByteCursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| SongBoxError::ProtocolError("snapshot length overflow".into()))?;
        if end > self.data.len() {
            return Err(SongBoxError::ProtocolError(
                "snapshot blob truncated".into(),
            ));
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8> {
        Ok(self.read_bytes(1)?[0])
    }

    fn read_u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.read_bytes(2)?.try_into().unwrap()))
    }

    fn read_u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.read_bytes(4)?.try_into().unwrap()))
    }

    fn read_u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.read_bytes(8)?.try_into().unwrap()))
    }

    fn read_u128(&mut self) -> Result<u128> {
        Ok(u128::from_le_bytes(
            self.read_bytes(16)?.try_into().unwrap(),
        ))
    }
}
