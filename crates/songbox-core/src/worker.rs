use crate::abi::{
    AbiCodec, HDR_LAST_STATUS, HDR_MAGIC, HDR_OUT_LEN, HDR_OUT_PTR, HDR_PRUNE_FLAG, HDR_VERSION,
    IN_BUF_BASE, IN_BUF_CAP, MMIO_MAGIC, MMIO_SCRATCH_END, MMIO_VERSION,
};
use crate::error::{Result, SongBoxError};
use crate::host_bus::HostCtx;
use crate::snapshot::{GlobalValue, MemorySnapshot, TripletSnapshot};
use smallvec::SmallVec;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use wasmtime::{
    Caller, Config, Engine, Global, Instance, InstanceAllocationStrategy, Linker, Memory, Module,
    PoolingAllocationConfig, Store, StoreLimits, StoreLimitsBuilder, Trap, TypedFunc,
};

const HDR_END: usize = 0x0040;
const BUS_SCRATCH_START: usize = 0x4000;
const BUS_SCRATCH_END: usize = 0x8000;

pub struct StoreData {
    pub host_ctx: HostCtx,
    pub limits: StoreLimits,
    pub bus_touched: bool,
}

#[derive(Debug, Clone)]
pub struct WorkerExecResult {
    pub status: i32,
    pub response_json: String,
    pub prune_branch: bool,
    pub fuel_consumed: u64,
    pub memory_bytes: usize,
    pub trap_kind: Option<String>,
    pub canonical_guest_json: Option<Vec<u8>>,
    pub canonical_state_hash: Option<[u8; 32]>,
}

pub struct EpochTicker {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl EpochTicker {
    pub fn start(engine: Engine, tick_ms: u64) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let handle = thread::Builder::new()
            .name("songbox-epoch-ticker".to_string())
            .spawn(move || {
                let interval = Duration::from_millis(tick_ms.max(1));
                while !stop_flag.load(Ordering::Relaxed) {
                    thread::sleep(interval);
                    engine.increment_epoch();
                }
            })
            .ok();
        Self { stop, handle }
    }
}

impl Drop for EpochTicker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

pub fn build_engine(
    worker_slots: u32,
    max_memory_bytes: usize,
    keep_resident_bytes: usize,
) -> Result<(Engine, String)> {
    let mut cfg = Config::new();
    cfg.consume_fuel(true);
    cfg.epoch_interruption(true);
    cfg.memory_init_cow(true);
    // Converge default 4 GiB 64-bit virtual address reservation so high-density pooling
    // runs cleanly under strict `vm.overcommit_memory = 0` limits.
    cfg.memory_reservation(max_memory_bytes as u64);
    cfg.memory_guard_size(64 * 1024);
    cfg.memory_reservation_for_growth(0);

    let mut pooling = PoolingAllocationConfig::default();
    let slots = worker_slots.max(1);
    pooling
        .total_core_instances(slots)
        .total_memories(slots)
        .total_tables(slots)
        .max_memory_size(max_memory_bytes)
        .linear_memory_keep_resident(keep_resident_bytes.min(max_memory_bytes))
        .table_keep_resident(16 * 1024);
    cfg.allocation_strategy(InstanceAllocationStrategy::Pooling(pooling));

    let tag = format!(
        "wasmtime29:fuel=1:epoch=1:res={max_memory_bytes}:guard=65536:slots={slots}"
    );
    let engine = Engine::new(&cfg)?;
    Ok((engine, tag))
}

pub fn build_songbox_linker(engine: &Engine) -> Result<Linker<StoreData>> {
    let mut linker: Linker<StoreData> = Linker::new(engine);

    linker.func_wrap(
        "songbox",
        "host_clock_now_ms",
        |caller: Caller<'_, StoreData>| -> i64 {
            let ctx = &caller.data().host_ctx;
            if !ctx.policy.allow_clock {
                return -1;
            }
            ctx.logical_clock_ms as i64
        },
    )?;

    linker.func_wrap(
        "songbox",
        "host_random_u64",
        |mut caller: Caller<'_, StoreData>| -> i64 {
            let ctx = &mut caller.data_mut().host_ctx;
            if !ctx.policy.allow_rng {
                return 0;
            }
            ctx.next_random_u64() as i64
        },
    )?;

    linker.func_wrap(
        "songbox",
        "host_fs_read",
        |mut caller: Caller<'_, StoreData>,
         path_ptr: i32,
         path_len: i32,
         out_ptr: i32,
         out_cap: i32|
         -> i32 {
            caller.data_mut().bus_touched = true;
            let Some(memory) = caller.get_export("memory").and_then(|e| e.into_memory()) else {
                return -1;
            };
            if path_ptr < 0 || path_len < 0 || out_ptr < 0 || out_cap < 0 {
                return -1;
            }
            let bytes = {
                let data = memory.data(&caller);
                let pstart = path_ptr as usize;
                let pend = match pstart.checked_add(path_len as usize) {
                    Some(e) if e <= data.len() => e,
                    _ => return -1,
                };
                let Ok(path) = std::str::from_utf8(&data[pstart..pend]) else {
                    return -1;
                };
                match caller.data().host_ctx.fs_read_arc(path) {
                    Some(b) => b,
                    None => return -1,
                }
            };
            if bytes.len() > out_cap as usize {
                return -2;
            }
            let ostart = out_ptr as usize;
            let oend = match ostart.checked_add(bytes.len()) {
                Some(e) if e <= memory.data_size(&caller) => e,
                _ => return -1,
            };
            memory.data_mut(&mut caller)[ostart..oend].copy_from_slice(&bytes);
            bytes.len() as i32
        },
    )?;

    linker.func_wrap(
        "songbox",
        "host_fs_write",
        |mut caller: Caller<'_, StoreData>,
         path_ptr: i32,
         path_len: i32,
         data_ptr: i32,
         data_len: i32|
         -> i32 {
            caller.data_mut().bus_touched = true;
            let Some(memory) = caller.get_export("memory").and_then(|e| e.into_memory()) else {
                return -1;
            };
            if path_ptr < 0 || path_len < 0 || data_ptr < 0 || data_len < 0 {
                return -1;
            }
            let (path, payload) = {
                let data = memory.data(&caller);
                let pstart = path_ptr as usize;
                let pend = match pstart.checked_add(path_len as usize) {
                    Some(e) if e <= data.len() => e,
                    _ => return -1,
                };
                let dstart = data_ptr as usize;
                let dend = match dstart.checked_add(data_len as usize) {
                    Some(e) if e <= data.len() => e,
                    _ => return -1,
                };
                let p = match std::str::from_utf8(&data[pstart..pend]) {
                    Ok(s) => s.to_owned(),
                    Err(_) => return -1,
                };
                (p, data[dstart..dend].to_vec())
            };
            if caller.data_mut().host_ctx.fs_write(path, payload) {
                0
            } else {
                -1
            }
        },
    )?;

    linker.func_wrap(
        "songbox",
        "host_http_call",
        |mut caller: Caller<'_, StoreData>,
         req_ptr: i32,
         req_len: i32,
         out_ptr: i32,
         out_cap: i32|
         -> i32 {
            caller.data_mut().bus_touched = true;
            let Some(memory) = caller.get_export("memory").and_then(|e| e.into_memory()) else {
                return -1;
            };
            if req_ptr < 0 || req_len < 0 || out_ptr < 0 || out_cap < 0 {
                return -1;
            }
            let Some(resp) = ({
                let data = memory.data(&caller);
                let start = req_ptr as usize;
                let end = match start.checked_add(req_len as usize) {
                    Some(e) if e <= data.len() => e,
                    _ => return -1,
                };
                let Ok(req_json) = std::str::from_utf8(&data[start..end]) else {
                    return -1;
                };
                caller.data().host_ctx.http_call_arc(req_json)
            }) else {
                return -1;
            };
            let bytes = resp.as_bytes();
            if bytes.len() > out_cap as usize {
                return -2;
            }
            let ostart = out_ptr as usize;
            let oend = match ostart.checked_add(bytes.len()) {
                Some(e) if e <= memory.data_size(&caller) => e,
                _ => return -1,
            };
            memory.data_mut(&mut caller)[ostart..oend].copy_from_slice(bytes);
            bytes.len() as i32
        },
    )?;

    linker.func_wrap(
        "songbox",
        "host_emit_effect",
        |mut caller: Caller<'_, StoreData>,
         topic_ptr: i32,
         topic_len: i32,
         data_ptr: i32,
         data_len: i32|
         -> i32 {
            caller.data_mut().bus_touched = true;
            let Some(memory) = caller.get_export("memory").and_then(|e| e.into_memory()) else {
                return -1;
            };
            if topic_ptr < 0 || topic_len < 0 || data_ptr < 0 || data_len < 0 {
                return -1;
            }
            let (topic, payload) = {
                let data = memory.data(&caller);
                let tstart = topic_ptr as usize;
                let tend = match tstart.checked_add(topic_len as usize) {
                    Some(e) if e <= data.len() => e,
                    _ => return -1,
                };
                let dstart = data_ptr as usize;
                let dend = match dstart.checked_add(data_len as usize) {
                    Some(e) if e <= data.len() => e,
                    _ => return -1,
                };
                let t = match std::str::from_utf8(&data[tstart..tend]) {
                    Ok(s) => s.to_owned(),
                    Err(_) => return -1,
                };
                let p = match std::str::from_utf8(&data[dstart..dend]) {
                    Ok(s) => s.to_owned(),
                    Err(_) => return -1,
                };
                (t, p)
            };
            if caller.data_mut().host_ctx.emit_effect(topic, payload) {
                0
            } else {
                -1
            }
        },
    )?;

    Ok(linker)
}

/// Pre-warmed resident Wasm execution slot multiplexed across thousands of logical envs.
/// Uses userspace dirty-watermark zeroing + 4 KiB/64 KiB pointer-skipping restore instead
/// of per-reset `madvise(MADV_DONTNEED)`.
pub struct HotWorker {
    engine: Engine,
    module: Module,
    linker: Arc<Linker<StoreData>>,
    mut_global_names: Arc<Vec<String>>,
    max_memory_bytes: usize,
    default_fuel_budget: u64,
    default_epoch_deadline_ms: u64,
    codec: AbiCodec,
    store: Store<StoreData>,
    _instance: Instance,
    memory: Memory,
    mut_globals: SmallVec<[Global; 8]>,
    fn_alloc: TypedFunc<i32, i32>,
    fn_free: TypedFunc<(i32, i32), ()>,
    fn_init: TypedFunc<(i32, i32), i32>,
    fn_step: TypedFunc<(i32, i32), i32>,
    fn_verify: TypedFunc<(i32, i32), i32>,
    fn_canonical: Option<TypedFunc<(), i32>>,
    uses_static_mmio_in_buf: bool,
    pub pinned_env_id: Option<u64>,
    pub pinned_generation: u64,
    dirty_high_water: usize,
    loaded_small_stamps: Vec<u64>,
    loaded_page_stamps: Vec<u64>,
    pristine_triplet: Option<Arc<TripletSnapshot>>,
    initial_pristine: Option<TripletSnapshot>,
}

impl HotWorker {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        engine: Engine,
        module: Module,
        linker: Arc<Linker<StoreData>>,
        mut_global_names: Arc<Vec<String>>,
        max_memory_bytes: usize,
        default_fuel_budget: u64,
        default_epoch_deadline_ms: u64,
        codec: AbiCodec,
        default_host_ctx: HostCtx,
        capture_pristine: bool,
    ) -> Result<Self> {
        let (
            store,
            instance,
            memory,
            mut_globals,
            fn_alloc,
            fn_free,
            fn_init,
            fn_step,
            fn_verify,
            fn_canonical,
            uses_static_mmio_in_buf,
            initial_pristine,
        ) = instantiate_slot(
            &engine,
            &module,
            &linker,
            &mut_global_names,
            max_memory_bytes,
            default_host_ctx,
            capture_pristine,
        )?;
        let initial_len = memory.data_size(&store);
        Ok(Self {
            engine,
            module,
            linker,
            mut_global_names,
            max_memory_bytes,
            default_fuel_budget: default_fuel_budget.max(1),
            default_epoch_deadline_ms: default_epoch_deadline_ms.max(1),
            codec,
            store,
            _instance: instance,
            memory,
            mut_globals,
            fn_alloc,
            fn_free,
            fn_init,
            fn_step,
            fn_verify,
            fn_canonical,
            uses_static_mmio_in_buf,
            pinned_env_id: None,
            pinned_generation: 0,
            dirty_high_water: initial_len,
            loaded_small_stamps: Vec::new(),
            loaded_page_stamps: Vec::new(),
            pristine_triplet: None,
            initial_pristine,
        })
    }

    pub fn take_initial_pristine(&mut self) -> Option<TripletSnapshot> {
        self.initial_pristine.take()
    }

    pub fn set_pristine_triplet(&mut self, pristine: Option<Arc<TripletSnapshot>>) {
        self.pristine_triplet = pristine;
    }

    #[inline]
    pub fn host_ctx_stubs_version(&self) -> u64 {
        self.store.data().host_ctx.http_stubs_version
    }

    #[inline]
    pub fn set_http_stubs(
        &mut self,
        stubs: Arc<crate::host_bus::SemanticStubRegistry>,
        version: u64,
    ) {
        let ctx = &mut self.store.data_mut().host_ctx;
        if !Arc::ptr_eq(&ctx.http_stubs, &stubs) {
            ctx.http_stubs = stubs;
        }
        ctx.http_stubs_version = version;
    }

    #[inline]
    fn clear_loaded_stamps(&mut self) {
        self.loaded_small_stamps.clear();
        self.loaded_page_stamps.clear();
    }

    fn reinstantiate(&mut self, host_ctx: HostCtx) -> Result<()> {
        self.pinned_env_id = None;
        self.pinned_generation = 0;
        let (
            store,
            instance,
            memory,
            mut_globals,
            fn_alloc,
            fn_free,
            fn_init,
            fn_step,
            fn_verify,
            fn_canonical,
            uses_static_mmio_in_buf,
            _,
        ) = instantiate_slot(
            &self.engine,
            &self.module,
            &self.linker,
            &self.mut_global_names,
            self.max_memory_bytes,
            host_ctx,
            false,
        )?;
        self.store = store;
        self._instance = instance;
        self.memory = memory;
        self.mut_globals = mut_globals;
        self.fn_alloc = fn_alloc;
        self.fn_free = fn_free;
        self.fn_init = fn_init;
        self.fn_step = fn_step;
        self.fn_verify = fn_verify;
        self.fn_canonical = fn_canonical;
        self.uses_static_mmio_in_buf = uses_static_mmio_in_buf;
        self.dirty_high_water = self.memory.data_size(&self.store);
        self.clear_loaded_stamps();
        self.pinned_env_id = None;
        self.pinned_generation = 0;
        Ok(())
    }

    pub fn restore_triplet(
        &mut self,
        env_id: u64,
        generation: u64,
        snap: &TripletSnapshot,
    ) -> Result<()> {
        self.pinned_env_id = None;
        self.pinned_generation = 0;
        let target_bytes = snap.memory.total_logical_bytes();
        let cur_bytes = self.memory.data_size(&self.store);
        if cur_bytes > target_bytes {
            // Only triggered if a previous tenant grew memory pages above this snapshot's page count.
            if let Err(e) = self.reinstantiate(snap.host_ctx.clone()) {
                self.invalidate_pin();
                return Err(e);
            }
        }
        let cur_bytes_after = self.memory.data_size(&self.store);
        if cur_bytes_after < target_bytes {
            let delta_pages = ((target_bytes - cur_bytes_after) / 65_536) as u64;
            if let Err(e) = self.memory.grow(&mut self.store, delta_pages) {
                self.invalidate_pin();
                return Err(e.into());
            }
        }

        let dst = self.memory.data_mut(&mut self.store);
        let written_high = snap.memory.restore_into(
            dst,
            self.dirty_high_water,
            &mut self.loaded_small_stamps,
            &mut self.loaded_page_stamps,
        );
        self.dirty_high_water = written_high;

        if self.mut_globals.len() != snap.globals.len() {
            self.invalidate_pin();
            return Err(SongBoxError::ProtocolError(format!(
                "snapshot global count {} does not match worker global count {}",
                snap.globals.len(),
                self.mut_globals.len()
            )));
        }
        for (g_handle, g_val) in self.mut_globals.iter().zip(snap.globals.iter()) {
            if let Err(e) = g_handle.set(&mut self.store, g_val.to_val()) {
                self.invalidate_pin();
                return Err(SongBoxError::ProtocolError(format!(
                    "failed to restore global: {e}"
                )));
            }
        }
        let data = self.store.data_mut();
        data.host_ctx.sync_from(&snap.host_ctx);
        data.bus_touched = false;
        self.pinned_env_id = Some(env_id);
        self.pinned_generation = generation;
        Ok(())
    }

    pub fn capture_clean_triplet_from_last(
        &mut self,
        parent: Option<&TripletSnapshot>,
        canonical_guest_json: Option<&[u8]>,
        compute_raw_hash: bool,
    ) -> TripletSnapshot {
        let parent_mem = parent.map(|p| &p.memory);
        let mem_bytes = self.memory.data(&self.store);
        let known_zero_prefix = if self.uses_static_mmio_in_buf {
            MMIO_SCRATCH_END
        } else {
            0
        };
        let memory = MemorySnapshot::capture_with_zero_prefix(
            mem_bytes,
            parent_mem,
            known_zero_prefix,
        );
        // Linear memory now matches `memory` bit-for-bit; record monotonic stamps so the next
        // swap onto this worker skips identical zero/static/unchanged chunks!
        memory.populate_loaded_stamps(&mut self.loaded_small_stamps, &mut self.loaded_page_stamps);

        let mut globals: SmallVec<[GlobalValue; 8]> = SmallVec::new();
        for g in &self.mut_globals {
            let val = g.get(&mut self.store);
            if let Some(gv) = GlobalValue::from_val(&val) {
                globals.push(gv);
            }
        }
        let host_ctx = self.store.data().host_ctx.clone();
        let canonical_state_hash = OnceLock::new();
        if let Some(bytes) = canonical_guest_json {
            let _ = canonical_state_hash.set(TripletSnapshot::compute_canonical_state_hash(
                bytes, &host_ctx,
            ));
        }
        let raw_memory_hash = OnceLock::new();
        if compute_raw_hash {
            let _ = raw_memory_hash.set(TripletSnapshot::compute_raw_memory_hash(
                &memory, &globals, &host_ctx,
            ));
        }
        TripletSnapshot {
            memory,
            globals,
            host_ctx,
            canonical_state_hash,
            raw_memory_hash,
        }
    }

    /// Updates `state_arc` in place via `Arc::get_mut` when uniquely owned (`strong_count == 1`),
    /// avoiding `TripletSnapshot`, `Vec`, `Arc<[...]>` and 4 KiB `Box` allocations on unshared steps.
    pub fn update_or_capture_clean_triplet(
        &mut self,
        state_arc: &mut Arc<TripletSnapshot>,
        canonical_guest_json: Option<&[u8]>,
        compute_raw_hash: bool,
    ) {
        if let Some(triplet_mut) = Arc::get_mut(state_arc) {
            let mem_bytes = self.memory.data(&self.store);
            let known_zero_prefix = if self.uses_static_mmio_in_buf {
                MMIO_SCRATCH_END
            } else {
                0
            };
            triplet_mut
                .memory
                .update_in_place_with_zero_prefix(mem_bytes, known_zero_prefix);
            triplet_mut
                .memory
                .populate_loaded_stamps(&mut self.loaded_small_stamps, &mut self.loaded_page_stamps);

            triplet_mut.globals.clear();
            for g in &self.mut_globals {
                let val = g.get(&mut self.store);
                if let Some(gv) = GlobalValue::from_val(&val) {
                    triplet_mut.globals.push(gv);
                }
            }
            triplet_mut
                .host_ctx
                .sync_from(&self.store.data().host_ctx);
            if let Some(bytes) = canonical_guest_json {
                let h = TripletSnapshot::compute_canonical_state_hash(bytes, &triplet_mut.host_ctx);
                triplet_mut.canonical_state_hash = OnceLock::from(h);
            } else {
                let _ = triplet_mut.canonical_state_hash.take();
            }
            if compute_raw_hash {
                let h = TripletSnapshot::compute_raw_memory_hash(
                    &triplet_mut.memory,
                    &triplet_mut.globals,
                    &triplet_mut.host_ctx,
                );
                triplet_mut.raw_memory_hash = OnceLock::from(h);
            } else {
                let _ = triplet_mut.raw_memory_hash.take();
            }
            return;
        }
        let next = self.capture_clean_triplet_from_last(
            Some(state_arc),
            canonical_guest_json,
            compute_raw_hash,
        );
        *state_arc = Arc::new(next);
    }

    /// Surgically zeroes only the MMIO bytes touched during the call (header + input + output
    /// + bus scratch only if a host bus callback fired). Clamps scratch zeroing strictly below
    /// `MMIO_SCRATCH_END` on static-MMIO modules (and `HDR_END` on dynamic-alloc modules) so
    /// heap allocations returned by `guest_free` are never overwritten.
    fn zero_dirty_mmio(&mut self, in_ptr: i32, in_len: usize, out_ptr: usize, out_len: usize) {
        let bus_touched = self.store.data().bus_touched;
        let data = self.memory.data_mut(&mut self.store);
        let mem_len = data.len();

        let hdr_end = HDR_END.min(mem_len);
        data[..hdr_end].fill(0);

        let scratch_cap = if self.uses_static_mmio_in_buf {
            MMIO_SCRATCH_END.min(mem_len)
        } else {
            hdr_end
        };

        if in_len > 0 && in_ptr >= 0 {
            let start = (in_ptr as usize).min(scratch_cap);
            let end = start.saturating_add(in_len).min(scratch_cap);
            if end > start {
                data[start..end].fill(0);
            }
        }

        if out_len > 0 {
            let start = out_ptr.min(scratch_cap);
            let end = start.saturating_add(out_len).min(scratch_cap);
            if end > start {
                data[start..end].fill(0);
            }
        }

        if bus_touched && self.uses_static_mmio_in_buf {
            let bstart = BUS_SCRATCH_START.min(scratch_cap);
            let bend = BUS_SCRATCH_END.min(scratch_cap);
            if bend > bstart {
                data[bstart..bend].fill(0);
            }
        }
        if bus_touched {
            self.store.data_mut().bus_touched = false;
        }
    }

    pub fn invalidate_pin(&mut self) {
        self.pinned_env_id = None;
        self.pinned_generation = 0;
        self.store.data_mut().bus_touched = false;
        self.clear_loaded_stamps();
        self.dirty_high_water = self.memory.data_size(&self.store);
    }

    pub fn sync_pinned_host_ctx(&mut self, next_generation: u64, host_ctx: &HostCtx) {
        let data = self.store.data_mut();
        data.host_ctx.sync_from(host_ctx);
        data.bus_touched = false;
        self.pinned_generation = next_generation;
    }

    /// Invalidates heap pinning after a non-trapping read-only scratch call (`guest_verify` /
    /// `guest_canonical_state`) while preserving the known-zero `0x0000..0x10000` MMIO prefix
    /// sentinel (`ZERO_STAMP_SENTINEL`) so the next restore skips copying the zero MMIO page.
    fn ensure_zero_prefix(&mut self, prefix_bytes: usize) {
        let data = self.memory.data_mut(&mut self.store);
        let end = prefix_bytes.min(data.len());
        for chunk in data[..end].chunks_mut(crate::snapshot::SMALL_CHUNK_SIZE) {
            if !crate::snapshot::is_all_zero(chunk) {
                chunk.fill(0);
            }
        }
    }

    pub fn invalidate_heap_pin(&mut self) {
        self.pinned_env_id = None;
        self.pinned_generation = 0;
        self.store.data_mut().bus_touched = false;
        let mem_len = self.memory.data_size(&self.store);
        if self.uses_static_mmio_in_buf && mem_len >= MMIO_SCRATCH_END {
            self.ensure_zero_prefix(MMIO_SCRATCH_END);
            if mem_len <= crate::snapshot::SMALL_SNAPSHOT_THRESHOLD_BYTES {
                let total_chunks = mem_len / crate::snapshot::SMALL_CHUNK_SIZE;
                let zero_chunks =
                    (MMIO_SCRATCH_END / crate::snapshot::SMALL_CHUNK_SIZE).min(total_chunks);
                self.loaded_page_stamps.clear();
                self.loaded_small_stamps.clear();
                self.loaded_small_stamps.resize(total_chunks, 0);
                for slot in &mut self.loaded_small_stamps[..zero_chunks] {
                    *slot = crate::snapshot::ZERO_STAMP_SENTINEL;
                }
            } else {
                let total_pages = mem_len / crate::snapshot::WASM_PAGE_SIZE;
                let zero_pages =
                    (MMIO_SCRATCH_END / crate::snapshot::WASM_PAGE_SIZE).min(total_pages);
                self.loaded_small_stamps.clear();
                self.loaded_page_stamps.clear();
                self.loaded_page_stamps.resize(total_pages, 0);
                for slot in &mut self.loaded_page_stamps[..zero_pages] {
                    *slot = crate::snapshot::ZERO_STAMP_SENTINEL;
                }
            }
            self.dirty_high_water = mem_len;
        } else {
            self.invalidate_pin();
        }
    }

    /// Repairs only dirty heap chunks/pages after a non-trapping read-only scratch call and
    /// restores globals + minimal `HostCtx` fields so this worker stays pinned to `(env_id, generation)`.
    pub fn repin_after_readonly(&mut self, env_id: u64, generation: u64, snap: &TripletSnapshot) {
        let target_bytes = snap.memory.total_logical_bytes();
        if self.memory.data_size(&self.store) != target_bytes {
            self.invalidate_pin();
            return;
        }
        let clean_prefix = if self.uses_static_mmio_in_buf {
            MMIO_SCRATCH_END.min(target_bytes)
        } else {
            0
        };
        if clean_prefix > 0 {
            self.ensure_zero_prefix(clean_prefix);
        }
        snap.memory
            .repair_dirty_tail(self.memory.data_mut(&mut self.store), clean_prefix);
        if self.mut_globals.len() != snap.globals.len() {
            self.invalidate_pin();
            return;
        }
        for (g_handle, g_val) in self.mut_globals.iter().zip(snap.globals.iter()) {
            if g_handle.set(&mut self.store, g_val.to_val()).is_err() {
                self.invalidate_pin();
                return;
            }
        }
        let data = self.store.data_mut();
        if data.bus_touched {
            data.host_ctx.sync_from(&snap.host_ctx);
            data.bus_touched = false;
        } else {
            data.host_ctx.logical_clock_ms = snap.host_ctx.logical_clock_ms;
            data.host_ctx.rng = snap.host_ctx.rng.clone();
        }
        snap.memory
            .populate_loaded_stamps(&mut self.loaded_small_stamps, &mut self.loaded_page_stamps);
        self.dirty_high_water = target_bytes;
        self.pinned_env_id = Some(env_id);
        self.pinned_generation = generation;
    }

    fn read_mmio_output(&self) -> (i32, String, bool, usize, usize) {
        let data = self.memory.data(&self.store);
        if data.len() < HDR_END {
            return (
                3,
                r#"{"ok":false,"err":"MMIO_TRUNCATED"}"#.to_string(),
                false,
                0,
                0,
            );
        }
        let read_u32 = |off: usize| -> u32 {
            u32::from_le_bytes(data[off..off + 4].try_into().unwrap())
        };
        if read_u32(HDR_MAGIC) != MMIO_MAGIC || read_u32(HDR_VERSION) != MMIO_VERSION {
            return (
                3,
                r#"{"ok":false,"err":"MMIO_BAD_HEADER"}"#.to_string(),
                false,
                0,
                0,
            );
        }
        let out_ptr = read_u32(HDR_OUT_PTR) as usize;
        let out_len = read_u32(HDR_OUT_LEN) as usize;
        let last_status = read_u32(HDR_LAST_STATUS) as i32;
        let prune = read_u32(HDR_PRUNE_FLAG) != 0;
        if let Some(end) = out_ptr.checked_add(out_len) {
            if end <= data.len() {
                let s = self.codec.decode_to_json_str(&data[out_ptr..end]);
                return (last_status, s, prune, out_ptr, out_len);
            }
        }
        (
            3,
            r#"{"ok":false,"err":"MMIO_BOUNDS"}"#.to_string(),
            false,
            0,
            0,
        )
    }

    fn try_read_canonical_guest_state(
        &mut self,
    ) -> std::result::Result<Option<Vec<u8>>, anyhow::Error> {
        if self.fn_canonical.is_none() {
            return Ok(Some(Vec::new()));
        }
        self.clear_loaded_stamps();
        let _ = self
            .store
            .set_fuel(self.default_fuel_budget.max(1_000_000));
        self.store
            .set_epoch_deadline(self.default_epoch_deadline_ms.max(50));
        let Some(ref fn_canon) = self.fn_canonical else {
            return Ok(Some(Vec::new()));
        };
        fn_canon.call(&mut self.store, ())?;
        let extracted = {
            let data = self.memory.data(&self.store);
            if data.len() < HDR_END {
                None
            } else {
                let read_u32 = |off: usize| -> u32 {
                    u32::from_le_bytes(data[off..off + 4].try_into().unwrap())
                };
                if read_u32(HDR_MAGIC) != MMIO_MAGIC || read_u32(HDR_VERSION) != MMIO_VERSION {
                    None
                } else {
                    let out_ptr = read_u32(HDR_OUT_PTR) as usize;
                    let out_len = read_u32(HDR_OUT_LEN) as usize;
                    out_ptr
                        .checked_add(out_len)
                        .filter(|&end| end <= data.len())
                        .map(|end| (data[out_ptr..end].to_vec(), out_ptr, out_len))
                }
            }
        };
        match extracted {
            Some((bytes, out_ptr, out_len)) => {
                self.zero_dirty_mmio(0, 0, out_ptr, out_len);
                Ok(Some(bytes))
            }
            None => {
                self.zero_dirty_mmio(0, 0, 0, 0);
                Ok(None)
            }
        }
    }

    fn read_canonical_guest_state(&mut self) -> Option<Vec<u8>> {
        self.try_read_canonical_guest_state().ok().flatten()
    }

    /// Computes canonical guest state bytes on demand when `state_hash()` is called on an uncached snapshot.
    /// Preserves known-zero MMIO prefix pointers on success while invalidating heap pinning.
    pub fn compute_canonical_guest_state(&mut self) -> Vec<u8> {
        match self.read_canonical_guest_state() {
            Some(bytes) => {
                self.invalidate_heap_pin();
                bytes
            }
            None => {
                self.invalidate_pin();
                Vec::new()
            }
        }
    }

    pub fn try_compute_canonical_guest_state(
        &mut self,
    ) -> std::result::Result<Option<Vec<u8>>, anyhow::Error> {
        match self.try_read_canonical_guest_state() {
            Ok(Some(bytes)) => {
                self.invalidate_heap_pin();
                Ok(Some(bytes))
            }
            Ok(None) => {
                self.invalidate_pin();
                Ok(None)
            }
            Err(e) => {
                self.invalidate_pin();
                Err(e)
            }
        }
    }

    fn try_hash_canonical_guest_state(
        &mut self,
        host_ctx: &HostCtx,
    ) -> std::result::Result<Option<[u8; 32]>, anyhow::Error> {
        if self.fn_canonical.is_none() {
            return Ok(Some(TripletSnapshot::compute_canonical_state_hash(
                &[],
                host_ctx,
            )));
        }
        self.clear_loaded_stamps();
        let _ = self
            .store
            .set_fuel(self.default_fuel_budget.max(1_000_000));
        self.store
            .set_epoch_deadline(self.default_epoch_deadline_ms.max(50));
        let Some(ref fn_canon) = self.fn_canonical else {
            return Ok(Some(TripletSnapshot::compute_canonical_state_hash(
                &[],
                host_ctx,
            )));
        };
        fn_canon.call(&mut self.store, ())?;
        let extracted = {
            let data = self.memory.data(&self.store);
            if data.len() < HDR_END {
                None
            } else {
                let read_u32 = |off: usize| -> u32 {
                    u32::from_le_bytes(data[off..off + 4].try_into().unwrap())
                };
                if read_u32(HDR_MAGIC) != MMIO_MAGIC || read_u32(HDR_VERSION) != MMIO_VERSION {
                    None
                } else {
                    let out_ptr = read_u32(HDR_OUT_PTR) as usize;
                    let out_len = read_u32(HDR_OUT_LEN) as usize;
                    out_ptr
                        .checked_add(out_len)
                        .filter(|&end| end <= data.len())
                        .map(|end| {
                            (
                                TripletSnapshot::compute_canonical_state_hash(
                                    &data[out_ptr..end],
                                    host_ctx,
                                ),
                                out_ptr,
                                out_len,
                            )
                        })
                }
            }
        };
        match extracted {
            Some((hash, out_ptr, out_len)) => {
                self.zero_dirty_mmio(0, 0, out_ptr, out_len);
                Ok(Some(hash))
            }
            None => {
                self.zero_dirty_mmio(0, 0, 0, 0);
                Ok(None)
            }
        }
    }

    pub fn try_compute_canonical_hash(
        &mut self,
        host_ctx: &HostCtx,
    ) -> std::result::Result<Option<[u8; 32]>, anyhow::Error> {
        match self.try_hash_canonical_guest_state(host_ctx) {
            Ok(Some(hash)) => {
                self.invalidate_heap_pin();
                Ok(Some(hash))
            }
            Ok(None) => {
                self.invalidate_pin();
                Ok(None)
            }
            Err(e) => {
                self.invalidate_pin();
                Err(e)
            }
        }
    }

    pub fn try_compute_canonical_hash_for(
        &mut self,
        snap: &TripletSnapshot,
    ) -> std::result::Result<Option<[u8; 32]>, anyhow::Error> {
        match self.try_hash_canonical_guest_state(&snap.host_ctx) {
            Ok(Some(hash)) => {
                self.preserve_clean_stamps_after_readonly(snap);
                Ok(Some(hash))
            }
            Ok(None) => {
                self.invalidate_pin();
                Ok(None)
            }
            Err(e) => {
                self.invalidate_pin();
                Err(e)
            }
        }
    }

    pub fn try_compute_canonical_hash_and_repin(
        &mut self,
        env_id: u64,
        generation: u64,
        snap: &TripletSnapshot,
    ) -> std::result::Result<Option<[u8; 32]>, anyhow::Error> {
        match self.try_hash_canonical_guest_state(&snap.host_ctx) {
            Ok(Some(hash)) => {
                self.repin_after_readonly(env_id, generation, snap);
                Ok(Some(hash))
            }
            Ok(None) => {
                self.invalidate_pin();
                Ok(None)
            }
            Err(e) => {
                self.invalidate_pin();
                Err(e)
            }
        }
    }

    pub fn preserve_clean_stamps_after_readonly(&mut self, snap: &TripletSnapshot) {
        self.pinned_env_id = None;
        self.pinned_generation = 0;
        self.store.data_mut().bus_touched = false;
        let mem_len = self.memory.data_size(&self.store);
        if mem_len != snap.memory.total_logical_bytes() {
            self.invalidate_pin();
            return;
        }
        let clean_prefix = if self.uses_static_mmio_in_buf {
            MMIO_SCRATCH_END.min(mem_len)
        } else {
            0
        };
        snap.memory.refresh_clean_stamps(
            self.memory.data_mut(&mut self.store),
            clean_prefix,
            &mut self.loaded_small_stamps,
            &mut self.loaded_page_stamps,
        );
        self.dirty_high_water = mem_len;
    }

    pub fn try_compute_canonical_guest_state_for(
        &mut self,
        snap: &TripletSnapshot,
    ) -> std::result::Result<Option<Vec<u8>>, anyhow::Error> {
        match self.try_read_canonical_guest_state() {
            Ok(Some(bytes)) => {
                self.preserve_clean_stamps_after_readonly(snap);
                Ok(Some(bytes))
            }
            Ok(None) => {
                self.invalidate_pin();
                Ok(None)
            }
            Err(e) => {
                self.invalidate_pin();
                Err(e)
            }
        }
    }

    /// Computes canonical guest state bytes and repairs any scratch heap diffs in place so
    /// this worker remains hot-pinned to `(env_id, generation)`.
    pub fn compute_canonical_and_repin(
        &mut self,
        env_id: u64,
        generation: u64,
        snap: &TripletSnapshot,
    ) -> Vec<u8> {
        match self.read_canonical_guest_state() {
            Some(bytes) => {
                self.repin_after_readonly(env_id, generation, snap);
                bytes
            }
            None => {
                self.invalidate_pin();
                Vec::new()
            }
        }
    }

    pub fn try_compute_canonical_and_repin(
        &mut self,
        env_id: u64,
        generation: u64,
        snap: &TripletSnapshot,
    ) -> std::result::Result<Option<Vec<u8>>, anyhow::Error> {
        match self.try_read_canonical_guest_state() {
            Ok(Some(bytes)) => {
                self.repin_after_readonly(env_id, generation, snap);
                Ok(Some(bytes))
            }
            Ok(None) => {
                self.invalidate_pin();
                Ok(None)
            }
            Err(e) => {
                self.invalidate_pin();
                Err(e)
            }
        }
    }

    pub fn init_fresh(
        &mut self,
        host_ctx: HostCtx,
        config_json: &str,
        fuel_budget: u64,
        epoch_deadline_ticks: u64,
    ) -> Result<WorkerExecResult> {
        if let Some(pristine) = self.pristine_triplet.clone() {
            let target_bytes = pristine.memory.total_logical_bytes();
            if self.memory.data_size(&self.store) == target_bytes
                && self.mut_globals.len() == pristine.globals.len()
            {
                self.pinned_env_id = None;
                self.pinned_generation = 0;
                let written = pristine.memory.restore_into(
                    self.memory.data_mut(&mut self.store),
                    self.dirty_high_water,
                    &mut self.loaded_small_stamps,
                    &mut self.loaded_page_stamps,
                );
                self.dirty_high_water = written;
                let mut globals_ok = true;
                for (g_handle, g_val) in self.mut_globals.iter().zip(pristine.globals.iter()) {
                    if g_handle.set(&mut self.store, g_val.to_val()).is_err() {
                        globals_ok = false;
                        break;
                    }
                }
                if globals_ok {
                    let data = self.store.data_mut();
                    data.host_ctx = host_ctx;
                    data.bus_touched = false;
                    return self.exec_with_payload(
                        CallKind::Init,
                        config_json,
                        fuel_budget,
                        epoch_deadline_ticks,
                        true,
                    );
                }
                self.invalidate_pin();
            }
        }
        self.reinstantiate(host_ctx)?;
        self.exec_with_payload(
            CallKind::Init,
            config_json,
            fuel_budget,
            epoch_deadline_ticks,
            true,
        )
    }

    pub fn call_step(
        &mut self,
        action_json: &str,
        fuel_budget: u64,
        epoch_deadline_ticks: u64,
    ) -> Result<WorkerExecResult> {
        self.store.data_mut().host_ctx.advance_clock();
        self.exec_with_payload(
            CallKind::Step,
            action_json,
            fuel_budget,
            epoch_deadline_ticks,
            true,
        )
    }

    pub fn call_verify_and_repin(
        &mut self,
        env_id: u64,
        generation: u64,
        snap: &TripletSnapshot,
        fuel_budget: u64,
        epoch_deadline_ticks: u64,
        need_canonical_state: bool,
    ) -> Result<WorkerExecResult> {
        let res = self.exec_with_payload(
            CallKind::Verify,
            "",
            fuel_budget,
            epoch_deadline_ticks,
            false,
        );
        match res {
            Ok(mut exec) if exec.trap_kind.is_none() => {
                if need_canonical_state {
                    match self.try_hash_canonical_guest_state(&snap.host_ctx) {
                        Ok(Some(hash)) => {
                            exec.canonical_state_hash = Some(hash);
                        }
                        Ok(None) | Err(_) => {
                            self.invalidate_pin();
                            return Ok(exec);
                        }
                    }
                }
                self.repin_after_readonly(env_id, generation, snap);
                Ok(exec)
            }
            other => {
                self.invalidate_pin();
                other
            }
        }
    }

    pub fn call_verify_for(
        &mut self,
        snap: &TripletSnapshot,
        fuel_budget: u64,
        epoch_deadline_ticks: u64,
        need_canonical_state: bool,
    ) -> Result<WorkerExecResult> {
        let res = self.exec_with_payload(
            CallKind::Verify,
            "",
            fuel_budget,
            epoch_deadline_ticks,
            false,
        );
        match res {
            Ok(mut exec) if exec.trap_kind.is_none() => {
                if need_canonical_state {
                    match self.try_hash_canonical_guest_state(&snap.host_ctx) {
                        Ok(Some(hash)) => {
                            exec.canonical_state_hash = Some(hash);
                        }
                        Ok(None) | Err(_) => {
                            self.invalidate_pin();
                            return Ok(exec);
                        }
                    }
                }
                self.preserve_clean_stamps_after_readonly(snap);
                Ok(exec)
            }
            other => {
                self.invalidate_pin();
                other
            }
        }
    }

    pub fn call_verify(
        &mut self,
        fuel_budget: u64,
        epoch_deadline_ticks: u64,
        need_canonical_state: bool,
    ) -> Result<WorkerExecResult> {
        let res = self.exec_with_payload(
            CallKind::Verify,
            "",
            fuel_budget,
            epoch_deadline_ticks,
            false,
        );
        // Temporary Perceus allocations during `guest_verify` must not leave stale pinned heap state,
        // while keeping known-zero MMIO prefix pointers intact on clean non-trapping returns.
        match res {
            Ok(mut exec) if exec.trap_kind.is_none() => {
                if need_canonical_state {
                    match self.try_read_canonical_guest_state() {
                        Ok(Some(bytes)) => {
                            exec.canonical_guest_json = Some(bytes);
                        }
                        Ok(None) | Err(_) => {
                            self.invalidate_pin();
                            return Ok(exec);
                        }
                    }
                }
                self.invalidate_heap_pin();
                Ok(exec)
            }
            other => {
                self.invalidate_pin();
                other
            }
        }
    }

    fn exec_with_payload(
        &mut self,
        kind: CallKind,
        payload_json: &str,
        fuel_budget: u64,
        epoch_deadline_ticks: u64,
        commit_outbox_on_ok: bool,
    ) -> Result<WorkerExecResult> {
        let encoded = self.codec.encode_json_str(payload_json);
        if encoded.len() > i32::MAX as usize || encoded.len() > self.max_memory_bytes {
            if commit_outbox_on_ok {
                self.store.data_mut().host_ctx.rollback_uncommitted_outbox();
            }
            return Ok(WorkerExecResult {
                status: 3,
                response_json: r#"{"ok":false,"err":"INPUT_TOO_LARGE"}"#.to_string(),
                prune_branch: false,
                fuel_consumed: 0,
                memory_bytes: self.memory.data_size(&self.store),
                trap_kind: None,
                canonical_guest_json: None,
                canonical_state_hash: None,
            });
        }
        let len = encoded.len() as i32;

        let effective_budget = fuel_budget.max(1);
        self.store.set_fuel(effective_budget)?;
        self.store.set_epoch_deadline(epoch_deadline_ticks.max(1));
        let start_fuel = self.store.get_fuel().unwrap_or(effective_budget);

        // Clear chunk/page resident stamps BEFORE guest mutates linear memory so any
        // subsequent restore/rollback is guaranteed bit-exact.
        self.clear_loaded_stamps();

        let use_static_in_buf =
            self.uses_static_mmio_in_buf && len > 0 && encoded.len() <= IN_BUF_CAP;

        let ptr = if use_static_in_buf {
            IN_BUF_BASE as i32
        } else if len > 0 {
            match self.fn_alloc.call(&mut self.store, len) {
                Ok(p) if p >= 0 => p,
                Ok(_) => {
                    if commit_outbox_on_ok {
                        self.store.data_mut().host_ctx.rollback_uncommitted_outbox();
                    }
                    self.zero_dirty_mmio(0, 0, 0, 0);
                    let remaining_fuel = self.store.get_fuel().unwrap_or(0);
                    return Ok(WorkerExecResult {
                        status: 3,
                        response_json: r#"{"ok":false,"err":"INPUT_TOO_LARGE"}"#.to_string(),
                        prune_branch: false,
                        fuel_consumed: start_fuel.saturating_sub(remaining_fuel),
                        memory_bytes: self.memory.data_size(&self.store),
                        trap_kind: None,
                        canonical_guest_json: None,
                        canonical_state_hash: None,
                    });
                }
                Err(e) => {
                    let trap_kind = classify_trap(&e);
                    let remaining_fuel = self.store.get_fuel().unwrap_or(0);
                    if commit_outbox_on_ok {
                        self.store.data_mut().host_ctx.rollback_uncommitted_outbox();
                    }
                    self.invalidate_pin();
                    return Ok(WorkerExecResult {
                        status: 3,
                        response_json: format!(r#"{{"ok":false,"err":"TRAP","trap":"{trap_kind}"}}"#),
                        prune_branch: false,
                        fuel_consumed: start_fuel.saturating_sub(remaining_fuel),
                        memory_bytes: self.memory.data_size(&self.store),
                        trap_kind: Some(trap_kind),
                        canonical_guest_json: None,
                        canonical_state_hash: None,
                    });
                }
            }
        } else {
            0
        };

        if len > 0 {
            let mem_size = self.memory.data_size(&self.store);
            let start = if ptr >= 0 { ptr as usize } else { mem_size + 1 };
            let Some(end) = start.checked_add(encoded.len()).filter(|&e| e <= mem_size) else {
                if commit_outbox_on_ok {
                    self.store.data_mut().host_ctx.rollback_uncommitted_outbox();
                }
                let remaining_fuel = self.store.get_fuel().unwrap_or(0);
                self.invalidate_pin();
                return Ok(WorkerExecResult {
                    status: 3,
                    response_json: r#"{"ok":false,"err":"TRAP","trap":"MemoryOutOfBounds"}"#
                        .to_string(),
                    prune_branch: false,
                    fuel_consumed: start_fuel.saturating_sub(remaining_fuel),
                    memory_bytes: mem_size,
                    trap_kind: Some("MemoryOutOfBounds".to_string()),
                    canonical_guest_json: None,
                    canonical_state_hash: None,
                });
            };
            self.memory.data_mut(&mut self.store)[start..end].copy_from_slice(&encoded);
        }

        let call_res = match kind {
            CallKind::Init => self.fn_init.call(&mut self.store, (ptr, len)),
            CallKind::Step => self.fn_step.call(&mut self.store, (ptr, len)),
            CallKind::Verify => self.fn_verify.call(&mut self.store, (ptr, len)),
        };
        let mem_bytes = self.memory.data_size(&self.store);
        self.dirty_high_water = self.dirty_high_water.max(mem_bytes);

        if let Err(err) = call_res {
            let trap_kind = classify_trap(&err);
            let remaining_fuel = self.store.get_fuel().unwrap_or(0);
            let fuel_consumed = start_fuel.saturating_sub(remaining_fuel);
            if commit_outbox_on_ok {
                self.store.data_mut().host_ctx.rollback_uncommitted_outbox();
            }
            self.invalidate_pin();
            return Ok(WorkerExecResult {
                status: 3,
                response_json: format!(
                    r#"{{"ok":false,"err":"TRAP","trap":"{trap_kind}","detail":{}}}"#,
                    serde_json::to_string(&err.to_string()).unwrap_or_else(|_| "\"trap\"".into())
                ),
                prune_branch: false,
                fuel_consumed,
                memory_bytes: mem_bytes,
                trap_kind: Some(trap_kind),
                canonical_guest_json: None,
                canonical_state_hash: None,
            });
        }

        if len > 0 && !use_static_in_buf {
            if let Err(err) = self.fn_free.call(&mut self.store, (ptr, len)) {
                let trap_kind = classify_trap(&err);
                let remaining_fuel = self.store.get_fuel().unwrap_or(0);
                let fuel_consumed = start_fuel.saturating_sub(remaining_fuel);
                if commit_outbox_on_ok {
                    self.store.data_mut().host_ctx.rollback_uncommitted_outbox();
                }
                self.invalidate_pin();
                return Ok(WorkerExecResult {
                    status: 3,
                    response_json: format!(
                        r#"{{"ok":false,"err":"TRAP","trap":"{trap_kind}","detail":{}}}"#,
                        serde_json::to_string(&err.to_string()).unwrap_or_else(|_| "\"trap\"".into())
                    ),
                    prune_branch: false,
                    fuel_consumed,
                    memory_bytes: mem_bytes,
                    trap_kind: Some(trap_kind),
                    canonical_guest_json: None,
                    canonical_state_hash: None,
                });
            }
        }
        let remaining_fuel = self.store.get_fuel().unwrap_or(0);
        let fuel_consumed = start_fuel.saturating_sub(remaining_fuel);
        let (status, response_json, prune_branch, out_ptr, out_len) = self.read_mmio_output();
        if commit_outbox_on_ok && out_ptr >= MMIO_SCRATCH_END && out_len > 0 {
            if let (Ok(fp), Ok(fl)) = (i32::try_from(out_ptr), i32::try_from(out_len)) {
                let _ = self.store.set_fuel(effective_budget.max(100_000));
                self.store
                    .set_epoch_deadline(epoch_deadline_ticks.max(50));
                if let Err(err) = self.fn_free.call(&mut self.store, (fp, fl)) {
                    let trap_kind = classify_trap(&err);
                    self.store.data_mut().host_ctx.rollback_uncommitted_outbox();
                    self.invalidate_pin();
                    return Ok(WorkerExecResult {
                        status: 3,
                        response_json: format!(
                            r#"{{"ok":false,"err":"TRAP","trap":"{trap_kind}","detail":{}}}"#,
                            serde_json::to_string(&err.to_string())
                                .unwrap_or_else(|_| "\"trap\"".into())
                        ),
                        prune_branch: false,
                        fuel_consumed,
                        memory_bytes: mem_bytes,
                        trap_kind: Some(trap_kind),
                        canonical_guest_json: None,
                        canonical_state_hash: None,
                    });
                }
            }
        }
        if commit_outbox_on_ok {
            if status == 0 {
                self.store.data_mut().host_ctx.commit_outbox();
            } else {
                self.store.data_mut().host_ctx.rollback_uncommitted_outbox();
            }
        }
        let in_zero_len = if use_static_in_buf {
            encoded.len()
        } else {
            0
        };
        self.zero_dirty_mmio(ptr, in_zero_len, out_ptr, out_len);

        Ok(WorkerExecResult {
            status,
            response_json,
            prune_branch,
            fuel_consumed,
            memory_bytes: mem_bytes,
            trap_kind: None,
            canonical_guest_json: None,
            canonical_state_hash: None,
        })
    }
}

enum CallKind {
    Init,
    Step,
    Verify,
}

pub(crate) fn classify_trap(err: &anyhow::Error) -> String {
    if let Some(trap) = err.downcast_ref::<Trap>() {
        return match trap {
            Trap::OutOfFuel => "OutOfFuel".to_string(),
            Trap::Interrupt => "EpochTimeout".to_string(),
            Trap::MemoryOutOfBounds => "MemoryOutOfBounds".to_string(),
            Trap::StackOverflow => "StackOverflow".to_string(),
            Trap::UnreachableCodeReached => "UnreachableCodeReached".to_string(),
            other => format!("{other:?}"),
        };
    }
    let msg = err.to_string();
    if msg.contains("fuel") {
        "OutOfFuel".to_string()
    } else if msg.contains("epoch") || msg.contains("interrupt") {
        "EpochTimeout".to_string()
    } else if msg.contains("memory") || msg.contains("out of bounds") || msg.contains("grow") {
        "MemoryLimitExceeded".to_string()
    } else {
        format!("Trap:{msg}")
    }
}

#[allow(clippy::type_complexity)]
fn instantiate_slot(
    engine: &Engine,
    module: &Module,
    linker: &Linker<StoreData>,
    mut_global_names: &[String],
    max_memory_bytes: usize,
    host_ctx: HostCtx,
    capture_pristine: bool,
) -> Result<(
    Store<StoreData>,
    Instance,
    Memory,
    SmallVec<[Global; 8]>,
    TypedFunc<i32, i32>,
    TypedFunc<(i32, i32), ()>,
    TypedFunc<(i32, i32), i32>,
    TypedFunc<(i32, i32), i32>,
    TypedFunc<(i32, i32), i32>,
    Option<TypedFunc<(), i32>>,
    bool,
    Option<TripletSnapshot>,
)> {
    let limits = StoreLimitsBuilder::new()
        .memory_size(max_memory_bytes)
        .instances(1)
        .tables(4)
        .build();
    let mut store = Store::new(
        engine,
        StoreData {
            host_ctx,
            limits,
            bus_touched: false,
        },
    );
    store.limiter(|data| &mut data.limits);
    store.set_fuel(10_000_000)?;
    store.set_epoch_deadline(1_000);

    let instance = linker.instantiate(&mut store, module)?;
    let memory = instance
        .get_memory(&mut store, "memory")
        .ok_or_else(|| SongBoxError::ProtocolError("missing exported linear memory 'memory'".into()))?;

    let mut mut_globals: SmallVec<[Global; 8]> = SmallVec::new();
    for name in mut_global_names {
        if let Some(g) = instance.get_global(&mut store, name) {
            mut_globals.push(g);
        }
    }

    let mut start_pure = !store.data().bus_touched
        && store.data().host_ctx.rng.get_word_pos() == 0
        && store.data().host_ctx.outbox.is_empty()
        && store.data().host_ctx.memfs.is_empty();
    let mut pristine_globals: SmallVec<[GlobalValue; 8]> = SmallVec::new();
    for g in &mut_globals {
        let val = g.get(&mut store);
        match GlobalValue::from_val(&val) {
            Some(gv) => pristine_globals.push(gv),
            None => {
                start_pure = false;
                break;
            }
        }
    }
    let pristine_mem = if capture_pristine && start_pure {
        Some(MemorySnapshot::capture_with_zero_prefix(
            memory.data(&store),
            None,
            0,
        ))
    } else {
        None
    };

    let fn_alloc = instance.get_typed_func::<i32, i32>(&mut store, "guest_alloc")?;
    let fn_free = instance.get_typed_func::<(i32, i32), ()>(&mut store, "guest_free")?;
    let fn_init = instance.get_typed_func::<(i32, i32), i32>(&mut store, "guest_init")?;
    let fn_step = instance.get_typed_func::<(i32, i32), i32>(&mut store, "guest_step")?;
    let fn_verify = instance.get_typed_func::<(i32, i32), i32>(&mut store, "guest_verify")?;
    let fn_canonical = instance
        .get_typed_func::<(), i32>(&mut store, "guest_canonical_state")
        .ok();

    let uses_static_mmio_in_buf = if memory.data_size(&store) >= MMIO_SCRATCH_END {
        match fn_alloc.call(&mut store, 8) {
            Ok(p) if p == IN_BUF_BASE as i32 => {
                let _ = fn_free.call(&mut store, (p, 8));
                let data = memory.data_mut(&mut store);
                let hdr_end = HDR_END.min(data.len());
                data[..hdr_end].fill(0);
                crate::snapshot::is_all_zero(&data[..MMIO_SCRATCH_END])
            }
            _ => false,
        }
    } else {
        false
    };

    if start_pure && mut_globals.len() == pristine_globals.len() {
        for (g, gv) in mut_globals.iter().zip(pristine_globals.iter()) {
            let _ = g.set(&mut store, gv.to_val());
        }
    }
    let initial_pristine = if let Some(pm) = pristine_mem {
        let cur_len = memory.data_size(&store);
        if cur_len == pm.total_logical_bytes() {
            let mut dummy_s = Vec::new();
            let mut dummy_p = Vec::new();
            pm.restore_into(
                memory.data_mut(&mut store),
                cur_len,
                &mut dummy_s,
                &mut dummy_p,
            );
            let mut clean_ctx = store.data().host_ctx.clone();
            clean_ctx.outbox.clear();
            clean_ctx.committed_outbox_cursor = 0;
            Some(TripletSnapshot {
                memory: pm,
                globals: pristine_globals,
                host_ctx: clean_ctx,
                canonical_state_hash: OnceLock::new(),
                raw_memory_hash: OnceLock::new(),
            })
        } else {
            None
        }
    } else {
        None
    };

    Ok((
        store,
        instance,
        memory,
        mut_globals,
        fn_alloc,
        fn_free,
        fn_init,
        fn_step,
        fn_verify,
        fn_canonical,
        uses_static_mmio_in_buf,
        initial_pristine,
    ))
}
