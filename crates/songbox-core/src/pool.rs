use crate::abi::AbiCodec;
use crate::aot_cache::{AotArtifactInfo, AotCacheManager};
use crate::atif::{
    build_atif_trajectory, AtifEvalSummary, AtifExportOptions, AtifInitRecord, AtifTrajectory,
    AtifTurnRecord,
};
use crate::error::{Result, SongBoxError};
use crate::host_bus::{CapabilityPolicy, HostCtx, OutboxEvent, SemanticStubRegistry};
use crate::snapshot::{GlobalValue, TripletSnapshot, WASM_PAGE_SIZE};
use crate::telemetry::{TelemetryHub, TelemetrySnapshot, TrajectoryRecord};
use crate::worker::{build_engine, build_songbox_linker, EpochTicker, HotWorker};
use parking_lot::{Mutex, RwLock};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{fence, AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;
use wasmtime::{Engine, ExternType, Linker, Module, ValType};

const ENV_SHARDS: usize = 64;
const SNAP_SHARDS: usize = 16;
const PAR_RESET_THRESHOLD: usize = 4;
const PAR_STEP_THRESHOLD: usize = 16;

#[inline]
fn par_step_threshold(threads: usize) -> usize {
    (threads * 8).max(PAR_STEP_THRESHOLD)
}

trait BatchActions: Sync {
    fn len(&self) -> usize;
    fn get(&self, idx: usize) -> &str;
    #[inline]
    fn pre_encoded(&self) -> Option<&[u8]> {
        None
    }
}

impl<S: AsRef<str> + Sync> BatchActions for &[S] {
    #[inline]
    fn len(&self) -> usize {
        <[S]>::len(self)
    }

    #[inline]
    fn get(&self, idx: usize) -> &str {
        self[idx].as_ref()
    }
}

struct SameAction<'a> {
    action: &'a str,
    encoded: std::borrow::Cow<'a, [u8]>,
    count: usize,
}

impl BatchActions for SameAction<'_> {
    #[inline]
    fn len(&self) -> usize {
        self.count
    }

    #[inline]
    fn get(&self, _idx: usize) -> &str {
        self.action
    }

    #[inline]
    fn pre_encoded(&self) -> Option<&[u8]> {
        Some(self.encoded.as_ref())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PoolConfig {
    pub wasm_path: PathBuf,
    pub cache_dir: PathBuf,
    pub num_workers: usize,
    pub max_memory_bytes: usize,
    pub keep_resident_bytes: usize,
    pub default_fuel_budget: u64,
    pub default_epoch_deadline_ms: u64,
    pub base_clock_ms: u64,
    pub clock_step_delta_ms: u64,
    pub codec: AbiCodec,
    pub policy: CapabilityPolicy,
    pub max_trajectory_records: usize,
    pub eager_state_hash: bool,
}

impl PoolConfig {
    pub fn new(wasm_path: impl Into<PathBuf>) -> Self {
        Self {
            wasm_path: wasm_path.into(),
            cache_dir: PathBuf::from(".songbox_cache"),
            num_workers: std::thread::available_parallelism()
                .map(|n| n.get().clamp(2, 16))
                .unwrap_or(2),
            max_memory_bytes: 2 * 1024 * 1024, // 2 MiB hard cap (converged from 4 GiB)
            keep_resident_bytes: 256 * 1024,
            default_fuel_budget: 2_000_000,
            default_epoch_deadline_ms: 200,
            base_clock_ms: 1_700_000_000_000,
            clock_step_delta_ms: 1_000,
            codec: AbiCodec::Json,
            policy: CapabilityPolicy::default(),
            max_trajectory_records: 8_192,
            eager_state_hash: false,
        }
    }

    pub fn with_skill_dir(mut self, skill_dir: impl AsRef<Path>) -> Result<Self> {
        let pkg = crate::mcp_bridge::SkillPackage::load_from_dir(skill_dir)?;
        self.policy = pkg.to_capability_policy();
        Ok(self)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepOutcome {
    pub env_id: u64,
    pub status: i32,
    pub response_json: String,
    pub prune_branch: bool,
    pub fuel_consumed: u64,
    pub memory_bytes: usize,
    pub latency_us: u64,
    pub trap_kind: Option<String>,
    pub rolled_back: bool,
    pub state_hash_hex: String,
    pub memory_hash_hex: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalOutcome {
    pub env_id: u64,
    pub status: i32,
    pub report_json: String,
    pub fuel_consumed: u64,
    pub latency_us: u64,
    pub state_hash_hex: String,
    #[serde(default)]
    pub score: f64,
    #[serde(default)]
    pub hard_gate_passed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PoolMetrics {
    pub live_envs: usize,
    pub stored_snapshots: usize,
    pub worker_slots: usize,
    pub wasm_bytes_len: usize,
    pub cwasm_bytes_len: usize,
    pub cwasm_cache_hit: bool,
    pub exported_mut_globals: usize,
    pub snapshot_stored_bytes_total: usize,
    pub cow_snapshots_count: usize,
    pub telemetry: TelemetrySnapshot,
}

struct EnvRecord {
    state: Arc<TripletSnapshot>,
    generation: u64,
    step_idx: u64,
    atif_init: Option<Arc<AtifInitRecord>>,
    atif_turns: Arc<VecDeque<Arc<AtifTurnRecord>>>,
    last_eval: Option<AtifEvalSummary>,
    parent_snapshot_id: Option<u64>,
}

#[derive(Clone)]
struct SnapshotRecord {
    state: Arc<TripletSnapshot>,
    step_idx: u64,
    atif_init: Option<Arc<AtifInitRecord>>,
    atif_turns: Arc<VecDeque<Arc<AtifTurnRecord>>>,
}

#[repr(align(64))]
struct AlignedWorkerSlot {
    busy: AtomicBool,
    pinned_env: AtomicU64,
    worker: Mutex<HotWorker>,
}

struct WorkerPoolQueue {
    slots: Box<[AlignedWorkerSlot]>,
    epoch_ticker: Arc<EpochTicker>,
    waiters: AtomicUsize,
    sleep_lock: Mutex<()>,
    cv: parking_lot::Condvar,
}

impl WorkerPoolQueue {
    fn new(workers: Vec<HotWorker>, epoch_ticker: Arc<EpochTicker>) -> Self {
        let slots = workers
            .into_iter()
            .map(|w| AlignedWorkerSlot {
                busy: AtomicBool::new(false),
                pinned_env: AtomicU64::new(0),
                worker: Mutex::new(w),
            })
            .collect();
        Self {
            slots,
            epoch_ticker,
            waiters: AtomicUsize::new(0),
            sleep_lock: Mutex::new(()),
            cv: parking_lot::Condvar::new(),
        }
    }

    #[inline]
    fn try_claim(&self, idx: usize) -> bool {
        !self.slots[idx].busy.load(Ordering::Relaxed)
            && self.slots[idx]
                .busy
                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
    }

    #[inline]
    fn try_acquire(&self, preferred_env_id: u64) -> Option<usize> {
        let n = self.slots.len();
        if n == 0 {
            return None;
        }
        let home = (preferred_env_id as usize) % n;
        if preferred_env_id != 0 {
            // Tier 1: exact pinned slot matching preferred_env_id
            for off in 0..n {
                let idx = (home + off) % n;
                if self.slots[idx].pinned_env.load(Ordering::Relaxed) == preferred_env_id
                    && self.try_claim(idx)
                {
                    return Some(idx);
                }
            }
        } else if let Some(tidx) = rayon::current_thread_index() {
            let idx = tidx % n;
            if self.try_claim(idx) {
                return Some(idx);
            }
        }
        // Tier 2: unpinned empty slot starting at deterministic home bucket
        for off in 0..n {
            let idx = (home + off) % n;
            if self.slots[idx].pinned_env.load(Ordering::Relaxed) == 0 && self.try_claim(idx) {
                return Some(idx);
            }
        }
        // Tier 3: any free slot starting at home
        for off in 0..n {
            let idx = (home + off) % n;
            if self.try_claim(idx) {
                return Some(idx);
            }
        }
        None
    }

    fn acquire(&self, preferred_env_id: u64) -> WorkerLease<'_> {
        if let Some(idx) = self.try_acquire(preferred_env_id) {
            return WorkerLease {
                pool: self,
                idx,
                _epoch: self.epoch_ticker.enter(),
            };
        }
        let mut guard = self.sleep_lock.lock();
        self.waiters.fetch_add(1, Ordering::Relaxed);
        fence(Ordering::SeqCst);
        loop {
            if let Some(idx) = self.try_acquire(preferred_env_id) {
                self.waiters.fetch_sub(1, Ordering::Relaxed);
                return WorkerLease {
                    pool: self,
                    idx,
                    _epoch: self.epoch_ticker.enter(),
                };
            }
            self.cv.wait(&mut guard);
        }
    }

    fn clear_pinned_if<F: Fn(u64) -> bool>(&self, pred: F) {
        for slot in self.slots.iter() {
            let pinned = slot.pinned_env.load(Ordering::Relaxed);
            if pinned != 0 && pred(pinned) {
                let _ = slot
                    .pinned_env
                    .compare_exchange(pinned, 0, Ordering::Relaxed, Ordering::Relaxed);
            }
        }
    }
}

struct SlotGuard<'a> {
    slot: &'a AlignedWorkerSlot,
    guard: parking_lot::MutexGuard<'a, HotWorker>,
}

impl std::ops::Deref for SlotGuard<'_> {
    type Target = HotWorker;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl std::ops::DerefMut for SlotGuard<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

impl Drop for SlotGuard<'_> {
    fn drop(&mut self) {
        self.slot
            .pinned_env
            .store(self.guard.pinned_env_id.unwrap_or(0), Ordering::Relaxed);
    }
}

struct WorkerLease<'a> {
    pool: &'a WorkerPoolQueue,
    idx: usize,
    _epoch: crate::worker::EpochGuard<'a>,
}

impl<'a> WorkerLease<'a> {
    #[inline]
    fn worker(&self) -> SlotGuard<'_> {
        let slot = &self.pool.slots[self.idx];
        SlotGuard {
            slot,
            guard: slot.worker.lock(),
        }
    }
}

impl Drop for WorkerLease<'_> {
    fn drop(&mut self) {
        self.pool.slots[self.idx].busy.swap(false, Ordering::SeqCst);
        if self.pool.waiters.load(Ordering::Relaxed) > 0 {
            let _guard = self.pool.sleep_lock.lock();
            self.pool.cv.notify_one();
        }
    }
}

pub struct SandboxPool {
    config: PoolConfig,
    engine: Engine,
    _module: Module,
    _linker: Arc<Linker<crate::worker::StoreData>>,
    _epoch_ticker: Arc<EpochTicker>,
    artifact: AotArtifactInfo,
    pristine_triplet: Option<Arc<TripletSnapshot>>,
    workers: WorkerPoolQueue,
    rayon_pool: rayon::ThreadPool,
    envs: Box<[RwLock<HashMap<u64, Arc<Mutex<EnvRecord>>>>; ENV_SHARDS]>,
    snapshots: Box<[RwLock<HashMap<u64, SnapshotRecord>>; SNAP_SHARDS]>,
    empty_atif_turns: Arc<VecDeque<Arc<AtifTurnRecord>>>,
    skill_cache: RwLock<
        HashMap<PathBuf, (Option<std::time::SystemTime>, u64, Arc<crate::mcp_bridge::SkillPackage>)>,
    >,
    http_stubs: RwLock<Arc<SemanticStubRegistry>>,
    stubs_version: AtomicU64,
    policy: Arc<CapabilityPolicy>,
    next_env_id: AtomicU64,
    next_snap_id: AtomicU64,
    telemetry: Arc<TelemetryHub>,
}

impl SandboxPool {
    pub fn new(config: PoolConfig) -> Result<Self> {
        if config.num_workers == 0 {
            return Err(SongBoxError::InvalidArgument(
                "num_workers must be at least 1".into(),
            ));
        }
        if config.default_fuel_budget == 0 {
            return Err(SongBoxError::InvalidArgument(
                "default_fuel_budget must be at least 1".into(),
            ));
        }
        if config.default_epoch_deadline_ms == 0 {
            return Err(SongBoxError::InvalidArgument(
                "default_epoch_deadline_ms must be at least 1".into(),
            ));
        }
        if config.max_memory_bytes < WASM_PAGE_SIZE {
            return Err(SongBoxError::InvalidArgument(format!(
                "max_memory_bytes ({}) must be at least one Wasm page ({WASM_PAGE_SIZE})",
                config.max_memory_bytes
            )));
        }
        let wasm_bytes = fs::read(&config.wasm_path)?;
        // Reserve headroom slots so parallel `reset_batch` calls can reinstantiate
        // cleanly without colliding on the pooling allocator limit.
        let pool_slots = (config.num_workers.max(1) * 2 + 4) as u32;
        let (engine, tag) = build_engine(
            pool_slots,
            config.max_memory_bytes,
            config.keep_resident_bytes,
        )?;
        let aot_cache = AotCacheManager::new(&config.cache_dir, tag)?;
        let (module, artifact) = aot_cache.load_or_compile(&engine, &wasm_bytes)?;
        let linker = Arc::new(build_songbox_linker(&engine)?);
        let mut_global_names = Arc::new(artifact.exported_mut_globals.clone());
        let epoch_ticker = Arc::new(EpochTicker::start(engine.clone(), 1));
        let policy = Arc::new(config.policy.clone());
        let http_stubs = Arc::new(SemanticStubRegistry::new());
        let mut default_ctx = HostCtx::new(
            0,
            config.base_clock_ms,
            config.clock_step_delta_ms,
            Arc::clone(&http_stubs),
            Arc::clone(&policy),
        );
        default_ctx.http_stubs_version = 1;

        let mut workers = Vec::with_capacity(config.num_workers.max(1));
        let mut pristine_triplet: Option<Arc<TripletSnapshot>> = None;
        {
            let _init_epoch = epoch_ticker.enter();
            for worker_idx in 0..config.num_workers.max(1) {
                let capture_pristine = worker_idx == 0 && artifact.can_fast_reset;
                let mut w = HotWorker::new(
                    engine.clone(),
                    module.clone(),
                    Arc::clone(&linker),
                    Arc::clone(&mut_global_names),
                    config.max_memory_bytes,
                    config.default_fuel_budget,
                    config.default_epoch_deadline_ms,
                    config.codec,
                    default_ctx.clone(),
                    capture_pristine,
                )?;
                if capture_pristine {
                    pristine_triplet = w.take_initial_pristine().map(Arc::new);
                }
                w.set_pristine_triplet(pristine_triplet.clone());
                workers.push(w);
            }
        }

        let rayon_threads = config.num_workers.max(1).min(
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(2),
        );
        let rayon_pool = rayon::ThreadPoolBuilder::new()
            .num_threads(rayon_threads)
            .thread_name(|i| format!("songbox-rayon-{i}"))
            .build()
            .map_err(|e| SongBoxError::Runtime(anyhow::anyhow!(e)))?;

        Ok(Self {
            telemetry: Arc::new(TelemetryHub::new(config.max_trajectory_records)),
            config,
            engine,
            _module: module,
            _linker: linker,
            workers: WorkerPoolQueue::new(workers, Arc::clone(&epoch_ticker)),
            _epoch_ticker: epoch_ticker,
            artifact,
            pristine_triplet,
            rayon_pool,
            envs: Box::new(std::array::from_fn(|_| RwLock::new(HashMap::new()))),
            snapshots: Box::new(std::array::from_fn(|_| RwLock::new(HashMap::new()))),
            empty_atif_turns: Arc::new(VecDeque::new()),
            skill_cache: RwLock::new(HashMap::new()),
            http_stubs: RwLock::new(http_stubs),
            stubs_version: AtomicU64::new(1),
            policy,
            next_env_id: AtomicU64::new(1),
            next_snap_id: AtomicU64::new(1),
        })
    }

    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    pub fn artifact_info(&self) -> &AotArtifactInfo {
        &self.artifact
    }

    pub fn register_http_stub(&self, endpoint: &str, query_json: &str, response_json: &str) {
        let mut guard = self.http_stubs.write();
        let mut next = (**guard).clone();
        next.register(endpoint, query_json, response_json);
        *guard = Arc::new(next);
        self.stubs_version.fetch_add(1, Ordering::Release);
    }

    fn current_stubs_versioned(&self) -> (Arc<SemanticStubRegistry>, u64) {
        let guard = self.http_stubs.read();
        (Arc::clone(&guard), self.stubs_version.load(Ordering::Acquire))
    }

    #[inline]
    fn sync_worker_stubs(&self, w: &mut HotWorker) {
        let cur_stubs_ver = self.stubs_version.load(Ordering::Acquire);
        if w.host_ctx_stubs_version() != cur_stubs_ver {
            let (stubs, ver) = self.current_stubs_versioned();
            w.set_http_stubs(stubs, ver);
        }
    }

    #[inline]
    fn validate_exec_budgets(
        fuel_budget: Option<u64>,
        epoch_deadline_ms: Option<u64>,
    ) -> Result<()> {
        if fuel_budget == Some(0) {
            return Err(SongBoxError::InvalidArgument(
                "fuel_budget must be at least 1".into(),
            ));
        }
        if epoch_deadline_ms == Some(0) {
            return Err(SongBoxError::InvalidArgument(
                "epoch_deadline_ms must be at least 1".into(),
            ));
        }
        Ok(())
    }

    fn ensure_eager_hashes(
        &self,
        w: &mut HotWorker,
        env_id: u64,
        gen: u64,
        snap: &TripletSnapshot,
    ) -> (String, String) {
        let mh = *snap.raw_memory_hash.get_or_init(|| {
            TripletSnapshot::compute_raw_memory_hash(&snap.memory, &snap.globals, &snap.host_ctx)
        });
        let sh = if let Some(h) = snap.canonical_state_hash.get() {
            hex_hash(h)
        } else {
            let pinned_ok = w.pinned_env_id == Some(env_id) && w.pinned_generation == gen;
            if pinned_ok || w.restore_triplet(env_id, gen, snap).is_ok() {
                if let Ok(Some(h)) = w.try_compute_canonical_hash_and_repin(env_id, gen, snap) {
                    let _ = snap.canonical_state_hash.set(h);
                    hex_hash(&h)
                } else {
                    String::new()
                }
            } else {
                String::new()
            }
        };
        (sh, hex_hash(&mh))
    }

    /// Creates `count` live environments sharing the precompiled `.cwasm` mmap and CoW chunks.
    pub fn create_envs(
        &self,
        count: usize,
        base_seed: u64,
        init_config_json: &str,
    ) -> Result<Vec<u64>> {
        if count == 0 {
            return Ok(Vec::new());
        }
        let (stubs, stubs_ver) = self.current_stubs_versioned();
        let mut base_ctx = HostCtx::new(
            base_seed,
            self.config.base_clock_ms,
            self.config.clock_step_delta_ms,
            stubs,
            Arc::clone(&self.policy),
        );
        base_ctx.http_stubs_version = stubs_ver;
        let record_traj = self.telemetry.record_trajectories_enabled();
        let (template, template_init_resp) = {
            let lease = self.workers.acquire(0);
            let mut w = lease.worker();
            let res = w.init_fresh(
                base_ctx,
                init_config_json,
                self.config.default_fuel_budget,
                self.config.default_epoch_deadline_ms,
            )?;
            if let Some(trap) = res.trap_kind {
                w.invalidate_pin();
                return Err(SongBoxError::ProtocolError(format!(
                    "guest_init trapped during create_envs: {trap}"
                )));
            }
            if res.status != 0 {
                w.invalidate_pin();
                return Err(SongBoxError::InvalidArgument(format!(
                    "guest_init failed during create_envs (status={}): {}",
                    res.status, res.response_json
                )));
            }
            let init_resp = if record_traj {
                res.response_json
            } else {
                String::new()
            };
            let snap = w.capture_clean_triplet_from_last(
                self.pristine_triplet.as_deref(),
                None,
                self.config.eager_state_hash,
            );
            if self.config.eager_state_hash {
                match w.try_compute_canonical_hash(&snap.host_ctx) {
                    Ok(Some(h)) => {
                        let _ = snap.canonical_state_hash.set(h);
                    }
                    Ok(None) => {}
                    Err(e) => {
                        return Err(SongBoxError::ProtocolError(format!(
                            "guest_canonical_state trapped during create_envs: {e}"
                        )));
                    }
                }
            }
            w.invalidate_pin();
            (Arc::new(snap), init_resp)
        };

        let init_rng_word_pos = template.host_ctx.rng.get_word_pos();
        let init_cfg_shared: Option<Arc<str>> = if record_traj {
            Some(Arc::from(init_config_json))
        } else {
            None
        };
        let init_resp_shared: Option<Arc<str>> = if record_traj {
            Some(Arc::from(template_init_resp.as_str()))
        } else {
            None
        };
        let mut env_ids = Vec::with_capacity(count);
        let mut buckets: [Vec<(u64, Arc<Mutex<EnvRecord>>)>; ENV_SHARDS] =
            std::array::from_fn(|_| Vec::new());
        let base_id = self.next_env_id.fetch_add(count as u64, Ordering::Relaxed);
        for i in 0..count {
            let id = base_id.wrapping_add(i as u64);
            let seed = base_seed.wrapping_add(i as u64);
            let state = if i == 0 {
                Arc::clone(&template)
            } else {
                let mut host_ctx = template.host_ctx.clone();
                host_ctx.rng_seed = seed;
                host_ctx.rng = rand::SeedableRng::seed_from_u64(host_ctx.rng_seed);
                host_ctx.rng.set_word_pos(init_rng_word_pos);
                let next = template.clone_with_host_ctx(host_ctx);
                if let Some(h) = template.canonical_state_hash.get() {
                    let _ = next.canonical_state_hash.set(*h);
                }
                if self.config.eager_state_hash {
                    let _ = next.raw_memory_hash.set(TripletSnapshot::compute_raw_memory_hash(
                        &next.memory,
                        &next.globals,
                        &next.host_ctx,
                    ));
                }
                Arc::new(next)
            };
            let atif_init = if record_traj {
                Some(Arc::new(AtifInitRecord {
                    timestamp_ms: state.host_ctx.logical_clock_ms,
                    seed,
                    init_config_json: Arc::clone(init_cfg_shared.as_ref().unwrap()),
                    init_response_json: Arc::clone(init_resp_shared.as_ref().unwrap()),
                }))
            } else {
                None
            };
            let shard_idx = (id as usize) & (ENV_SHARDS - 1);
            buckets[shard_idx].push((
                id,
                Arc::new(Mutex::new(EnvRecord {
                    state,
                    generation: 1,
                    step_idx: 0,
                    atif_init,
                    atif_turns: Arc::clone(&self.empty_atif_turns),
                    last_eval: None,
                    parent_snapshot_id: None,
                })),
            ));
            env_ids.push(id);
        }
        for (shard_idx, items) in buckets.into_iter().enumerate() {
            if !items.is_empty() {
                let mut shard = self.envs[shard_idx].write();
                shard.reserve(items.len());
                for (id, rec) in items {
                    shard.insert(id, rec);
                }
            }
        }
        Ok(env_ids)
    }

    pub fn reset_batch(
        &self,
        env_ids: &[u64],
        seeds: &[u64],
        config_jsons: &[String],
    ) -> Result<Vec<StepOutcome>> {
        if !seeds.is_empty() && seeds.len() != env_ids.len() {
            return Err(SongBoxError::InvalidArgument(format!(
                "reset_batch seeds length ({}) must match env_ids length ({})",
                seeds.len(),
                env_ids.len()
            )));
        }
        if !config_jsons.is_empty() && config_jsons.len() != env_ids.len() {
            return Err(SongBoxError::InvalidArgument(format!(
                "reset_batch config_jsons length ({}) must match env_ids length ({})",
                config_jsons.len(),
                env_ids.len()
            )));
        }
        if env_ids.is_empty() {
            return Ok(Vec::new());
        }
        self.telemetry.record_batch();
        let (stubs, stubs_ver) = self.current_stubs_versioned();
        let eager = self.config.eager_state_hash;
        if env_ids.len() == 1 {
            let env_id = env_ids[0];
            let seed = seeds.first().copied().unwrap_or(0);
            let cfg_json = config_jsons.first().map(String::as_str).unwrap_or("{}");
            return Ok(vec![self.reset_one(
                env_id, seed, cfg_json, &stubs, stubs_ver, eager,
            )?]);
        }
        let threads = self.rayon_pool.current_num_threads();
        if env_ids.len() < PAR_RESET_THRESHOLD || threads <= 1 {
            return env_ids
                .iter()
                .enumerate()
                .map(|(i, &env_id)| {
                    let seed = seeds.get(i).copied().unwrap_or(i as u64);
                    let cfg_json = config_jsons.get(i).map(String::as_str).unwrap_or("{}");
                    self.reset_one(env_id, seed, cfg_json, &stubs, stubs_ver, eager)
                })
                .collect();
        }
        let min_len = (env_ids.len() / (threads * 4)).max(2);
        let results: Vec<Result<StepOutcome>> = self.rayon_pool.install(|| {
            (0..env_ids.len())
                .into_par_iter()
                .with_min_len(min_len)
                .map(|i| {
                    let env_id = env_ids[i];
                    let seed = seeds.get(i).copied().unwrap_or(i as u64);
                    let cfg_json = config_jsons.get(i).map(String::as_str).unwrap_or("{}");
                    self.reset_one(env_id, seed, cfg_json, &stubs, stubs_ver, eager)
                })
                .collect()
        });

        results.into_iter().collect()
    }

    fn reset_one(
        &self,
        env_id: u64,
        seed: u64,
        cfg_json: &str,
        stubs: &Arc<SemanticStubRegistry>,
        stubs_ver: u64,
        eager: bool,
    ) -> Result<StepOutcome> {
        let t0 = Instant::now();
        let env_arc = self.get_env_arc(env_id)?;
        let mut host_ctx = HostCtx::new(
            seed,
            self.config.base_clock_ms,
            self.config.clock_step_delta_ms,
            Arc::clone(stubs),
            Arc::clone(&self.policy),
        );
        host_ctx.http_stubs_version = stubs_ver;
        // Lock hierarchy: strictly WorkerLease -> env_arc.
        let lease = self.workers.acquire(env_id);
        let mut w = lease.worker();
        let mut env = env_arc.lock();
        self.telemetry.record_worker_miss();
        let exec = w.init_fresh(
            host_ctx,
            cfg_json,
            self.config.default_fuel_budget,
            self.config.default_epoch_deadline_ms,
        )?;
        if exec.trap_kind.is_some() || exec.status != 0 {
            w.invalidate_pin();
            self.telemetry.record_step_counters(
                exec.fuel_consumed,
                exec.memory_bytes,
                exec.trap_kind.is_some(),
                exec.prune_branch,
                true,
            );
            let (sh, mh) = if eager {
                self.ensure_eager_hashes(&mut w, env_id, env.generation, &env.state)
            } else {
                (
                    opt_hex_hash(env.state.canonical_state_hash.get()),
                    opt_hex_hash(env.state.raw_memory_hash.get()),
                )
            };
            return Ok(StepOutcome {
                env_id,
                status: exec.status,
                response_json: exec.response_json,
                prune_branch: exec.prune_branch,
                fuel_consumed: exec.fuel_consumed,
                memory_bytes: exec.memory_bytes,
                latency_us: t0.elapsed().as_micros() as u64,
                trap_kind: exec.trap_kind,
                rolled_back: true,
                state_hash_hex: sh,
                memory_hash_hex: mh,
            });
        }
        let next_snap = Arc::new(w.capture_clean_triplet_from_last(
            self.pristine_triplet.as_deref(),
            None,
            eager,
        ));
        let next_gen = env.generation.wrapping_add(1);
        let state_hash_hex = if eager {
            match w.try_compute_canonical_hash_and_repin(env_id, next_gen, &next_snap) {
                Ok(Some(h)) => {
                    let _ = next_snap.canonical_state_hash.set(h);
                    hex_hash(&h)
                }
                Ok(None) => String::new(),
                Err(err) => {
                    let trap_kind = crate::worker::classify_trap(&err);
                    w.invalidate_pin();
                    self.telemetry.record_step_counters(
                        exec.fuel_consumed,
                        exec.memory_bytes,
                        true,
                        false,
                        true,
                    );
                    let (sh, mh) =
                        self.ensure_eager_hashes(&mut w, env_id, env.generation, &env.state);
                    return Ok(StepOutcome {
                        env_id,
                        status: 3,
                        response_json: format!(
                            r#"{{"ok":false,"err":"TRAP","trap":"{trap_kind}","detail":{}}}"#,
                            serde_json::to_string(&err.to_string())
                                .unwrap_or_else(|_| "\"trap\"".into())
                        ),
                        prune_branch: false,
                        fuel_consumed: exec.fuel_consumed,
                        memory_bytes: exec.memory_bytes,
                        latency_us: t0.elapsed().as_micros() as u64,
                        trap_kind: Some(trap_kind),
                        rolled_back: true,
                        state_hash_hex: sh,
                        memory_hash_hex: mh,
                    });
                }
            }
        } else {
            w.pinned_env_id = Some(env_id);
            w.pinned_generation = next_gen;
            opt_hex_hash(next_snap.canonical_state_hash.get())
        };
        env.state = Arc::clone(&next_snap);
        env.generation = next_gen;
        env.step_idx = 0;
        env.last_eval = None;
        env.parent_snapshot_id = None;
        if self.telemetry.record_trajectories_enabled() {
            env.atif_init = Some(Arc::new(AtifInitRecord {
                timestamp_ms: next_snap.host_ctx.logical_clock_ms,
                seed,
                init_config_json: Arc::from(cfg_json),
                init_response_json: Arc::from(exec.response_json.as_str()),
            }));
            env.atif_turns = Arc::clone(&self.empty_atif_turns);
        } else {
            env.atif_init = None;
            env.atif_turns = Arc::clone(&self.empty_atif_turns);
        }
        Ok(StepOutcome {
            env_id,
            status: exec.status,
            response_json: exec.response_json,
            prune_branch: exec.prune_branch,
            fuel_consumed: exec.fuel_consumed,
            memory_bytes: exec.memory_bytes,
            latency_us: t0.elapsed().as_micros() as u64,
            trap_kind: exec.trap_kind,
            rolled_back: false,
            state_hash_hex,
            memory_hash_hex: opt_hex_hash(next_snap.raw_memory_hash.get()),
        })
    }

    pub fn step(
        &self,
        env_id: u64,
        action_json: &str,
        fuel_budget: Option<u64>,
        epoch_deadline_ms: Option<u64>,
    ) -> Result<StepOutcome> {
        self.exec_step(env_id, action_json, false, fuel_budget, epoch_deadline_ms)
    }

    pub fn step_transactional(
        &self,
        env_id: u64,
        action_json: &str,
        fuel_budget: Option<u64>,
        epoch_deadline_ms: Option<u64>,
    ) -> Result<StepOutcome> {
        self.exec_step(env_id, action_json, true, fuel_budget, epoch_deadline_ms)
    }

    pub fn step_batch<S: AsRef<str> + Sync>(
        &self,
        env_ids: &[u64],
        actions: &[S],
        transactional: bool,
        fuel_budget: Option<u64>,
        epoch_deadline_ms: Option<u64>,
    ) -> Result<Vec<StepOutcome>> {
        self.step_batch_impl(
            env_ids,
            &actions,
            transactional,
            fuel_budget,
            epoch_deadline_ms,
        )
    }

    pub fn step_batch_same_action(
        &self,
        env_ids: &[u64],
        action_json: &str,
        transactional: bool,
        fuel_budget: Option<u64>,
        epoch_deadline_ms: Option<u64>,
    ) -> Result<Vec<StepOutcome>> {
        Self::validate_exec_budgets(fuel_budget, epoch_deadline_ms)?;
        if env_ids.is_empty() {
            return Ok(Vec::new());
        }
        let same = SameAction {
            action: action_json,
            encoded: self.config.codec.encode_json_str(action_json),
            count: env_ids.len(),
        };
        self.step_batch_impl(
            env_ids,
            &same,
            transactional,
            fuel_budget,
            epoch_deadline_ms,
        )
    }

    fn step_batch_impl<A: BatchActions>(
        &self,
        env_ids: &[u64],
        actions: &A,
        transactional: bool,
        fuel_budget: Option<u64>,
        epoch_deadline_ms: Option<u64>,
    ) -> Result<Vec<StepOutcome>> {
        Self::validate_exec_budgets(fuel_budget, epoch_deadline_ms)?;
        if env_ids.len() != actions.len() {
            return Err(SongBoxError::InvalidArgument(
                "env_ids and actions lengths must match".into(),
            ));
        }
        if env_ids.is_empty() {
            return Ok(Vec::new());
        }
        self.telemetry.record_batch();
        let record_traj = self.telemetry.record_trajectories_enabled();
        let threads = self.rayon_pool.current_num_threads();
        let n = env_ids.len();
        let par_thresh = par_step_threshold(threads);
        let sticky_thresh = self.workers.slots.len() * 2;
        let triples: Vec<(StepOutcome, bool, Option<TrajectoryRecord>)> =
            if n < par_thresh || threads <= 1 {
                let mut out = Vec::with_capacity(n);
                for (i, &env_id) in env_ids.iter().enumerate() {
                    out.push(self.exec_step_inner(
                        env_id,
                        actions.get(i),
                        actions.pre_encoded(),
                        transactional,
                        fuel_budget,
                        epoch_deadline_ms,
                        false,
                        record_traj,
                    )?);
                }
                out
            } else if n <= sticky_thresh {
                let min_len = (n / (threads * 4)).max(2);
                self.rayon_pool.install(|| {
                    (0..n)
                        .into_par_iter()
                        .with_min_len(min_len)
                        .map(|i| {
                            self.exec_step_inner(
                                env_ids[i],
                                actions.get(i),
                                actions.pre_encoded(),
                                transactional,
                                fuel_budget,
                                epoch_deadline_ms,
                                false,
                                record_traj,
                            )
                        })
                        .collect::<Result<Vec<_>>>()
                })?
            } else {
                // Chunk-sticky worker leasing: each Rayon chunk holds one HotWorker slot across
                // its slice of rotating envs to eliminate per-step CAS/Mutex churn and keep L1d hot.
                let fuel = fuel_budget.unwrap_or(self.config.default_fuel_budget);
                let epoch_ms = epoch_deadline_ms.unwrap_or(self.config.default_epoch_deadline_ms);
                let eager = self.config.eager_state_hash;
                let chunk_len = (n / (threads * 4)).clamp(8, 256);
                let chunks: Vec<Vec<(StepOutcome, bool, Option<TrajectoryRecord>)>> = self
                    .rayon_pool
                    .install(|| {
                        env_ids
                            .par_chunks(chunk_len)
                            .enumerate()
                            .map(|(chunk_idx, slice)| {
                                let base = chunk_idx * chunk_len;
                                let lease = self.workers.acquire(0);
                                let mut w = lease.worker();
                                let mut local = Vec::with_capacity(slice.len());
                                for (off, &env_id) in slice.iter().enumerate() {
                                    local.push(self.exec_step_on_worker(
                                        &mut w,
                                        env_id,
                                        actions.get(base + off),
                                        actions.pre_encoded(),
                                        transactional,
                                        fuel,
                                        epoch_ms,
                                        eager,
                                        false,
                                        record_traj,
                                    )?);
                                }
                                Ok(local)
                            })
                            .collect::<Result<Vec<_>>>()
                    })?;
                let mut out = Vec::with_capacity(n);
                for chunk in chunks {
                    out.extend(chunk);
                }
                out
            };

        if record_traj {
            let mut hits = 0u64;
            let mut misses = 0u64;
            let mut records = Vec::with_capacity(triples.len());
            let mut outcomes = Vec::with_capacity(triples.len());
            for (o, worker_hit, rec_opt) in triples {
                if worker_hit {
                    hits += 1;
                } else {
                    misses += 1;
                }
                if let Some(rec) = rec_opt {
                    records.push(rec);
                }
                outcomes.push(o);
            }
            self.telemetry
                .record_batch_trajectories(records, hits, misses);
            Ok(outcomes)
        } else {
            let mut fuel = 0u64;
            let mut max_mem = 0u64;
            let mut traps = 0u64;
            let mut pruned = 0u64;
            let mut rollbacks = 0u64;
            let mut hits = 0u64;
            let mut misses = 0u64;
            for (o, worker_hit, _) in &triples {
                fuel += o.fuel_consumed;
                max_mem = max_mem.max(o.memory_bytes as u64);
                if o.trap_kind.is_some() {
                    traps += 1;
                }
                if o.prune_branch {
                    pruned += 1;
                }
                if o.rolled_back {
                    rollbacks += 1;
                }
                if *worker_hit {
                    hits += 1;
                } else {
                    misses += 1;
                }
            }
            self.telemetry.record_batch_all(
                triples.len() as u64,
                fuel,
                max_mem,
                traps,
                pruned,
                rollbacks,
                hits,
                misses,
            );
            Ok(triples.into_iter().map(|(o, _, _)| o).collect())
        }
    }

    fn exec_step(
        &self,
        env_id: u64,
        action_json: &str,
        transactional: bool,
        fuel_budget: Option<u64>,
        epoch_deadline_ms: Option<u64>,
    ) -> Result<StepOutcome> {
        let (out, _, _) = self.exec_step_inner(
            env_id,
            action_json,
            None,
            transactional,
            fuel_budget,
            epoch_deadline_ms,
            true,
            false,
        )?;
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_step_inner(
        &self,
        env_id: u64,
        action_json: &str,
        pre_encoded: Option<&[u8]>,
        transactional: bool,
        fuel_budget: Option<u64>,
        epoch_deadline_ms: Option<u64>,
        inline_telemetry: bool,
        collect_traj: bool,
    ) -> Result<(StepOutcome, bool, Option<TrajectoryRecord>)> {
        Self::validate_exec_budgets(fuel_budget, epoch_deadline_ms)?;
        let fuel = fuel_budget.unwrap_or(self.config.default_fuel_budget);
        let epoch_ms = epoch_deadline_ms.unwrap_or(self.config.default_epoch_deadline_ms);
        let eager = self.config.eager_state_hash;
        let lease = self.workers.acquire(env_id);
        let mut w = lease.worker();
        self.exec_step_on_worker(
            &mut w,
            env_id,
            action_json,
            pre_encoded,
            transactional,
            fuel,
            epoch_ms,
            eager,
            inline_telemetry,
            collect_traj,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_step_on_worker(
        &self,
        w: &mut HotWorker,
        env_id: u64,
        action_json: &str,
        pre_encoded: Option<&[u8]>,
        transactional: bool,
        fuel: u64,
        epoch_ms: u64,
        eager: bool,
        inline_telemetry: bool,
        collect_traj: bool,
    ) -> Result<(StepOutcome, bool, Option<TrajectoryRecord>)> {
        let t0 = Instant::now();
        let env_arc = self.get_env_arc(env_id)?;
        // Lock hierarchy: strictly WorkerLease -> env_arc. Holding `env` across the step
        // serializes concurrent/duplicate env_ids while keeping `Arc::get_mut` unshared reuse intact.
        let mut env = env_arc.lock();
        let prev_gen = env.generation;
        let prev_step_idx = env.step_idx;
        let want_traj = collect_traj || (inline_telemetry && self.telemetry.record_trajectories_enabled());
        let prev_clock_ms = if want_traj {
            env.state.host_ctx.logical_clock_ms
        } else {
            0
        };
        let mut prev_hash_hex = if want_traj {
            opt_hex_hash(env.state.canonical_state_hash.get())
        } else {
            String::new()
        };

        let worker_hit = w.pinned_env_id == Some(env_id) && w.pinned_generation == prev_gen;
        if worker_hit {
            if inline_telemetry {
                self.telemetry.record_worker_hit();
            }
        } else {
            if inline_telemetry {
                self.telemetry.record_worker_miss();
            }
            w.restore_triplet(env_id, prev_gen, &env.state)?;
        }
        if want_traj && eager && prev_hash_hex.is_empty() {
            prev_hash_hex = self.ensure_eager_hashes(w, env_id, prev_gen, &env.state).0;
        }

        self.sync_worker_stubs(w);

        let mut exec = w.call_step_with_encoded(action_json, pre_encoded, fuel, epoch_ms)?;
        let should_rollback = transactional && (exec.trap_kind.is_some() || exec.status == 3);

        let (rolled_back, next_hash_hex, mem_hash_hex) = if should_rollback {
            // Microsecond atomic rollback to pre-step TripletSnapshot (Memory + Globals + HostCtx/Outbox).
            w.restore_triplet(env_id, prev_gen, &env.state)?;
            let (h, mh) = if eager {
                self.ensure_eager_hashes(w, env_id, prev_gen, &env.state)
            } else {
                (
                    opt_hex_hash(env.state.canonical_state_hash.get()),
                    opt_hex_hash(env.state.raw_memory_hash.get()),
                )
            };
            (true, h, mh)
        } else if exec.trap_kind.is_some() {
            // Even non-transactional traps keep pool healthy by invalidating pin and preserving prev state.
            w.invalidate_pin();
            let (h, mh) = if eager {
                self.ensure_eager_hashes(w, env_id, prev_gen, &env.state)
            } else {
                (
                    opt_hex_hash(env.state.canonical_state_hash.get()),
                    opt_hex_hash(env.state.raw_memory_hash.get()),
                )
            };
            (true, h, mh)
        } else {
            let prev_backup = if eager {
                Some(Arc::clone(&env.state))
            } else {
                None
            };
            w.update_or_capture_clean_triplet(&mut env.state, None, eager);
            let next_gen = prev_gen.wrapping_add(1);
            env.generation = next_gen;
            env.step_idx = prev_step_idx + 1;
            w.pinned_env_id = Some(env_id);
            w.pinned_generation = next_gen;
            if eager {
                match w.try_compute_canonical_hash_and_repin(env_id, next_gen, &env.state) {
                    Ok(Some(h)) => {
                        let _ = env.state.canonical_state_hash.set(h);
                        let mh = opt_hex_hash(env.state.raw_memory_hash.get());
                        (false, hex_hash(&h), mh)
                    }
                    Ok(None) => (
                        false,
                        String::new(),
                        opt_hex_hash(env.state.raw_memory_hash.get()),
                    ),
                    Err(err) => {
                        let trap_kind = crate::worker::classify_trap(&err);
                        exec.status = 3;
                        exec.response_json = format!(
                            r#"{{"ok":false,"err":"TRAP","trap":"{trap_kind}","detail":{}}}"#,
                            serde_json::to_string(&err.to_string())
                                .unwrap_or_else(|_| "\"trap\"".into())
                        );
                        exec.prune_branch = false;
                        exec.trap_kind = Some(trap_kind);
                        env.state = prev_backup.unwrap();
                        env.generation = prev_gen;
                        env.step_idx = prev_step_idx;
                        if transactional {
                            w.restore_triplet(env_id, prev_gen, &env.state)?;
                        } else {
                            w.invalidate_pin();
                        }
                        let (h, mh) = self.ensure_eager_hashes(w, env_id, prev_gen, &env.state);
                        (true, h, mh)
                    }
                }
            } else {
                let h = opt_hex_hash(env.state.canonical_state_hash.get());
                let mh = opt_hex_hash(env.state.raw_memory_hash.get());
                (false, h, mh)
            }
        };
        let turn_ts_ms = if want_traj {
            if rolled_back {
                prev_clock_ms.saturating_add(self.config.clock_step_delta_ms)
            } else {
                env.state.host_ctx.logical_clock_ms
            }
        } else {
            0
        };
        let latency_us = t0.elapsed().as_micros() as u64;
        if !rolled_back {
            env.last_eval = None;
        }
        if want_traj {
            let max_rec = self.config.max_trajectory_records;
            if max_rec > 0 {
                let turns_mut = Arc::make_mut(&mut env.atif_turns);
                if turns_mut.len() >= max_rec {
                    turns_mut.pop_front();
                }
                turns_mut.push_back(Arc::new(AtifTurnRecord {
                    step_idx: prev_step_idx + 1,
                    timestamp_ms: turn_ts_ms,
                    action_json: action_json.to_string(),
                    response_json: exec.response_json.clone(),
                    status: exec.status,
                    fuel_consumed: exec.fuel_consumed,
                    memory_bytes: exec.memory_bytes,
                    latency_us,
                    trap_kind: exec.trap_kind.clone(),
                    rolled_back,
                    prune_branch: exec.prune_branch,
                    prev_state_hash: prev_hash_hex.clone(),
                    next_state_hash: next_hash_hex.clone(),
                }));
            }
        }
        drop(env);

        let collected_rec = if collect_traj {
            Some(TrajectoryRecord {
                env_id,
                step_idx: prev_step_idx + 1,
                action_name: extract_action_name(action_json),
                status: exec.status,
                fuel_consumed: exec.fuel_consumed,
                memory_bytes: exec.memory_bytes,
                latency_us,
                trap_kind: exec.trap_kind.clone(),
                rolled_back,
                prune_branch: exec.prune_branch,
                prev_state_hash: prev_hash_hex,
                next_state_hash: next_hash_hex.clone(),
            })
        } else {
            if inline_telemetry {
                if want_traj {
                    let action_name = extract_action_name(action_json);
                    self.telemetry.record_step(TrajectoryRecord {
                        env_id,
                        step_idx: prev_step_idx + 1,
                        action_name,
                        status: exec.status,
                        fuel_consumed: exec.fuel_consumed,
                        memory_bytes: exec.memory_bytes,
                        latency_us,
                        trap_kind: exec.trap_kind.clone(),
                        rolled_back,
                        prune_branch: exec.prune_branch,
                        prev_state_hash: prev_hash_hex,
                        next_state_hash: next_hash_hex.clone(),
                    });
                } else {
                    self.telemetry.record_step_counters(
                        exec.fuel_consumed,
                        exec.memory_bytes,
                        exec.trap_kind.is_some(),
                        exec.prune_branch,
                        rolled_back,
                    );
                    self.telemetry.record_batch_summary(
                        1,
                        exec.fuel_consumed,
                        u64::from(exec.trap_kind.is_some()),
                        u64::from(exec.prune_branch),
                    );
                }
            }
            None
        };

        Ok((
            StepOutcome {
                env_id,
                status: exec.status,
                response_json: exec.response_json,
                prune_branch: exec.prune_branch,
                fuel_consumed: exec.fuel_consumed,
                memory_bytes: exec.memory_bytes,
                latency_us,
                trap_kind: exec.trap_kind,
                rolled_back,
                state_hash_hex: next_hash_hex,
                memory_hash_hex: mem_hash_hex,
            },
            worker_hit,
            collected_rec,
        ))
    }

    pub fn snapshot(&self, env_id: u64) -> Result<u64> {
        let env_arc = self.get_env_arc(env_id)?;
        let record_traj = self.telemetry.record_trajectories_enabled();
        let entry = {
            let env = env_arc.lock();
            SnapshotRecord {
                state: Arc::clone(&env.state),
                step_idx: env.step_idx,
                atif_init: if record_traj {
                    env.atif_init.clone()
                } else {
                    None
                },
                atif_turns: if record_traj {
                    Arc::clone(&env.atif_turns)
                } else {
                    Arc::clone(&self.empty_atif_turns)
                },
            }
        };
        let snap_id = self.next_snap_id.fetch_add(1, Ordering::Relaxed);
        self.snap_shard(snap_id).write().insert(snap_id, entry);
        self.telemetry.record_snapshot();
        Ok(snap_id)
    }

    pub fn fork(&self, snapshot_id: u64, branch_seed_offset: Option<u64>) -> Result<u64> {
        let ids = self.fork_n(snapshot_id, 1, branch_seed_offset)?;
        Ok(ids[0])
    }

    pub fn fork_n(
        &self,
        snapshot_id: u64,
        count: usize,
        branch_seed_offset: Option<u64>,
    ) -> Result<Vec<u64>> {
        let snap_rec = self.get_snap_entry(snapshot_id)?;
        let base_snap = snap_rec.state;
        let snap_step_idx = snap_rec.step_idx;
        let base_atif_init = snap_rec.atif_init;
        let base_atif_turns = snap_rec.atif_turns;
        let record_traj = self.telemetry.record_trajectories_enabled();
        if count == 0 {
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity(count);
        let base_id = self.next_env_id.fetch_add(count as u64, Ordering::Relaxed);
        if count == 1 {
            let env_id = base_id;
            let snap = match branch_seed_offset {
                Some(offset) => {
                    let mut host_ctx = base_snap.host_ctx.clone();
                    host_ctx.reseed_branch(offset);
                    let next = base_snap.clone_with_host_ctx(host_ctx);
                    if let Some(h) = base_snap.canonical_state_hash.get() {
                        let _ = next.canonical_state_hash.set(*h);
                    }
                    if self.config.eager_state_hash {
                        let _ = next.raw_memory_hash.set(TripletSnapshot::compute_raw_memory_hash(
                            &next.memory,
                            &next.globals,
                            &next.host_ctx,
                        ));
                    }
                    Arc::new(next)
                }
                None => Arc::clone(&base_snap), // O(1) zero-copy Arc CoW fork!
            };
            self.env_shard(env_id).write().insert(
                env_id,
                Arc::new(Mutex::new(EnvRecord {
                    state: snap,
                    generation: 1,
                    step_idx: snap_step_idx,
                    atif_init: if record_traj { base_atif_init } else { None },
                    atif_turns: if record_traj {
                        base_atif_turns
                    } else {
                        Arc::clone(&self.empty_atif_turns)
                    },
                    last_eval: None,
                    parent_snapshot_id: Some(snapshot_id),
                })),
            );
            out.push(env_id);
        } else {
            let mut buckets: [Vec<(u64, Arc<Mutex<EnvRecord>>)>; ENV_SHARDS] =
                std::array::from_fn(|_| Vec::new());
            for i in 0..count {
                let env_id = base_id.wrapping_add(i as u64);
                let snap = match branch_seed_offset {
                    Some(offset) => {
                        let mut host_ctx = base_snap.host_ctx.clone();
                        host_ctx.reseed_branch(offset.wrapping_add(i as u64));
                        let next = base_snap.clone_with_host_ctx(host_ctx);
                        if let Some(h) = base_snap.canonical_state_hash.get() {
                            let _ = next.canonical_state_hash.set(*h);
                        }
                        if self.config.eager_state_hash {
                            let _ = next.raw_memory_hash.set(
                                TripletSnapshot::compute_raw_memory_hash(
                                    &next.memory,
                                    &next.globals,
                                    &next.host_ctx,
                                ),
                            );
                        }
                        Arc::new(next)
                    }
                    None => Arc::clone(&base_snap), // O(1) zero-copy Arc CoW fork!
                };
                let shard_idx = (env_id as usize) & (ENV_SHARDS - 1);
                buckets[shard_idx].push((
                    env_id,
                    Arc::new(Mutex::new(EnvRecord {
                        state: snap,
                        generation: 1,
                        step_idx: snap_step_idx,
                        atif_init: if record_traj {
                            base_atif_init.clone()
                        } else {
                            None
                        },
                        atif_turns: if record_traj {
                            Arc::clone(&base_atif_turns)
                        } else {
                            Arc::clone(&self.empty_atif_turns)
                        },
                        last_eval: None,
                        parent_snapshot_id: Some(snapshot_id),
                    })),
                ));
                out.push(env_id);
            }
            for (shard_idx, items) in buckets.into_iter().enumerate() {
                if !items.is_empty() {
                    let mut shard = self.envs[shard_idx].write();
                    shard.reserve(items.len());
                    for (id, rec) in items {
                        shard.insert(id, rec);
                    }
                }
            }
        }
        self.telemetry.record_fork(count as u64);
        Ok(out)
    }

    pub fn rollback(&self, env_id: u64, snapshot_id: u64) -> Result<()> {
        let snap_rec = self.get_snap_entry(snapshot_id)?;
        let env_arc = self.get_env_arc(env_id)?;
        let mut env = env_arc.lock();
        env.state = snap_rec.state;
        env.step_idx = snap_rec.step_idx;
        env.generation = env.generation.wrapping_add(1);
        env.last_eval = None;
        env.parent_snapshot_id = Some(snapshot_id);
        if self.telemetry.record_trajectories_enabled() {
            env.atif_init = snap_rec.atif_init;
            env.atif_turns = snap_rec.atif_turns;
        }
        self.telemetry.record_rollback();
        Ok(())
    }

    pub fn state_hash(&self, env_id: u64) -> Result<[u8; 32]> {
        let env_arc = self.get_env_arc(env_id)?;
        let (snap, gen) = {
            let env = env_arc.lock();
            (Arc::clone(&env.state), env.generation)
        };
        if let Some(h) = snap.canonical_state_hash.get() {
            return Ok(*h);
        }
        let hash = {
            let lease = self.workers.acquire(env_id);
            let mut w = lease.worker();
            if w.pinned_env_id == Some(env_id) && w.pinned_generation == gen {
                self.telemetry.record_worker_hit();
            } else {
                self.telemetry.record_worker_miss();
                w.restore_triplet(env_id, gen, &snap)?;
            }
            self.sync_worker_stubs(&mut w);
            match w.try_compute_canonical_hash_and_repin(env_id, gen, &snap) {
                Ok(Some(h)) => h,
                Ok(None) => {
                    return Err(SongBoxError::ProtocolError(
                        "guest_canonical_state returned invalid MMIO output".into(),
                    ));
                }
                Err(e) => {
                    return Err(SongBoxError::ProtocolError(format!(
                        "guest_canonical_state trapped: {e}"
                    )));
                }
            }
        };
        let _ = snap.canonical_state_hash.set(hash);
        Ok(hash)
    }

    #[inline]
    pub fn try_cached_state_hash_hex(&self, env_id: u64) -> Result<Option<String>> {
        let env_arc = self.get_env_arc(env_id)?;
        let opt = env_arc.lock().state.canonical_state_hash.get().copied();
        Ok(opt.as_ref().map(hex_hash))
    }

    pub fn state_hash_hex(&self, env_id: u64) -> Result<String> {
        Ok(hex_hash(&self.state_hash(env_id)?))
    }

    pub fn state_hash_batch(&self, env_ids: &[u64]) -> Result<Vec<String>> {
        let mut out = Vec::with_capacity(env_ids.len());
        let mut first_miss = None;
        for (i, &id) in env_ids.iter().enumerate() {
            if let Some(hex) = self.try_cached_state_hash_hex(id)? {
                out.push(hex);
            } else {
                first_miss = Some(i);
                break;
            }
        }
        if let Some(idx) = first_miss {
            let rest = &env_ids[idx..];
            let threads = self.rayon_pool.current_num_threads();
            let par_thresh = par_step_threshold(threads);
            let sticky_thresh = self.workers.slots.len() * 2;
            if rest.len() < par_thresh || threads <= 1 {
                for &id in rest {
                    out.push(self.state_hash_hex(id)?);
                }
            } else if rest.len() <= sticky_thresh {
                let min_len = (rest.len() / (threads * 4)).max(2);
                let computed: Vec<String> = self
                    .rayon_pool
                    .install(|| {
                        rest.par_iter()
                            .with_min_len(min_len)
                            .map(|&id| self.state_hash_hex(id))
                            .collect::<Result<Vec<String>>>()
                    })?;
                out.extend(computed);
            } else {
                let chunk_len = (rest.len() / (threads * 4)).clamp(8, 256);
                let chunks: Vec<(Vec<String>, u64, u64)> = self.rayon_pool.install(|| {
                    rest.par_chunks(chunk_len)
                        .map(|slice| {
                            let lease = self.workers.acquire(0);
                            let mut w = lease.worker();
                            let mut local = Vec::with_capacity(slice.len());
                            let mut local_hits = 0u64;
                            let mut local_misses = 0u64;
                            for &id in slice {
                                let env_arc = match self.get_env_arc(id) {
                                    Ok(a) => a,
                                    Err(e) => {
                                        self.telemetry
                                            .record_worker_hits_misses(local_hits, local_misses);
                                        return Err(e);
                                    }
                                };
                                let (snap, gen) = {
                                    let env = env_arc.lock();
                                    (Arc::clone(&env.state), env.generation)
                                };
                                if let Some(h) = snap.canonical_state_hash.get() {
                                    local.push(hex_hash(h));
                                    continue;
                                }
                                let hash = if w.pinned_env_id == Some(id)
                                    && w.pinned_generation == gen
                                {
                                    self.sync_worker_stubs(&mut w);
                                    local_hits += 1;
                                    match w.try_compute_canonical_hash_and_repin(id, gen, &snap) {
                                        Ok(Some(h)) => h,
                                        Ok(None) => {
                                            self.telemetry.record_worker_hits_misses(
                                                local_hits,
                                                local_misses,
                                            );
                                            return Err(SongBoxError::ProtocolError(
                                                "guest_canonical_state returned invalid MMIO output"
                                                    .into(),
                                            ));
                                        }
                                        Err(e) => {
                                            self.telemetry.record_worker_hits_misses(
                                                local_hits,
                                                local_misses,
                                            );
                                            return Err(SongBoxError::ProtocolError(format!(
                                                "guest_canonical_state trapped: {e}"
                                            )));
                                        }
                                    }
                                } else {
                                    local_misses += 1;
                                    if let Err(e) = w.restore_triplet(id, gen, &snap) {
                                        self.telemetry
                                            .record_worker_hits_misses(local_hits, local_misses);
                                        return Err(e);
                                    }
                                    self.sync_worker_stubs(&mut w);
                                    match w.try_compute_canonical_hash_for(&snap) {
                                        Ok(Some(h)) => h,
                                        Ok(None) => {
                                            self.telemetry.record_worker_hits_misses(
                                                local_hits,
                                                local_misses,
                                            );
                                            return Err(SongBoxError::ProtocolError(
                                                "guest_canonical_state returned invalid MMIO output"
                                                    .into(),
                                            ));
                                        }
                                        Err(e) => {
                                            self.telemetry.record_worker_hits_misses(
                                                local_hits,
                                                local_misses,
                                            );
                                            return Err(SongBoxError::ProtocolError(format!(
                                                "guest_canonical_state trapped: {e}"
                                            )));
                                        }
                                    }
                                };
                                let _ = snap.canonical_state_hash.set(hash);
                                local.push(hex_hash(&hash));
                            }
                            Ok((local, local_hits, local_misses))
                        })
                        .collect::<Result<Vec<_>>>()
                })?;
                let mut total_hits = 0u64;
                let mut total_misses = 0u64;
                for (chunk, hits, misses) in chunks {
                    total_hits += hits;
                    total_misses += misses;
                    out.extend(chunk);
                }
                self.telemetry
                    .record_worker_hits_misses(total_hits, total_misses);
            }
        }
        Ok(out)
    }

    pub fn memory_hash_hex(&self, env_id: u64) -> Result<String> {
        let env_arc = self.get_env_arc(env_id)?;
        let snap = Arc::clone(&env_arc.lock().state);
        let hash = *snap.raw_memory_hash.get_or_init(|| {
            TripletSnapshot::compute_raw_memory_hash(&snap.memory, &snap.globals, &snap.host_ctx)
        });
        Ok(hex_hash(&hash))
    }

    pub fn evaluate(&self, env_id: u64) -> Result<EvalOutcome> {
        let t0 = Instant::now();
        let env_arc = self.get_env_arc(env_id)?;
        let (snap, gen) = {
            let env = env_arc.lock();
            (Arc::clone(&env.state), env.generation)
        };
        let cached_hash = snap.canonical_state_hash.get().copied();
        let lease = self.workers.acquire(env_id);
        let mut w = lease.worker();
        if w.pinned_env_id == Some(env_id) && w.pinned_generation == gen {
            self.telemetry.record_worker_hit();
        } else {
            self.telemetry.record_worker_miss();
            w.restore_triplet(env_id, gen, &snap)?;
        }
        self.sync_worker_stubs(&mut w);
        let exec = w.call_verify_and_repin(
            env_id,
            gen,
            &snap,
            self.config.default_fuel_budget,
            self.config.default_epoch_deadline_ms,
            cached_hash.is_none(),
        )?;
        let state_hash_hex = if let Some(h) = cached_hash {
            hex_hash(&h)
        } else if let Some(h) = exec.canonical_state_hash {
            let _ = snap.canonical_state_hash.set(h);
            hex_hash(&h)
        } else {
            String::new()
        };
        drop(w);
        drop(lease);
        self.telemetry.record_verify();
        if exec.trap_kind.is_some() {
            self.telemetry.record_trap();
        }
        let (score, hard_gate_passed) =
            extract_eval_score_and_gate(&exec.response_json, exec.status);
        if self.telemetry.record_trajectories_enabled() {
            let mut env = env_arc.lock();
            if env.generation == gen {
                env.last_eval = Some(AtifEvalSummary {
                    status: exec.status,
                    score,
                    hard_gate_passed,
                    report_json: exec.response_json.clone(),
                    state_hash_hex: state_hash_hex.clone(),
                });
            }
        }
        Ok(EvalOutcome {
            env_id,
            status: exec.status,
            report_json: exec.response_json,
            fuel_consumed: exec.fuel_consumed,
            latency_us: t0.elapsed().as_micros() as u64,
            state_hash_hex,
            score,
            hard_gate_passed,
        })
    }

    pub fn evaluate_batch(&self, env_ids: &[u64]) -> Result<Vec<EvalOutcome>> {
        if env_ids.is_empty() {
            return Ok(Vec::new());
        }
        let threads = self.rayon_pool.current_num_threads();
        let par_thresh = par_step_threshold(threads);
        let sticky_thresh = self.workers.slots.len() * 2;
        if env_ids.len() < par_thresh || threads <= 1 {
            return env_ids.iter().map(|&id| self.evaluate(id)).collect();
        }
        if env_ids.len() <= sticky_thresh {
            let min_len = (env_ids.len() / (threads * 4)).max(2);
            let results: Vec<Result<EvalOutcome>> = self.rayon_pool.install(|| {
                env_ids
                    .par_iter()
                    .with_min_len(min_len)
                    .map(|&id| self.evaluate(id))
                    .collect()
            });
            return results.into_iter().collect();
        }
        let chunk_len = (env_ids.len() / (threads * 4)).clamp(8, 256);
        let chunks: Vec<(Vec<EvalOutcome>, u64, u64, u64)> = self.rayon_pool.install(|| {
            env_ids
                .par_chunks(chunk_len)
                .map(|slice| {
                    let lease = self.workers.acquire(0);
                    let mut w = lease.worker();
                    let mut local = Vec::with_capacity(slice.len());
                    let mut local_hits = 0u64;
                    let mut local_misses = 0u64;
                    let mut local_verifies = 0u64;
                    for &env_id in slice {
                        let t0 = Instant::now();
                        let env_arc = match self.get_env_arc(env_id) {
                            Ok(a) => a,
                            Err(e) => {
                                self.telemetry.record_verifies(
                                    local_verifies,
                                    local_hits,
                                    local_misses,
                                );
                                return Err(e);
                            }
                        };
                        let (snap, gen) = {
                            let env = env_arc.lock();
                            (Arc::clone(&env.state), env.generation)
                        };
                        let cached_hash = snap.canonical_state_hash.get().copied();
                        let exec_res = if w.pinned_env_id == Some(env_id)
                            && w.pinned_generation == gen
                        {
                            local_hits += 1;
                            self.sync_worker_stubs(&mut w);
                            w.call_verify_and_repin(
                                env_id,
                                gen,
                                &snap,
                                self.config.default_fuel_budget,
                                self.config.default_epoch_deadline_ms,
                                cached_hash.is_none(),
                            )
                        } else {
                            local_misses += 1;
                            if let Err(e) = w.restore_triplet(env_id, gen, &snap) {
                                self.telemetry.record_verifies(
                                    local_verifies,
                                    local_hits,
                                    local_misses,
                                );
                                return Err(e);
                            }
                            self.sync_worker_stubs(&mut w);
                            w.call_verify_for(
                                &snap,
                                self.config.default_fuel_budget,
                                self.config.default_epoch_deadline_ms,
                                cached_hash.is_none(),
                            )
                        };
                        let exec = match exec_res {
                            Ok(x) => x,
                            Err(e) => {
                                self.telemetry.record_verifies(
                                    local_verifies,
                                    local_hits,
                                    local_misses,
                                );
                                return Err(e);
                            }
                        };
                        let state_hash_hex = if let Some(h) = cached_hash {
                            hex_hash(&h)
                        } else if let Some(h) = exec.canonical_state_hash {
                            let _ = snap.canonical_state_hash.set(h);
                            hex_hash(&h)
                        } else {
                            String::new()
                        };
                        local_verifies += 1;
                        if exec.trap_kind.is_some() {
                            self.telemetry.record_trap();
                        }
                        let (score, hard_gate_passed) =
                            extract_eval_score_and_gate(&exec.response_json, exec.status);
                        if self.telemetry.record_trajectories_enabled() {
                            let mut env = env_arc.lock();
                            if env.generation == gen {
                                env.last_eval = Some(AtifEvalSummary {
                                    status: exec.status,
                                    score,
                                    hard_gate_passed,
                                    report_json: exec.response_json.clone(),
                                    state_hash_hex: state_hash_hex.clone(),
                                });
                            }
                        }
                        local.push(EvalOutcome {
                            env_id,
                            status: exec.status,
                            report_json: exec.response_json,
                            fuel_consumed: exec.fuel_consumed,
                            latency_us: t0.elapsed().as_micros() as u64,
                            state_hash_hex,
                            score,
                            hard_gate_passed,
                        });
                    }
                    Ok((local, local_verifies, local_hits, local_misses))
                })
                .collect::<Result<Vec<_>>>()
        })?;
        let mut out = Vec::with_capacity(env_ids.len());
        let mut total_verifies = 0u64;
        let mut total_hits = 0u64;
        let mut total_misses = 0u64;
        for (chunk, verifies, hits, misses) in chunks {
            total_verifies += verifies;
            total_hits += hits;
            total_misses += misses;
            out.extend(chunk);
        }
        self.telemetry
            .record_verifies(total_verifies, total_hits, total_misses);
        Ok(out)
    }

    pub fn read_memfs(&self, env_id: u64, path: &str) -> Result<Option<Vec<u8>>> {
        let env_arc = self.get_env_arc(env_id)?;
        let out = env_arc
            .lock()
            .state
            .host_ctx
            .fs_read(path)
            .map(|b| b.to_vec());
        Ok(out)
    }

    pub fn write_memfs(&self, env_id: u64, path: &str, data: &[u8]) -> Result<bool> {
        let env_arc = self.get_env_arc(env_id)?;
        if self.config.eager_state_hash {
            // Lock hierarchy: strictly WorkerLease -> env_arc.
            let lease = self.workers.acquire(env_id);
            let mut w = lease.worker();
            let mut env = env_arc.lock();
            let prev_gen = env.generation;
            let was_pinned = w.pinned_env_id == Some(env_id) && w.pinned_generation == prev_gen;
            let ok = if let Some(snap_mut) = Arc::get_mut(&mut env.state) {
                let ok = snap_mut.host_ctx.fs_write(path.to_string(), data.to_vec());
                if ok {
                    let _ = snap_mut.canonical_state_hash.take();
                    let _ = snap_mut.raw_memory_hash.take();
                }
                ok
            } else {
                let mut host_ctx = env.state.host_ctx.clone();
                let ok = host_ctx.fs_write(path.to_string(), data.to_vec());
                if ok {
                    env.state = Arc::new(env.state.clone_with_host_ctx(host_ctx));
                }
                ok
            };
            if ok {
                env.generation = prev_gen.wrapping_add(1);
                env.last_eval = None;
                if was_pinned {
                    w.sync_pinned_host_ctx(env.generation, &env.state.host_ctx);
                }
                let _ = self.ensure_eager_hashes(&mut w, env_id, env.generation, &env.state);
            }
            return Ok(ok);
        }
        let mut env = env_arc.lock();
        let ok = if let Some(snap_mut) = Arc::get_mut(&mut env.state) {
            let ok = snap_mut.host_ctx.fs_write(path.to_string(), data.to_vec());
            if ok {
                let _ = snap_mut.canonical_state_hash.take();
                let _ = snap_mut.raw_memory_hash.take();
            }
            ok
        } else {
            let mut host_ctx = env.state.host_ctx.clone();
            let ok = host_ctx.fs_write(path.to_string(), data.to_vec());
            if ok {
                env.state = Arc::new(env.state.clone_with_host_ctx(host_ctx));
            }
            ok
        };
        if ok {
            env.generation = env.generation.wrapping_add(1);
            env.last_eval = None;
        }
        Ok(ok)
    }

    pub fn drain_outbox(&self, env_id: u64) -> Result<Vec<OutboxEvent>> {
        let env_arc = self.get_env_arc(env_id)?;
        if env_arc.lock().state.host_ctx.outbox.is_empty() {
            return Ok(Vec::new());
        }
        if self.config.eager_state_hash {
            // Lock hierarchy: strictly WorkerLease -> env_arc.
            let lease = self.workers.acquire(env_id);
            let mut w = lease.worker();
            let mut env = env_arc.lock();
            if env.state.host_ctx.outbox.is_empty() {
                return Ok(Vec::new());
            }
            let prev_gen = env.generation;
            let was_pinned = w.pinned_env_id == Some(env_id) && w.pinned_generation == prev_gen;
            let events = if let Some(snap_mut) = Arc::get_mut(&mut env.state) {
                let ev = snap_mut.host_ctx.drain_outbox();
                let _ = snap_mut.canonical_state_hash.take();
                let _ = snap_mut.raw_memory_hash.take();
                ev
            } else {
                let mut host_ctx = env.state.host_ctx.clone();
                let ev = host_ctx.drain_outbox();
                env.state = Arc::new(env.state.clone_with_host_ctx(host_ctx));
                ev
            };
            env.generation = prev_gen.wrapping_add(1);
            env.last_eval = None;
            if was_pinned {
                w.sync_pinned_host_ctx(env.generation, &env.state.host_ctx);
            }
            let _ = self.ensure_eager_hashes(&mut w, env_id, env.generation, &env.state);
            return Ok(events);
        }
        let mut env = env_arc.lock();
        if env.state.host_ctx.outbox.is_empty() {
            return Ok(Vec::new());
        }
        let events = if let Some(snap_mut) = Arc::get_mut(&mut env.state) {
            let ev = snap_mut.host_ctx.drain_outbox();
            let _ = snap_mut.canonical_state_hash.take();
            let _ = snap_mut.raw_memory_hash.take();
            ev
        } else {
            let mut host_ctx = env.state.host_ctx.clone();
            let ev = host_ctx.drain_outbox();
            env.state = Arc::new(env.state.clone_with_host_ctx(host_ctx));
            ev
        };
        env.generation = env.generation.wrapping_add(1);
        env.last_eval = None;
        Ok(events)
    }

    pub fn snapshot_is_cow_tier(&self, snapshot_id: u64) -> Result<bool> {
        let snap = self.get_snap_arc(snapshot_id)?;
        Ok(snap.memory.is_cow_tier())
    }

    pub fn snapshot_stats(&self, snapshot_id: u64) -> Result<(usize, usize, usize, bool)> {
        let snap = self.get_snap_arc(snapshot_id)?;
        Ok((
            snap.memory.total_logical_bytes(),
            snap.memory.stored_bytes(),
            snap.memory.reused_pages(),
            snap.memory.is_cow_tier(),
        ))
    }

    pub fn telemetry_snapshot(&self) -> TelemetrySnapshot {
        self.telemetry.snapshot()
    }

    pub fn drain_trajectories(&self) -> Vec<TrajectoryRecord> {
        self.telemetry.drain_trajectories()
    }

    pub fn export_trajectories_jsonl(&self, path: impl AsRef<Path>) -> Result<usize> {
        Ok(self.telemetry.export_trajectories_jsonl(path)?)
    }

    /// Exports one environment's full episode history as a Harbor ATIF-v1.6 trajectory.
    pub fn atif_trajectory(
        &self,
        env_id: u64,
        opts: &AtifExportOptions,
    ) -> Result<AtifTrajectory> {
        let env_arc = self.get_env_arc(env_id)?;
        let (parent_snapshot_id, init, turns, last_eval, state_hash) = {
            let env = env_arc.lock();
            (
                env.parent_snapshot_id,
                env.atif_init.clone(),
                Arc::clone(&env.atif_turns),
                env.last_eval.clone(),
                env.state.canonical_state_hash.get().map(hex_hash),
            )
        };
        Ok(build_atif_trajectory(
            env_id,
            parent_snapshot_id,
            init.as_deref(),
            &turns,
            last_eval.as_ref(),
            state_hash.as_deref(),
            opts,
        ))
    }

    pub fn export_atif_json(&self, env_id: u64, opts: &AtifExportOptions) -> Result<String> {
        let traj = self.atif_trajectory(env_id, opts)?;
        serde_json::to_string(&traj).map_err(|e| SongBoxError::ProtocolError(e.to_string()))
    }

    pub fn export_atif_batch(
        &self,
        env_ids: &[u64],
        opts: &AtifExportOptions,
    ) -> Result<Vec<AtifTrajectory>> {
        let threads = self.rayon_pool.current_num_threads();
        if threads > 1 && env_ids.len() >= par_step_threshold(threads) {
            return self.rayon_pool.install(|| {
                env_ids
                    .par_iter()
                    .map(|&env_id| self.atif_trajectory(env_id, opts))
                    .collect::<Result<Vec<_>>>()
            });
        }
        let mut out = Vec::with_capacity(env_ids.len());
        for &env_id in env_ids {
            out.push(self.atif_trajectory(env_id, opts)?);
        }
        Ok(out)
    }

    pub fn write_atif_file(
        &self,
        env_id: u64,
        path: impl AsRef<Path>,
        opts: &AtifExportOptions,
    ) -> Result<usize> {
        let traj = self.atif_trajectory(env_id, opts)?;
        let step_count = traj.steps.len();
        let file = File::create(path)?;
        let mut writer = BufWriter::new(file);
        serde_json::to_writer_pretty(&mut writer, &traj)
            .map_err(|e| SongBoxError::ProtocolError(e.to_string()))?;
        writer.write_all(b"\n")?;
        writer.flush()?;
        Ok(step_count)
    }

    pub fn export_atif_jsonl(
        &self,
        env_ids: &[u64],
        path: impl AsRef<Path>,
        opts: &AtifExportOptions,
    ) -> Result<usize> {
        for &env_id in env_ids {
            if !self.env_exists(env_id) {
                return Err(SongBoxError::EnvNotFound(env_id));
            }
        }
        let file = File::create(path)?;
        let mut writer = BufWriter::new(file);
        let threads = self.rayon_pool.current_num_threads();
        if threads > 1 && env_ids.len() >= par_step_threshold(threads) {
            for batch in env_ids.chunks(256) {
                let lines: Vec<Vec<u8>> = self.rayon_pool.install(|| {
                    batch
                        .par_iter()
                        .map(|&env_id| {
                            let traj = self.atif_trajectory(env_id, opts)?;
                            let mut line = serde_json::to_vec(&traj)
                                .map_err(|e| SongBoxError::ProtocolError(e.to_string()))?;
                            line.push(b'\n');
                            Ok(line)
                        })
                        .collect::<Result<Vec<_>>>()
                })?;
                for line in lines {
                    writer.write_all(&line)?;
                }
            }
        } else {
            for &env_id in env_ids {
                let traj = self.atif_trajectory(env_id, opts)?;
                serde_json::to_writer(&mut writer, &traj)
                    .map_err(|e| SongBoxError::ProtocolError(e.to_string()))?;
                writer.write_all(b"\n")?;
            }
        }
        writer.flush()?;
        Ok(env_ids.len())
    }

    pub fn pool_metrics(&self) -> PoolMetrics {
        let mut live_envs = 0usize;
        for shard in self.envs.iter() {
            live_envs += shard.read().len();
        }
        let mut stored_snapshots = 0usize;
        let mut stored_bytes = 0usize;
        let mut cow_count = 0usize;
        for shard in self.snapshots.iter() {
            let snaps = shard.read();
            stored_snapshots += snaps.len();
            for s in snaps.values() {
                stored_bytes += s.state.memory.stored_bytes();
                if s.state.memory.is_cow_tier() {
                    cow_count += 1;
                }
            }
        }
        PoolMetrics {
            live_envs,
            stored_snapshots,
            worker_slots: self.workers.slots.len(),
            wasm_bytes_len: self.artifact.wasm_bytes_len,
            cwasm_bytes_len: self.artifact.cwasm_bytes_len,
            cwasm_cache_hit: self.artifact.cache_hit,
            exported_mut_globals: self.artifact.exported_mut_globals.len(),
            snapshot_stored_bytes_total: stored_bytes,
            cow_snapshots_count: cow_count,
            telemetry: self.telemetry.snapshot(),
        }
    }

    pub fn load_skill_package(
        &self,
        skill_dir: impl AsRef<Path>,
    ) -> Result<Arc<crate::mcp_bridge::SkillPackage>> {
        let key = skill_dir.as_ref().to_path_buf();
        let meta = fs::metadata(key.join("SKILL.md"))?;
        let mtime = meta.modified().ok();
        let len = meta.len();
        if let Some((cached_mtime, cached_len, pkg)) = self.skill_cache.read().get(&key) {
            if *cached_mtime == mtime && *cached_len == len {
                return Ok(Arc::clone(pkg));
            }
        }
        let loaded = Arc::new(crate::mcp_bridge::SkillPackage::load_from_dir(&key)?);
        self.skill_cache
            .write()
            .insert(key, (mtime, len, Arc::clone(&loaded)));
        Ok(loaded)
    }

    pub fn handle_mcp_rpc(
        &self,
        skill_dir: impl AsRef<Path>,
        env_id: u64,
        request_json: &str,
        fuel_budget: Option<u64>,
    ) -> Result<String> {
        self.handle_mcp_rpc_with_options(skill_dir, env_id, request_json, fuel_budget, None)
    }

    pub fn handle_mcp_rpc_with_options(
        &self,
        skill_dir: impl AsRef<Path>,
        env_id: u64,
        request_json: &str,
        fuel_budget: Option<u64>,
        epoch_deadline_ms: Option<u64>,
    ) -> Result<String> {
        let pkg = self.load_skill_package(skill_dir)?;
        Ok(pkg.handle_mcp_rpc_with_options(
            self,
            env_id,
            request_json,
            fuel_budget,
            epoch_deadline_ms,
        ))
    }

    pub fn remove_env(&self, env_id: u64) -> bool {
        let removed = self.env_shard(env_id).write().remove(&env_id).is_some();
        if removed {
            self.workers.clear_pinned_if(|id| id == env_id);
        }
        removed
    }

    pub fn remove_envs(&self, env_ids: &[u64]) -> usize {
        if env_ids.len() <= 2 {
            let mut removed = 0usize;
            for &id in env_ids {
                if self.remove_env(id) {
                    removed += 1;
                }
            }
            return removed;
        }
        let mut buckets: [Vec<u64>; ENV_SHARDS] = std::array::from_fn(|_| Vec::new());
        for &id in env_ids {
            let shard_idx = (id as usize) & (ENV_SHARDS - 1);
            buckets[shard_idx].push(id);
        }
        let mut removed = 0usize;
        for (shard_idx, ids) in buckets.into_iter().enumerate() {
            if !ids.is_empty() {
                let mut shard = self.envs[shard_idx].write();
                for id in ids {
                    if shard.remove(&id).is_some() {
                        removed += 1;
                    }
                }
            }
        }
        if removed > 0 {
            self.workers.clear_pinned_if(|id| !self.env_exists(id));
        }
        removed
    }

    pub fn export_snapshot(&self, snapshot_id: u64) -> Result<Vec<u8>> {
        let snap = self.get_snap_arc(snapshot_id)?;
        Ok(snap.to_sparse_bytes())
    }

    pub fn import_snapshot(&self, blob: &[u8]) -> Result<u64> {
        let (stubs, stubs_ver) = self.current_stubs_versioned();
        let mut snap = TripletSnapshot::from_sparse_bytes(blob, stubs, Arc::clone(&self.policy))?;
        snap.host_ctx.http_stubs_version = stubs_ver;
        if snap.memory.total_logical_bytes() > self.config.max_memory_bytes {
            return Err(SongBoxError::ProtocolError(format!(
                "snapshot memory {} exceeds pool max_memory_bytes {}",
                snap.memory.total_logical_bytes(),
                self.config.max_memory_bytes
            )));
        }
        if let Some(ExternType::Memory(mem_ty)) = self._module.get_export("memory") {
            let snap_pages = (snap.memory.total_logical_bytes() / WASM_PAGE_SIZE) as u64;
            if snap_pages < mem_ty.minimum() {
                return Err(SongBoxError::ProtocolError(format!(
                    "snapshot memory pages ({snap_pages}) below module minimum ({})",
                    mem_ty.minimum()
                )));
            }
            if let Some(max_pages) = mem_ty.maximum() {
                if snap_pages > max_pages {
                    return Err(SongBoxError::ProtocolError(format!(
                        "snapshot memory pages ({snap_pages}) exceed module maximum ({max_pages})"
                    )));
                }
            }
        }
        if snap.globals.len() != self.artifact.exported_mut_globals.len() {
            return Err(SongBoxError::ProtocolError(format!(
                "snapshot global count {} does not match module global count {}",
                snap.globals.len(),
                self.artifact.exported_mut_globals.len()
            )));
        }
        for (name, gv) in self
            .artifact
            .exported_mut_globals
            .iter()
            .zip(snap.globals.iter())
        {
            if let Some(ExternType::Global(gt)) = self._module.get_export(name) {
                let type_ok = matches!(
                    (gt.content(), gv),
                    (ValType::I32, GlobalValue::I32(_))
                        | (ValType::I64, GlobalValue::I64(_))
                        | (ValType::F32, GlobalValue::F32(_))
                        | (ValType::F64, GlobalValue::F64(_))
                        | (ValType::V128, GlobalValue::V128(_))
                );
                if !type_ok {
                    return Err(SongBoxError::ProtocolError(format!(
                        "snapshot global '{name}' type mismatch: expected {:?}, got {:?}",
                        gt.content(),
                        gv
                    )));
                }
            }
        }
        if self.config.eager_state_hash {
            let _ = snap.raw_memory_hash.set(TripletSnapshot::compute_raw_memory_hash(
                &snap.memory,
                &snap.globals,
                &snap.host_ctx,
            ));
            let lease = self.workers.acquire(0);
            let mut w = lease.worker();
            w.restore_triplet(0, 0, &snap)?;
            self.sync_worker_stubs(&mut w);
            match w.try_compute_canonical_hash_for(&snap) {
                Ok(Some(h)) => {
                    let _ = snap.canonical_state_hash.set(h);
                }
                Ok(None) => {
                    return Err(SongBoxError::ProtocolError(
                        "guest_canonical_state returned invalid MMIO output during import_snapshot"
                            .into(),
                    ));
                }
                Err(e) => {
                    return Err(SongBoxError::ProtocolError(format!(
                        "guest_canonical_state trapped during import_snapshot: {e}"
                    )));
                }
            }
        }
        let inferred_step_idx = if snap.host_ctx.clock_step_delta_ms > 0
            && snap.host_ctx.logical_clock_ms >= self.config.base_clock_ms
        {
            (snap.host_ctx.logical_clock_ms - self.config.base_clock_ms)
                / snap.host_ctx.clock_step_delta_ms
        } else {
            0
        };
        let snap_id = self.next_snap_id.fetch_add(1, Ordering::Relaxed);
        self.snap_shard(snap_id).write().insert(
            snap_id,
            SnapshotRecord {
                state: Arc::new(snap),
                step_idx: inferred_step_idx,
                atif_init: None,
                atif_turns: Arc::clone(&self.empty_atif_turns),
            },
        );
        self.telemetry.record_snapshot();
        Ok(snap_id)
    }

    pub fn remove_snapshot(&self, snapshot_id: u64) -> bool {
        self.snap_shard(snapshot_id)
            .write()
            .remove(&snapshot_id)
            .is_some()
    }

    #[inline]
    fn env_exists(&self, env_id: u64) -> bool {
        self.env_shard(env_id).read().contains_key(&env_id)
    }

    #[inline]
    fn env_shard(&self, env_id: u64) -> &RwLock<HashMap<u64, Arc<Mutex<EnvRecord>>>> {
        &self.envs[(env_id as usize) & (ENV_SHARDS - 1)]
    }

    #[inline]
    fn snap_shard(&self, snap_id: u64) -> &RwLock<HashMap<u64, SnapshotRecord>> {
        &self.snapshots[(snap_id as usize) & (SNAP_SHARDS - 1)]
    }

    fn get_env_arc(&self, env_id: u64) -> Result<Arc<Mutex<EnvRecord>>> {
        self.env_shard(env_id)
            .read()
            .get(&env_id)
            .cloned()
            .ok_or(SongBoxError::EnvNotFound(env_id))
    }

    fn get_snap_entry(&self, snap_id: u64) -> Result<SnapshotRecord> {
        self.snap_shard(snap_id)
            .read()
            .get(&snap_id)
            .cloned()
            .ok_or(SongBoxError::SnapshotNotFound(snap_id))
    }

    fn get_snap_arc(&self, snap_id: u64) -> Result<Arc<TripletSnapshot>> {
        self.get_snap_entry(snap_id).map(|rec| rec.state)
    }
}

#[inline]
fn hex_hash(bytes: &[u8; 32]) -> String {
    const HEX_LUT: &[u8; 16] = b"0123456789abcdef";
    let mut out = [0u8; 64];
    for (i, &b) in bytes.iter().enumerate() {
        out[i * 2] = HEX_LUT[(b >> 4) as usize];
        out[i * 2 + 1] = HEX_LUT[(b & 0x0F) as usize];
    }
    // SAFETY: `HEX_LUT` contains exclusively ASCII hex digits.
    unsafe { String::from_utf8_unchecked(out.to_vec()) }
}

#[inline]
fn opt_hex_hash(opt: Option<&[u8; 32]>) -> String {
    match opt {
        Some(h) => hex_hash(h),
        None => String::new(),
    }
}

#[inline]
fn is_json_value_delim(bytes: &[u8], pos: usize) -> bool {
    pos >= bytes.len() || bytes[pos].is_ascii_whitespace() || matches!(bytes[pos], b',' | b'}')
}

fn extract_eval_score_and_gate(report_json: &str, status: i32) -> (f64, bool) {
    let fallback_gate = status == 0;
    let fallback_score = if fallback_gate { 1.0 } else { 0.0 };
    let bytes = report_json.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b'{' {
        return (fallback_score, fallback_gate);
    }

    let mut depth = 0usize;
    let mut in_str = false;
    let mut escape = false;
    let mut str_start = 0usize;
    let mut str_is_top_key = false;
    let mut str_had_escape = false;
    let mut expect_key = false;
    let mut last_top_key: Option<&str> = None;
    let mut expect_value = false;
    let mut score_opt: Option<f64> = None;
    let mut gate_opt: Option<bool> = None;

    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if escape {
                escape = false;
            } else if b == b'\\' {
                escape = true;
                str_had_escape = true;
            } else if b == b'"' {
                in_str = false;
                if str_is_top_key {
                    if str_had_escape {
                        if let Ok(val) = serde_json::from_str::<serde_json::Value>(report_json) {
                            let s = val
                                .get("score")
                                .and_then(|v| v.as_f64())
                                .filter(|v| v.is_finite())
                                .unwrap_or(fallback_score);
                            let g = val
                                .get("hard_gate_passed")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(fallback_gate);
                            return (s, g);
                        }
                        return (fallback_score, fallback_gate);
                    }
                    last_top_key = std::str::from_utf8(&bytes[str_start..i]).ok();
                }
                str_is_top_key = false;
            }
            i += 1;
            continue;
        }
        if depth == 1 && expect_value && !b.is_ascii_whitespace() {
            if let Some(key) = last_top_key.take() {
                if key == "hard_gate_passed" {
                    if bytes[i..].starts_with(b"true") && is_json_value_delim(bytes, i + 4) {
                        gate_opt = Some(true);
                        i += 4;
                        expect_value = false;
                        continue;
                    } else if bytes[i..].starts_with(b"false") && is_json_value_delim(bytes, i + 5) {
                        gate_opt = Some(false);
                        i += 5;
                        expect_value = false;
                        continue;
                    }
                } else if key == "score" {
                    let start = i;
                    while i < bytes.len()
                        && matches!(
                            bytes[i],
                            b'0'..=b'9' | b'.' | b'-' | b'+' | b'e' | b'E'
                        )
                    {
                        i += 1;
                    }
                    if i > start {
                        if is_json_value_delim(bytes, i) {
                            if let Ok(num_str) = std::str::from_utf8(&bytes[start..i]) {
                                if let Ok(v) = num_str.parse::<f64>() {
                                    if v.is_finite() {
                                        score_opt = Some(v);
                                    }
                                }
                            }
                        }
                        expect_value = false;
                        continue;
                    }
                }
            }
            expect_value = false;
        }
        match b {
            b'"' => {
                in_str = true;
                str_start = i + 1;
                str_had_escape = false;
                if depth == 1 && expect_key {
                    str_is_top_key = true;
                    expect_key = false;
                } else {
                    str_is_top_key = false;
                }
            }
            b'{' => {
                depth += 1;
                if depth == 1 {
                    expect_key = true;
                    expect_value = false;
                    last_top_key = None;
                }
            }
            b'[' => {
                depth += 1;
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    break;
                }
            }
            b':' if depth == 1 && last_top_key.is_some() => {
                expect_value = true;
            }
            b',' if depth == 1 => {
                expect_value = false;
                expect_key = true;
                last_top_key = None;
            }
            _ => {}
        }
        i += 1;
    }

    (
        score_opt.unwrap_or(fallback_score),
        gate_opt.unwrap_or(fallback_gate),
    )
}

fn extract_action_name(action_json: &str) -> String {
    let bytes = action_json.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b'{' {
        return "unknown".to_string();
    }
    let mut depth = 0usize;
    let mut in_str = false;
    let mut escape = false;
    let mut str_start = 0usize;
    let mut str_had_escape = false;
    let mut expect_key = false;
    let mut str_is_top_key = false;
    let mut is_action_key = false;
    let mut expect_value = false;
    let mut reading_action_val = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if escape {
                escape = false;
            } else if b == b'\\' {
                escape = true;
                str_had_escape = true;
            } else if b == b'"' {
                in_str = false;
                if str_is_top_key {
                    if str_had_escape {
                        return serde_json::from_str::<serde_json::Value>(action_json)
                            .ok()
                            .and_then(|v| {
                                v.get("action")
                                    .and_then(|a| a.as_str())
                                    .map(ToOwned::to_owned)
                            })
                            .unwrap_or_else(|| "unknown".to_string());
                    }
                    is_action_key = &bytes[str_start..i] == b"action";
                    str_is_top_key = false;
                } else if reading_action_val {
                    if str_had_escape {
                        return serde_json::from_str::<serde_json::Value>(action_json)
                            .ok()
                            .and_then(|v| {
                                v.get("action")
                                    .and_then(|a| a.as_str())
                                    .map(ToOwned::to_owned)
                            })
                            .unwrap_or_else(|| "unknown".to_string());
                    }
                    return std::str::from_utf8(&bytes[str_start..i])
                        .map(ToOwned::to_owned)
                        .unwrap_or_else(|_| "unknown".to_string());
                }
            }
            i += 1;
            continue;
        }
        if depth == 1 && expect_value && !b.is_ascii_whitespace() {
            expect_value = false;
            if b == b'"' && is_action_key {
                in_str = true;
                str_start = i + 1;
                str_had_escape = false;
                reading_action_val = true;
                is_action_key = false;
                i += 1;
                continue;
            }
            is_action_key = false;
        }
        match b {
            b'"' => {
                in_str = true;
                str_start = i + 1;
                str_had_escape = false;
                if depth == 1 && expect_key {
                    str_is_top_key = true;
                    expect_key = false;
                } else {
                    str_is_top_key = false;
                }
            }
            b'{' => {
                depth += 1;
                if depth == 1 {
                    expect_key = true;
                    expect_value = false;
                }
            }
            b'[' => depth += 1,
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    break;
                }
            }
            b':' if depth == 1 && is_action_key => {
                expect_value = true;
            }
            b',' if depth == 1 => {
                expect_value = false;
                expect_key = true;
                is_action_key = false;
            }
            _ => {}
        }
        i += 1;
    }
    "unknown".to_string()
}
