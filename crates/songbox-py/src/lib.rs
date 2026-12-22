use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use songbox_core::{
    schema_to_mbti, AbiCodec, CapabilityPolicy, CodeModeEngine, PoolConfig, SandboxPool,
    SkillPackage, ToolContract,
};
use std::path::PathBuf;

fn py_err(e: impl ToString) -> PyErr {
    PyRuntimeError::new_err(e.to_string())
}

#[pyclass(name = "NativeSandboxPool")]
pub struct PySandboxPool {
    inner: SandboxPool,
}

#[pymethods]
impl PySandboxPool {
    #[new]
    #[pyo3(signature = (
        wasm_path,
        cache_dir = ".songbox_cache",
        num_workers = None,
        max_memory_bytes = 2097152,
        keep_resident_bytes = 262144,
        default_fuel_budget = 2000000,
        default_epoch_deadline_ms = 200,
        base_clock_ms = 1700000000000,
        clock_step_delta_ms = 1000,
        codec = "json",
        allow_clock = true,
        allow_rng = true,
        allow_memfs = true,
        allow_outbox = true,
        max_trajectory_records = 8192,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        wasm_path: &str,
        cache_dir: &str,
        num_workers: Option<usize>,
        max_memory_bytes: usize,
        keep_resident_bytes: usize,
        default_fuel_budget: u64,
        default_epoch_deadline_ms: u64,
        base_clock_ms: u64,
        clock_step_delta_ms: u64,
        codec: &str,
        allow_clock: bool,
        allow_rng: bool,
        allow_memfs: bool,
        allow_outbox: bool,
        max_trajectory_records: usize,
    ) -> PyResult<Self> {
        let mut cfg = PoolConfig::new(wasm_path);
        cfg.cache_dir = PathBuf::from(cache_dir);
        if let Some(w) = num_workers {
            cfg.num_workers = w.max(1);
        }
        cfg.max_memory_bytes = max_memory_bytes;
        cfg.keep_resident_bytes = keep_resident_bytes;
        cfg.default_fuel_budget = default_fuel_budget;
        cfg.default_epoch_deadline_ms = default_epoch_deadline_ms;
        cfg.base_clock_ms = base_clock_ms;
        cfg.clock_step_delta_ms = clock_step_delta_ms;
        cfg.codec = match codec {
            "msgpack" => AbiCodec::Msgpack,
            _ => AbiCodec::Json,
        };
        cfg.policy = CapabilityPolicy {
            allow_clock,
            allow_rng,
            allow_memfs,
            allowed_http_prefixes: vec!["/".to_string()],
            allow_outbox,
            max_memfs_bytes: 512 * 1024,
            max_outbox_entries: 128,
        };
        cfg.max_trajectory_records = max_trajectory_records;
        let pool = SandboxPool::new(cfg).map_err(py_err)?;
        Ok(Self { inner: pool })
    }

    #[pyo3(signature = (count, base_seed = 42, init_config_json = "{}"))]
    fn create_envs(
        &self,
        py: Python<'_>,
        count: usize,
        base_seed: u64,
        init_config_json: &str,
    ) -> PyResult<Vec<u64>> {
        let cfg = init_config_json.to_string();
        py.allow_threads(|| self.inner.create_envs(count, base_seed, &cfg))
            .map_err(py_err)
    }

    fn reset_batch(
        &self,
        py: Python<'_>,
        env_ids: Vec<u64>,
        seeds: Vec<u64>,
        config_jsons: Vec<String>,
    ) -> PyResult<String> {
        let res = py
            .allow_threads(|| self.inner.reset_batch(&env_ids, &seeds, &config_jsons))
            .map_err(py_err)?;
        serde_json::to_string(&res).map_err(py_err)
    }

    #[pyo3(signature = (env_id, action_json, fuel_budget = None, epoch_deadline_ms = None))]
    fn step(
        &self,
        py: Python<'_>,
        env_id: u64,
        action_json: &str,
        fuel_budget: Option<u64>,
        epoch_deadline_ms: Option<u64>,
    ) -> PyResult<String> {
        let act = action_json.to_string();
        let res = py
            .allow_threads(|| self.inner.step(env_id, &act, fuel_budget, epoch_deadline_ms))
            .map_err(py_err)?;
        serde_json::to_string(&res).map_err(py_err)
    }

    #[pyo3(signature = (env_id, action_json, fuel_budget = None, epoch_deadline_ms = None))]
    fn step_transactional(
        &self,
        py: Python<'_>,
        env_id: u64,
        action_json: &str,
        fuel_budget: Option<u64>,
        epoch_deadline_ms: Option<u64>,
    ) -> PyResult<String> {
        let act = action_json.to_string();
        let res = py
            .allow_threads(|| {
                self.inner
                    .step_transactional(env_id, &act, fuel_budget, epoch_deadline_ms)
            })
            .map_err(py_err)?;
        serde_json::to_string(&res).map_err(py_err)
    }

    #[pyo3(signature = (env_ids, actions, transactional = true, fuel_budget = None, epoch_deadline_ms = None))]
    fn step_batch(
        &self,
        py: Python<'_>,
        env_ids: Vec<u64>,
        actions: Vec<String>,
        transactional: bool,
        fuel_budget: Option<u64>,
        epoch_deadline_ms: Option<u64>,
    ) -> PyResult<String> {
        let res = py
            .allow_threads(|| {
                self.inner.step_batch(
                    &env_ids,
                    &actions,
                    transactional,
                    fuel_budget,
                    epoch_deadline_ms,
                )
            })
            .map_err(py_err)?;
        serde_json::to_string(&res).map_err(py_err)
    }

    fn snapshot(&self, env_id: u64) -> PyResult<u64> {
        self.inner.snapshot(env_id).map_err(py_err)
    }

    #[pyo3(signature = (snapshot_id, branch_seed_offset = None))]
    fn fork(&self, snapshot_id: u64, branch_seed_offset: Option<u64>) -> PyResult<u64> {
        self.inner
            .fork(snapshot_id, branch_seed_offset)
            .map_err(py_err)
    }

    #[pyo3(signature = (snapshot_id, count, branch_seed_offset = None))]
    fn fork_n(
        &self,
        py: Python<'_>,
        snapshot_id: u64,
        count: usize,
        branch_seed_offset: Option<u64>,
    ) -> PyResult<Vec<u64>> {
        py.allow_threads(|| self.inner.fork_n(snapshot_id, count, branch_seed_offset))
            .map_err(py_err)
    }

    fn rollback(&self, env_id: u64, snapshot_id: u64) -> PyResult<()> {
        self.inner.rollback(env_id, snapshot_id).map_err(py_err)
    }

    fn state_hash(&self, env_id: u64) -> PyResult<String> {
        self.inner.state_hash_hex(env_id).map_err(py_err)
    }

    fn memory_hash(&self, env_id: u64) -> PyResult<String> {
        self.inner.memory_hash_hex(env_id).map_err(py_err)
    }

    fn evaluate(&self, py: Python<'_>, env_id: u64) -> PyResult<String> {
        let out = py
            .allow_threads(|| self.inner.evaluate(env_id))
            .map_err(py_err)?;
        serde_json::to_string(&out).map_err(py_err)
    }

    fn evaluate_batch(&self, py: Python<'_>, env_ids: Vec<u64>) -> PyResult<String> {
        let out = py
            .allow_threads(|| self.inner.evaluate_batch(&env_ids))
            .map_err(py_err)?;
        serde_json::to_string(&out).map_err(py_err)
    }

    fn register_http_stub(&self, endpoint: &str, query_json: &str, response_json: &str) {
        self.inner
            .register_http_stub(endpoint, query_json, response_json);
    }

    fn read_memfs(&self, env_id: u64, path: &str) -> PyResult<Option<Vec<u8>>> {
        self.inner.read_memfs(env_id, path).map_err(py_err)
    }

    fn write_memfs(&self, env_id: u64, path: &str, data: Vec<u8>) -> PyResult<bool> {
        self.inner.write_memfs(env_id, path, &data).map_err(py_err)
    }

    fn drain_outbox(&self, env_id: u64) -> PyResult<String> {
        let events = self.inner.drain_outbox(env_id).map_err(py_err)?;
        serde_json::to_string(&events).map_err(py_err)
    }

    fn snapshot_stats(&self, snapshot_id: u64) -> PyResult<(usize, usize, usize, bool)> {
        self.inner.snapshot_stats(snapshot_id).map_err(py_err)
    }

    fn pool_metrics(&self) -> PyResult<String> {
        serde_json::to_string(&self.inner.pool_metrics()).map_err(py_err)
    }

    fn telemetry_snapshot(&self) -> PyResult<String> {
        serde_json::to_string(&self.inner.telemetry_snapshot()).map_err(py_err)
    }

    fn drain_trajectories(&self) -> PyResult<String> {
        serde_json::to_string(&self.inner.drain_trajectories()).map_err(py_err)
    }

    fn export_trajectories_jsonl(&self, path: &str) -> PyResult<usize> {
        self.inner.export_trajectories_jsonl(path).map_err(py_err)
    }

    fn remove_env(&self, env_id: u64) -> bool {
        self.inner.remove_env(env_id)
    }

    #[pyo3(signature = (skill_dir, env_id, request_json, fuel_budget = None))]
    fn handle_mcp_rpc(
        &self,
        py: Python<'_>,
        skill_dir: &str,
        env_id: u64,
        request_json: &str,
        fuel_budget: Option<u64>,
    ) -> PyResult<String> {
        let pkg = SkillPackage::load_from_dir(skill_dir).map_err(py_err)?;
        let req = request_json.to_string();
        Ok(py.allow_threads(|| pkg.handle_mcp_rpc(&self.inner, env_id, &req, fuel_budget)))
    }
}

#[pyclass(name = "NativeCodeModeEngine")]
pub struct PyCodeModeEngine {
    inner: CodeModeEngine,
}

#[pymethods]
impl PyCodeModeEngine {
    #[new]
    #[pyo3(signature = (workspace_dir, cache_dir = ".songbox_cache/codemode", moon_bin = "moon", moon_home = None))]
    fn new(
        workspace_dir: &str,
        cache_dir: &str,
        moon_bin: &str,
        moon_home: Option<&str>,
    ) -> PyResult<Self> {
        let engine = CodeModeEngine::new(
            workspace_dir,
            cache_dir,
            moon_bin,
            moon_home.map(PathBuf::from),
        )
        .map_err(py_err)?;
        Ok(Self { inner: engine })
    }

    #[staticmethod]
    fn schema_to_mbti(pkg_name: &str, tools_json: &str) -> PyResult<String> {
        let tools: Vec<ToolContract> = serde_json::from_str(tools_json).map_err(py_err)?;
        let gen = schema_to_mbti(pkg_name, &tools);
        serde_json::to_string(&gen).map_err(py_err)
    }

    fn register_symbols(&self, symbols: Vec<String>) {
        self.inner.register_symbols(symbols);
    }

    fn check_and_distill(&self, py: Python<'_>, script_src: &str) -> PyResult<String> {
        let src = script_src.to_string();
        let diag = py
            .allow_threads(|| self.inner.check_and_distill(&src))
            .map_err(py_err)?;
        serde_json::to_string(&diag).map_err(py_err)
    }

    #[pyo3(signature = (script_src, param = 0, fuel_budget = 2000000))]
    fn run_script_jit(
        &self,
        py: Python<'_>,
        script_src: &str,
        param: i32,
        fuel_budget: u64,
    ) -> PyResult<String> {
        let src = script_src.to_string();
        let out = py
            .allow_threads(|| self.inner.run_script_jit(&src, param, fuel_budget))
            .map_err(py_err)?;
        serde_json::to_string(&out).map_err(py_err)
    }

    fn cached_skill_count(&self) -> usize {
        self.inner.cached_skill_count()
    }
}

#[pyclass(name = "NativeSkillPackage")]
pub struct PySkillPackage {
    inner: SkillPackage,
}

#[pymethods]
impl PySkillPackage {
    #[staticmethod]
    fn from_dir(dir: &str) -> PyResult<Self> {
        let inner = SkillPackage::load_from_dir(dir).map_err(py_err)?;
        Ok(Self { inner })
    }

    fn to_openai_tools_json(&self) -> String {
        self.inner.to_openai_tools().to_string()
    }

    fn to_mcp_tools_json(&self) -> String {
        self.inner.to_mcp_tools().to_string()
    }

    fn metadata_json(&self) -> PyResult<String> {
        serde_json::to_string(&self.inner).map_err(py_err)
    }
}

#[pymodule]
fn _native(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PySandboxPool>()?;
    m.add_class::<PyCodeModeEngine>()?;
    m.add_class::<PySkillPackage>()?;
    Ok(())
}
