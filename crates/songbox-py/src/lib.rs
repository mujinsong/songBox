use pyo3::exceptions::{PyRuntimeError, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::{
    PyBool, PyByteArray, PyBytes, PyDict, PyFloat, PyInt, PyList, PyString, PyTuple,
};
use std::fmt::Write as _;
use songbox_core::{
    build_env_wasm_from_str, parse_yaml_or_json, schema_to_mbti, AbiCodec, AtifExportOptions,
    BuildEnvOptions, CapabilityPolicy, CodeModeEngine, EnvSpec, EvalOutcome, PoolConfig,
    SandboxPool, SkillPackage, StepOutcome, ToolContract,
};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, RwLock};

const MAX_FAST_JSON_DEPTH: usize = 32;

fn write_py_json_str(s: &str, out: &mut String) {
    if s.bytes().all(|b| b >= 0x20 && b != b'"' && b != b'\\') {
        out.push('"');
        out.push_str(s);
        out.push('"');
    } else {
        out.push_str(&serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string()));
    }
}

fn write_py_json_to_buf(
    obj: &Bound<'_, PyAny>,
    out: &mut String,
    depth: usize,
) -> PyResult<bool> {
    if depth > MAX_FAST_JSON_DEPTH {
        return Ok(false);
    }
    if obj.is_none() {
        out.push_str("null");
        return Ok(true);
    }
    if obj.is_instance_of::<PyBool>() {
        out.push_str(if obj.is_truthy()? { "true" } else { "false" });
        return Ok(true);
    }
    if obj.is_exact_instance_of::<PyInt>() {
        if let Ok(n) = obj.extract::<i64>() {
            let _ = write!(out, "{n}");
            return Ok(true);
        }
        if let Ok(n) = obj.extract::<u64>() {
            let _ = write!(out, "{n}");
            return Ok(true);
        }
        if let Ok(n) = obj.extract::<i128>() {
            let _ = write!(out, "{n}");
            return Ok(true);
        }
        return Ok(false);
    }
    if obj.is_exact_instance_of::<PyFloat>() {
        let f = obj.extract::<f64>()?;
        if !f.is_finite() {
            return Ok(false);
        }
        if let Some(num) = serde_json::Number::from_f64(f) {
            out.push_str(&num.to_string());
            return Ok(true);
        }
        return Ok(false);
    }
    if obj.is_exact_instance_of::<PyString>() {
        let s = obj.downcast::<PyString>()?.to_cow()?;
        write_py_json_str(s.as_ref(), out);
        return Ok(true);
    }
    if obj.is_exact_instance_of::<PyList>() {
        let list = obj.downcast::<PyList>()?;
        out.push('[');
        for (i, elem) in list.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            if !write_py_json_to_buf(&elem, out, depth + 1)? {
                return Ok(false);
            }
        }
        out.push(']');
        return Ok(true);
    }
    if obj.is_exact_instance_of::<PyTuple>() {
        let tup = obj.downcast::<PyTuple>()?;
        out.push('[');
        for (i, elem) in tup.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            if !write_py_json_to_buf(&elem, out, depth + 1)? {
                return Ok(false);
            }
        }
        out.push(']');
        return Ok(true);
    }
    if obj.is_exact_instance_of::<PyDict>() {
        let dict = obj.downcast::<PyDict>()?;
        out.push('{');
        for (i, (k, v)) in dict.iter().enumerate() {
            if !k.is_exact_instance_of::<PyString>() {
                return Ok(false);
            }
            if i > 0 {
                out.push(',');
            }
            let ks = k.downcast::<PyString>()?.to_cow()?;
            write_py_json_str(ks.as_ref(), out);
            out.push(':');
            if !write_py_json_to_buf(&v, out, depth + 1)? {
                return Ok(false);
            }
        }
        out.push('}');
        return Ok(true);
    }
    Ok(false)
}

fn encode_py_action_into<'py>(
    py: Python<'py>,
    item: &Bound<'_, PyAny>,
    out: &mut String,
    json_dumps: &mut Option<Bound<'py, PyAny>>,
    dumps_kw: &mut Option<Bound<'py, PyDict>>,
) -> PyResult<(usize, usize)> {
    let start = out.len();
    if item.is_exact_instance_of::<PyString>() {
        let s = item.downcast::<PyString>()?.to_cow()?;
        out.push_str(s.as_ref());
        return Ok((start, out.len()));
    }
    if write_py_json_to_buf(item, out, 0)? {
        return Ok((start, out.len()));
    }
    out.truncate(start);
    if json_dumps.is_none() {
        let json_mod = py.import("json")?;
        *json_dumps = Some(json_mod.getattr("dumps")?);
        let kw = PyDict::new(py);
        kw.set_item("separators", (",", ":"))?;
        *dumps_kw = Some(kw);
    }
    let dumped: String = json_dumps
        .as_ref()
        .unwrap()
        .call((item,), dumps_kw.as_ref())?
        .extract()?;
    out.push_str(&dumped);
    Ok((start, out.len()))
}

fn encode_single_py_action(py: Python<'_>, item: &Bound<'_, PyAny>) -> PyResult<String> {
    let mut buf = String::with_capacity(64);
    let mut json_dumps = None;
    let mut dumps_kw = None;
    let _ = encode_py_action_into(py, item, &mut buf, &mut json_dumps, &mut dumps_kw)?;
    Ok(buf)
}

fn py_err(e: impl ToString) -> PyErr {
    PyRuntimeError::new_err(e.to_string())
}

fn lazy_parse_json(py: Python<'_>, slot: &OnceLock<Py<PyAny>>, raw: &str) -> PyResult<Py<PyAny>> {
    if let Some(obj) = slot.get() {
        return Ok(obj.clone_ref(py));
    }
    let json_mod = py.import("json")?;
    let val = match json_mod.call_method1("loads", (raw,)) {
        Ok(v) => v.unbind(),
        Err(_) => {
            let d = PyDict::new(py);
            d.set_item("raw", raw)?;
            d.into_any().unbind()
        }
    };
    let _ = slot.set(val.clone_ref(py));
    Ok(val)
}

#[pyclass(name = "StepOutcome")]
pub struct PyStepOutcome {
    #[pyo3(get)]
    pub env_id: u64,
    #[pyo3(get)]
    pub status: i32,
    #[pyo3(get)]
    pub response_json: String,
    #[pyo3(get)]
    pub prune_branch: bool,
    #[pyo3(get)]
    pub fuel_consumed: u64,
    #[pyo3(get)]
    pub memory_bytes: usize,
    #[pyo3(get)]
    pub latency_us: u64,
    #[pyo3(get)]
    pub trap_kind: Option<String>,
    #[pyo3(get)]
    pub rolled_back: bool,
    #[pyo3(get)]
    pub state_hash_hex: String,
    #[pyo3(get)]
    pub memory_hash_hex: String,
    parsed_response: OnceLock<Py<PyAny>>,
}

impl From<StepOutcome> for PyStepOutcome {
    fn from(o: StepOutcome) -> Self {
        Self {
            env_id: o.env_id,
            status: o.status,
            response_json: o.response_json,
            prune_branch: o.prune_branch,
            fuel_consumed: o.fuel_consumed,
            memory_bytes: o.memory_bytes,
            latency_us: o.latency_us,
            trap_kind: o.trap_kind,
            rolled_back: o.rolled_back,
            state_hash_hex: o.state_hash_hex,
            memory_hash_hex: o.memory_hash_hex,
            parsed_response: OnceLock::new(),
        }
    }
}

#[pymethods]
impl PyStepOutcome {
    #[getter]
    fn response(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        lazy_parse_json(py, &self.parsed_response, &self.response_json)
    }

    fn __repr__(&self) -> String {
        format!(
            "StepOutcome(env_id={}, status={}, fuel={}, mem={}B, latency={}us, rolled_back={})",
            self.env_id, self.status, self.fuel_consumed, self.memory_bytes, self.latency_us, self.rolled_back
        )
    }
}

#[pyclass(name = "EvalOutcome")]
pub struct PyEvalOutcome {
    #[pyo3(get)]
    pub env_id: u64,
    #[pyo3(get)]
    pub status: i32,
    #[pyo3(get)]
    pub report_json: String,
    #[pyo3(get)]
    pub fuel_consumed: u64,
    #[pyo3(get)]
    pub latency_us: u64,
    #[pyo3(get)]
    pub state_hash_hex: String,
    #[pyo3(get)]
    pub score: f64,
    #[pyo3(get)]
    pub hard_gate_passed: bool,
    parsed_report: OnceLock<Py<PyAny>>,
}

impl From<EvalOutcome> for PyEvalOutcome {
    fn from(o: EvalOutcome) -> Self {
        Self {
            env_id: o.env_id,
            status: o.status,
            report_json: o.report_json,
            fuel_consumed: o.fuel_consumed,
            latency_us: o.latency_us,
            state_hash_hex: o.state_hash_hex,
            score: o.score,
            hard_gate_passed: o.hard_gate_passed,
            parsed_report: OnceLock::new(),
        }
    }
}

#[pymethods]
impl PyEvalOutcome {
    #[getter]
    fn report(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        lazy_parse_json(py, &self.parsed_report, &self.report_json)
    }

    fn __repr__(&self) -> String {
        format!(
            "EvalOutcome(env_id={}, status={}, fuel={}, latency={}us)",
            self.env_id, self.status, self.fuel_consumed, self.latency_us
        )
    }
}

#[pyclass(name = "NativeSandboxPool")]
pub struct PySandboxPool {
    inner: RwLock<Option<Arc<SandboxPool>>>,
}

impl PySandboxPool {
    #[inline]
    fn pool(&self) -> PyResult<Arc<SandboxPool>> {
        self.inner
            .read()
            .map_err(|_| PyRuntimeError::new_err("SandboxPool lock poisoned"))?
            .as_ref()
            .map(Arc::clone)
            .ok_or_else(|| PyRuntimeError::new_err("SandboxPool is closed"))
    }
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
        allow_http = true,
        allow_outbox = true,
        max_trajectory_records = 8192,
        eager_state_hash = false,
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
        allow_http: bool,
        allow_outbox: bool,
        max_trajectory_records: usize,
        eager_state_hash: bool,
    ) -> PyResult<Self> {
        let mut cfg = PoolConfig::new(wasm_path);
        cfg.cache_dir = PathBuf::from(cache_dir);
        if let Some(w) = num_workers {
            cfg.num_workers = w;
        }
        cfg.max_memory_bytes = max_memory_bytes;
        cfg.keep_resident_bytes = keep_resident_bytes;
        cfg.default_fuel_budget = default_fuel_budget;
        cfg.default_epoch_deadline_ms = default_epoch_deadline_ms;
        cfg.base_clock_ms = base_clock_ms;
        cfg.clock_step_delta_ms = clock_step_delta_ms;
        cfg.codec = AbiCodec::from_name(codec).map_err(py_err)?;
        cfg.policy = CapabilityPolicy {
            allow_clock,
            allow_rng,
            allow_memfs,
            allowed_http_prefixes: if allow_http {
                vec!["/".to_string()]
            } else {
                Vec::new()
            },
            allow_outbox,
            max_memfs_bytes: if allow_memfs { 512 * 1024 } else { 0 },
            max_outbox_entries: if allow_outbox { 128 } else { 0 },
        };
        cfg.max_trajectory_records = max_trajectory_records;
        cfg.eager_state_hash = eager_state_hash;
        let pool = SandboxPool::new(cfg).map_err(py_err)?;
        Ok(Self {
            inner: RwLock::new(Some(Arc::new(pool))),
        })
    }

    #[getter]
    fn closed(&self) -> bool {
        self.inner.read().map(|g| g.is_none()).unwrap_or(true)
    }

    fn close(&self, py: Python<'_>) {
        let taken = self.inner.write().ok().and_then(|mut g| g.take());
        if let Some(arc) = taken {
            py.allow_threads(move || drop(arc));
        }
    }

    #[pyo3(signature = (count, base_seed = 42, init_config_json = None))]
    fn create_envs(
        &self,
        py: Python<'_>,
        count: usize,
        base_seed: u64,
        init_config_json: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Vec<u64>> {
        let pool = self.pool()?;
        let cfg = match init_config_json {
            None => "{}".to_string(),
            Some(c) if c.is_none() => "{}".to_string(),
            Some(c) => encode_single_py_action(py, c)?,
        };
        py.allow_threads(|| pool.create_envs(count, base_seed, &cfg))
            .map_err(py_err)
    }

    fn reset_batch(
        &self,
        py: Python<'_>,
        env_ids: Vec<u64>,
        seeds: Vec<u64>,
        config_jsons: &Bound<'_, PyAny>,
    ) -> PyResult<Vec<PyStepOutcome>> {
        if config_jsons.is_instance_of::<PyString>()
            || config_jsons.is_instance_of::<PyBytes>()
            || config_jsons.is_instance_of::<PyByteArray>()
            || config_jsons.is_instance_of::<PyDict>()
        {
            return Err(PyTypeError::new_err(
                "config_jsons must be a sequence of config dicts or JSON strings, not a bare str/bytes/dict",
            ));
        }
        let cap = if let Ok(py_list) = config_jsons.downcast::<PyList>() {
            py_list.len()
        } else if let Ok(py_tuple) = config_jsons.downcast::<PyTuple>() {
            py_tuple.len()
        } else {
            0
        };
        let mut encoded: Vec<String> = Vec::with_capacity(cap);
        let mut last_obj: Option<Py<PyAny>> = None;
        let mut last_encoded: Option<String> = None;
        let mut push_cfg = |item: Bound<'_, PyAny>| -> PyResult<()> {
            if let Some(ref prev) = last_obj {
                if item.as_ptr() == prev.as_ptr() {
                    encoded.push(last_encoded.as_ref().unwrap().clone());
                    return Ok(());
                }
            }
            let s = encode_single_py_action(py, &item)?;
            last_obj = Some(item.unbind());
            last_encoded = Some(s.clone());
            encoded.push(s);
            Ok(())
        };
        if let Ok(py_list) = config_jsons.downcast::<PyList>() {
            for item in py_list.iter() {
                push_cfg(item)?;
            }
        } else if let Ok(py_tuple) = config_jsons.downcast::<PyTuple>() {
            for item in py_tuple.iter() {
                push_cfg(item)?;
            }
        } else {
            for item in config_jsons.try_iter()? {
                push_cfg(item?)?;
            }
        }
        let pool = self.pool()?;
        let res = py
            .allow_threads(|| pool.reset_batch(&env_ids, &seeds, &encoded))
            .map_err(py_err)?;
        Ok(res.into_iter().map(PyStepOutcome::from).collect())
    }

    #[pyo3(signature = (env_id, action, fuel_budget = None, epoch_deadline_ms = None))]
    fn step(
        &self,
        py: Python<'_>,
        env_id: u64,
        action: &Bound<'_, PyAny>,
        fuel_budget: Option<u64>,
        epoch_deadline_ms: Option<u64>,
    ) -> PyResult<PyStepOutcome> {
        let pool = self.pool()?;
        let act = encode_single_py_action(py, action)?;
        let res = py
            .allow_threads(|| pool.step(env_id, &act, fuel_budget, epoch_deadline_ms))
            .map_err(py_err)?;
        Ok(PyStepOutcome::from(res))
    }

    #[pyo3(signature = (env_id, action, fuel_budget = None, epoch_deadline_ms = None))]
    fn step_transactional(
        &self,
        py: Python<'_>,
        env_id: u64,
        action: &Bound<'_, PyAny>,
        fuel_budget: Option<u64>,
        epoch_deadline_ms: Option<u64>,
    ) -> PyResult<PyStepOutcome> {
        let pool = self.pool()?;
        let act = encode_single_py_action(py, action)?;
        let res = py
            .allow_threads(|| {
                pool.step_transactional(env_id, &act, fuel_budget, epoch_deadline_ms)
            })
            .map_err(py_err)?;
        Ok(PyStepOutcome::from(res))
    }

    #[pyo3(signature = (env_ids, actions, transactional = true, fuel_budget = None, epoch_deadline_ms = None))]
    fn step_batch(
        &self,
        py: Python<'_>,
        env_ids: Vec<u64>,
        actions: &Bound<'_, PyAny>,
        transactional: bool,
        fuel_budget: Option<u64>,
        epoch_deadline_ms: Option<u64>,
    ) -> PyResult<Vec<PyStepOutcome>> {
        if actions.is_instance_of::<PyString>()
            || actions.is_instance_of::<PyBytes>()
            || actions.is_instance_of::<PyByteArray>()
            || actions.is_instance_of::<PyDict>()
        {
            return Err(PyTypeError::new_err(
                "actions must be a sequence of action dicts or JSON strings, not a bare str/bytes/dict",
            ));
        }
        // Fast path for homogeneous `[act] * N` / `(act,) * N` broadcasts (str or dict):
        // scan pointer identity only and serialize once without per-element arena copies.
        let homogeneous_first: Option<Bound<'_, PyAny>> = if let Ok(py_list) =
            actions.downcast::<PyList>()
        {
            let len = py_list.len();
            if len > 0 {
                let first = py_list.get_item(0)?;
                let first_ptr = first.as_ptr();
                if py_list.iter().skip(1).all(|item| item.as_ptr() == first_ptr) {
                    if len != env_ids.len() {
                        return Err(py_err("env_ids and actions lengths must match"));
                    }
                    Some(first)
                } else {
                    None
                }
            } else {
                None
            }
        } else if let Ok(py_tuple) = actions.downcast::<PyTuple>() {
            let len = py_tuple.len();
            if len > 0 {
                let first = py_tuple.get_item(0)?;
                let first_ptr = first.as_ptr();
                if py_tuple
                    .iter()
                    .skip(1)
                    .all(|item| item.as_ptr() == first_ptr)
                {
                    if len != env_ids.len() {
                        return Err(py_err("env_ids and actions lengths must match"));
                    }
                    Some(first)
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };

        if let Some(first) = homogeneous_first {
            let single_act = encode_single_py_action(py, &first)?;
            let pool = self.pool()?;
            let res = py
                .allow_threads(|| {
                    pool.step_batch_same_action(
                        &env_ids,
                        &single_act,
                        transactional,
                        fuel_budget,
                        epoch_deadline_ms,
                    )
                })
                .map_err(py_err)?;
            return Ok(res.into_iter().map(PyStepOutcome::from).collect());
        }

        // Pack all distinct action strings into one contiguous arena buffer to eliminate
        // per-element `Arc<str>` allocations and atomic refcount traffic on large batches.
        // Hold strong `Py<PyAny>` references in a 4-slot ring buffer so alternating
        // shared strings/dicts skip redundant serialization without pymalloc pointer ABA.
        let mut arena = String::with_capacity(env_ids.len().min(64) * 64);
        let mut spans: Vec<(usize, usize)> = Vec::with_capacity(env_ids.len());
        let mut memo: [Option<(Py<PyAny>, (usize, usize))>; 4] = [None, None, None, None];
        let mut memo_cursor = 0usize;
        let mut json_dumps: Option<Bound<'_, PyAny>> = None;
        let mut dumps_kw: Option<Bound<'_, PyDict>> = None;

        let mut push_item = |item: Bound<'_, PyAny>, allow_dict_memo: bool| -> PyResult<()> {
            let is_exact_str = item.is_exact_instance_of::<PyString>();
            let is_memo_dict = allow_dict_memo && item.is_exact_instance_of::<PyDict>();
            if is_exact_str || is_memo_dict {
                let ptr = item.as_ptr();
                for entry in memo.iter().flatten() {
                    if entry.0.as_ptr() == ptr {
                        spans.push(entry.1);
                        return Ok(());
                    }
                }
            }
            if is_exact_str {
                let py_str = item.downcast::<PyString>()?;
                let s = py_str.to_cow()?;
                let start = arena.len();
                arena.push_str(s.as_ref());
                let span = (start, arena.len());
                memo[memo_cursor] = Some((item.unbind(), span));
                memo_cursor = (memo_cursor + 1) & 3;
                spans.push(span);
            } else if is_memo_dict {
                let start = arena.len();
                if write_py_json_to_buf(&item, &mut arena, 0)? {
                    let span = (start, arena.len());
                    memo[memo_cursor] = Some((item.unbind(), span));
                    memo_cursor = (memo_cursor + 1) & 3;
                    spans.push(span);
                } else {
                    arena.truncate(start);
                    let span = encode_py_action_into(
                        py,
                        &item,
                        &mut arena,
                        &mut json_dumps,
                        &mut dumps_kw,
                    )?;
                    spans.push(span);
                }
            } else {
                let span = encode_py_action_into(
                    py,
                    &item,
                    &mut arena,
                    &mut json_dumps,
                    &mut dumps_kw,
                )?;
                spans.push(span);
            }
            Ok(())
        };

        if let Ok(py_list) = actions.downcast::<PyList>() {
            if py_list.len() != env_ids.len() {
                return Err(py_err("env_ids and actions lengths must match"));
            }
            for item in py_list.iter() {
                push_item(item, true)?;
            }
        } else if let Ok(py_tuple) = actions.downcast::<PyTuple>() {
            if py_tuple.len() != env_ids.len() {
                return Err(py_err("env_ids and actions lengths must match"));
            }
            for item in py_tuple.iter() {
                push_item(item, true)?;
            }
        } else {
            let mut seen = 0usize;
            for item in actions.try_iter()? {
                if seen >= env_ids.len() {
                    return Err(py_err("env_ids and actions lengths must match"));
                }
                push_item(item?, false)?;
                seen += 1;
            }
            if seen != env_ids.len() {
                return Err(py_err("env_ids and actions lengths must match"));
            }
        }

        let pool = self.pool()?;
        let all_equal = if spans.len() > 1 {
            let first_slice = &arena[spans[0].0..spans[0].1];
            spans[1..].iter().all(|&(s, e)| &arena[s..e] == first_slice)
        } else {
            false
        };
        let res = if all_equal {
            let first_slice = &arena[spans[0].0..spans[0].1];
            py.allow_threads(|| {
                pool.step_batch_same_action(
                    &env_ids,
                    first_slice,
                    transactional,
                    fuel_budget,
                    epoch_deadline_ms,
                )
            })
            .map_err(py_err)?
        } else {
            let act_refs: Vec<&str> = spans.iter().map(|&(s, e)| &arena[s..e]).collect();
            py.allow_threads(|| {
                pool.step_batch(
                    &env_ids,
                    &act_refs,
                    transactional,
                    fuel_budget,
                    epoch_deadline_ms,
                )
            })
            .map_err(py_err)?
        };
        Ok(res.into_iter().map(PyStepOutcome::from).collect())
    }

    #[pyo3(signature = (env_ids, action, transactional = true, fuel_budget = None, epoch_deadline_ms = None))]
    fn step_batch_same_action(
        &self,
        py: Python<'_>,
        env_ids: Vec<u64>,
        action: &Bound<'_, PyAny>,
        transactional: bool,
        fuel_budget: Option<u64>,
        epoch_deadline_ms: Option<u64>,
    ) -> PyResult<Vec<PyStepOutcome>> {
        let pool = self.pool()?;
        let act = encode_single_py_action(py, action)?;
        let res = py
            .allow_threads(|| {
                pool.step_batch_same_action(
                    &env_ids,
                    &act,
                    transactional,
                    fuel_budget,
                    epoch_deadline_ms,
                )
            })
            .map_err(py_err)?;
        Ok(res.into_iter().map(PyStepOutcome::from).collect())
    }

    fn snapshot(&self, env_id: u64) -> PyResult<u64> {
        self.pool()?.snapshot(env_id).map_err(py_err)
    }

    #[pyo3(signature = (snapshot_id, branch_seed_offset = None))]
    fn fork(&self, snapshot_id: u64, branch_seed_offset: Option<u64>) -> PyResult<u64> {
        self.pool()?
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
        let pool = self.pool()?;
        py.allow_threads(|| pool.fork_n(snapshot_id, count, branch_seed_offset))
            .map_err(py_err)
    }

    fn rollback(&self, env_id: u64, snapshot_id: u64) -> PyResult<()> {
        self.pool()?.rollback(env_id, snapshot_id).map_err(py_err)
    }

    fn state_hash(&self, py: Python<'_>, env_id: u64) -> PyResult<String> {
        let pool = self.pool()?;
        if let Some(hex) = pool.try_cached_state_hash_hex(env_id).map_err(py_err)? {
            return Ok(hex);
        }
        py.allow_threads(|| pool.state_hash_hex(env_id))
            .map_err(py_err)
    }

    fn state_hash_batch(&self, py: Python<'_>, env_ids: Vec<u64>) -> PyResult<Vec<String>> {
        let pool = self.pool()?;
        py.allow_threads(|| pool.state_hash_batch(&env_ids))
            .map_err(py_err)
    }

    fn memory_hash(&self, py: Python<'_>, env_id: u64) -> PyResult<String> {
        let pool = self.pool()?;
        py.allow_threads(|| pool.memory_hash_hex(env_id))
            .map_err(py_err)
    }

    fn evaluate(&self, py: Python<'_>, env_id: u64) -> PyResult<PyEvalOutcome> {
        let pool = self.pool()?;
        let out = py
            .allow_threads(|| pool.evaluate(env_id))
            .map_err(py_err)?;
        Ok(PyEvalOutcome::from(out))
    }

    fn evaluate_batch(&self, py: Python<'_>, env_ids: Vec<u64>) -> PyResult<Vec<PyEvalOutcome>> {
        let pool = self.pool()?;
        let out = py
            .allow_threads(|| pool.evaluate_batch(&env_ids))
            .map_err(py_err)?;
        Ok(out.into_iter().map(PyEvalOutcome::from).collect())
    }

    fn register_http_stub(
        &self,
        py: Python<'_>,
        endpoint: &str,
        query_json: &Bound<'_, PyAny>,
        response_json: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let q_str = encode_single_py_action(py, query_json)?;
        let r_str = encode_single_py_action(py, response_json)?;
        self.pool()?.register_http_stub(endpoint, &q_str, &r_str);
        Ok(())
    }

    fn read_memfs<'py>(
        &self,
        py: Python<'py>,
        env_id: u64,
        path: &str,
    ) -> PyResult<Option<Bound<'py, PyBytes>>> {
        let opt = self.pool()?.read_memfs(env_id, path).map_err(py_err)?;
        Ok(opt.map(|bytes| PyBytes::new(py, &bytes)))
    }

    fn write_memfs(&self, py: Python<'_>, env_id: u64, path: &str, data: &[u8]) -> PyResult<bool> {
        let pool = self.pool()?;
        let p = path.to_string();
        let buf = data.to_vec();
        py.allow_threads(|| pool.write_memfs(env_id, &p, &buf))
            .map_err(py_err)
    }

    fn drain_outbox(&self, py: Python<'_>, env_id: u64) -> PyResult<String> {
        let pool = self.pool()?;
        let events = py
            .allow_threads(|| pool.drain_outbox(env_id))
            .map_err(py_err)?;
        serde_json::to_string(&events).map_err(py_err)
    }

    fn snapshot_stats(&self, snapshot_id: u64) -> PyResult<(usize, usize, usize, bool)> {
        self.pool()?.snapshot_stats(snapshot_id).map_err(py_err)
    }

    fn pool_metrics(&self) -> PyResult<String> {
        serde_json::to_string(&self.pool()?.pool_metrics()).map_err(py_err)
    }

    fn telemetry_snapshot(&self) -> PyResult<String> {
        serde_json::to_string(&self.pool()?.telemetry_snapshot()).map_err(py_err)
    }

    fn drain_trajectories(&self) -> PyResult<String> {
        serde_json::to_string(&self.pool()?.drain_trajectories()).map_err(py_err)
    }

    fn export_trajectories_jsonl(&self, path: &str) -> PyResult<usize> {
        self.pool()?.export_trajectories_jsonl(path).map_err(py_err)
    }

    #[pyo3(signature = (env_id, agent_name = None, agent_version = None, model_name = None, session_id_prefix = None, notes = None))]
    #[allow(clippy::too_many_arguments)]
    fn export_atif_json(
        &self,
        py: Python<'_>,
        env_id: u64,
        agent_name: Option<String>,
        agent_version: Option<String>,
        model_name: Option<String>,
        session_id_prefix: Option<String>,
        notes: Option<String>,
    ) -> PyResult<String> {
        let pool = self.pool()?;
        let opts = AtifExportOptions {
            agent_name,
            agent_version,
            model_name,
            session_id_prefix,
            notes,
        };
        py.allow_threads(|| pool.export_atif_json(env_id, &opts))
            .map_err(py_err)
    }

    #[pyo3(signature = (env_ids, agent_name = None, agent_version = None, model_name = None, session_id_prefix = None, notes = None))]
    #[allow(clippy::too_many_arguments)]
    fn export_atif_batch_json(
        &self,
        py: Python<'_>,
        env_ids: Vec<u64>,
        agent_name: Option<String>,
        agent_version: Option<String>,
        model_name: Option<String>,
        session_id_prefix: Option<String>,
        notes: Option<String>,
    ) -> PyResult<String> {
        let pool = self.pool()?;
        let opts = AtifExportOptions {
            agent_name,
            agent_version,
            model_name,
            session_id_prefix,
            notes,
        };
        py.allow_threads(|| {
            let trajs = pool.export_atif_batch(&env_ids, &opts)?;
            serde_json::to_string(&trajs)
                .map_err(|e| songbox_core::SongBoxError::ProtocolError(e.to_string()))
        })
        .map_err(py_err)
    }

    #[pyo3(signature = (env_id, path, agent_name = None, agent_version = None, model_name = None, session_id_prefix = None, notes = None))]
    #[allow(clippy::too_many_arguments)]
    fn write_atif_file(
        &self,
        py: Python<'_>,
        env_id: u64,
        path: &str,
        agent_name: Option<String>,
        agent_version: Option<String>,
        model_name: Option<String>,
        session_id_prefix: Option<String>,
        notes: Option<String>,
    ) -> PyResult<usize> {
        let pool = self.pool()?;
        let p = path.to_string();
        let opts = AtifExportOptions {
            agent_name,
            agent_version,
            model_name,
            session_id_prefix,
            notes,
        };
        py.allow_threads(|| pool.write_atif_file(env_id, &p, &opts))
            .map_err(py_err)
    }

    #[pyo3(signature = (env_ids, path, agent_name = None, agent_version = None, model_name = None, session_id_prefix = None, notes = None))]
    #[allow(clippy::too_many_arguments)]
    fn export_atif_jsonl(
        &self,
        py: Python<'_>,
        env_ids: Vec<u64>,
        path: &str,
        agent_name: Option<String>,
        agent_version: Option<String>,
        model_name: Option<String>,
        session_id_prefix: Option<String>,
        notes: Option<String>,
    ) -> PyResult<usize> {
        let pool = self.pool()?;
        let p = path.to_string();
        let opts = AtifExportOptions {
            agent_name,
            agent_version,
            model_name,
            session_id_prefix,
            notes,
        };
        py.allow_threads(|| pool.export_atif_jsonl(&env_ids, &p, &opts))
            .map_err(py_err)
    }

    fn remove_env(&self, env_id: u64) -> PyResult<bool> {
        Ok(self.pool()?.remove_env(env_id))
    }

    fn remove_envs(&self, py: Python<'_>, env_ids: Vec<u64>) -> PyResult<usize> {
        let pool = self.pool()?;
        Ok(py.allow_threads(|| pool.remove_envs(&env_ids)))
    }

    fn remove_snapshot(&self, snapshot_id: u64) -> PyResult<bool> {
        Ok(self.pool()?.remove_snapshot(snapshot_id))
    }

    fn export_snapshot<'py>(&self, py: Python<'py>, snapshot_id: u64) -> PyResult<Bound<'py, PyBytes>> {
        let pool = self.pool()?;
        let bytes = py
            .allow_threads(|| pool.export_snapshot(snapshot_id))
            .map_err(py_err)?;
        Ok(PyBytes::new(py, &bytes))
    }

    fn import_snapshot(&self, py: Python<'_>, blob: &[u8]) -> PyResult<u64> {
        let pool = self.pool()?;
        py.allow_threads(|| pool.import_snapshot(blob))
            .map_err(py_err)
    }

    #[pyo3(signature = (skill_dir, env_id, request_json, fuel_budget = None, epoch_deadline_ms = None))]
    fn handle_mcp_rpc(
        &self,
        py: Python<'_>,
        skill_dir: &str,
        env_id: u64,
        request_json: &Bound<'_, PyAny>,
        fuel_budget: Option<u64>,
        epoch_deadline_ms: Option<u64>,
    ) -> PyResult<String> {
        let pool = self.pool()?;
        let dir = skill_dir.to_string();
        let req = encode_single_py_action(py, request_json)?;
        py.allow_threads(|| {
            pool.handle_mcp_rpc_with_options(dir, env_id, &req, fuel_budget, epoch_deadline_ms)
        })
        .map_err(py_err)
    }
}

#[pyclass(name = "NativeCodeModeEngine")]
pub struct PyCodeModeEngine {
    inner: RwLock<Option<Arc<CodeModeEngine>>>,
}

impl PyCodeModeEngine {
    #[inline]
    fn engine(&self) -> PyResult<Arc<CodeModeEngine>> {
        self.inner
            .read()
            .map_err(|_| PyRuntimeError::new_err("CodeModeEngine lock poisoned"))?
            .as_ref()
            .map(Arc::clone)
            .ok_or_else(|| PyRuntimeError::new_err("CodeModeEngine is closed"))
    }
}

#[pymethods]
impl PyCodeModeEngine {
    #[new]
    #[pyo3(signature = (
        workspace_dir,
        cache_dir = ".songbox_cache/codemode",
        moon_bin = "moon",
        moon_home = None,
        max_script_bytes = 131072,
        compile_timeout_ms = 15000,
    ))]
    fn new(
        workspace_dir: &str,
        cache_dir: &str,
        moon_bin: &str,
        moon_home: Option<&str>,
        max_script_bytes: usize,
        compile_timeout_ms: u64,
    ) -> PyResult<Self> {
        let engine = CodeModeEngine::new(
            workspace_dir,
            cache_dir,
            moon_bin,
            moon_home.map(PathBuf::from),
        )
        .map_err(py_err)?;
        engine.set_max_script_bytes(max_script_bytes).map_err(py_err)?;
        engine
            .set_compile_timeout_ms(compile_timeout_ms)
            .map_err(py_err)?;
        Ok(Self {
            inner: RwLock::new(Some(Arc::new(engine))),
        })
    }

    #[getter]
    fn closed(&self) -> bool {
        self.inner.read().map(|g| g.is_none()).unwrap_or(true)
    }

    fn close(&self, py: Python<'_>) {
        let taken = self.inner.write().ok().and_then(|mut g| g.take());
        if let Some(arc) = taken {
            py.allow_threads(move || drop(arc));
        }
    }

    #[staticmethod]
    fn schema_to_mbti(pkg_name: &str, tools_json: &str) -> PyResult<String> {
        let tools: Vec<ToolContract> = serde_json::from_str(tools_json).map_err(py_err)?;
        let gen = schema_to_mbti(pkg_name, &tools);
        serde_json::to_string(&gen).map_err(py_err)
    }

    fn register_symbols(&self, symbols: Vec<String>) -> PyResult<()> {
        self.engine()?.register_symbols(symbols);
        Ok(())
    }

    fn check_and_distill(&self, py: Python<'_>, script_src: &str) -> PyResult<String> {
        let engine = self.engine()?;
        let src = script_src.to_string();
        let diag = py
            .allow_threads(|| engine.check_and_distill(&src))
            .map_err(py_err)?;
        serde_json::to_string(&diag).map_err(py_err)
    }

    #[pyo3(signature = (script_src, param = 0, fuel_budget = 2000000, epoch_deadline_ms = None))]
    fn run_script_jit(
        &self,
        py: Python<'_>,
        script_src: &str,
        param: i32,
        fuel_budget: u64,
        epoch_deadline_ms: Option<u64>,
    ) -> PyResult<String> {
        let engine = self.engine()?;
        let src = script_src.to_string();
        let out = py
            .allow_threads(|| {
                engine.run_script_jit_with_options(&src, param, fuel_budget, epoch_deadline_ms)
            })
            .map_err(py_err)?;
        serde_json::to_string(&out).map_err(py_err)
    }

    fn cached_skill_count(&self) -> PyResult<usize> {
        Ok(self.engine()?.cached_skill_count())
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
        self.inner.to_openai_tools_json().to_string()
    }

    fn to_mcp_tools_json(&self) -> String {
        self.inner.to_mcp_tools_json().to_string()
    }

    fn to_mbti_json(&self, pkg_name: &str) -> PyResult<String> {
        serde_json::to_string(&self.inner.to_mbti(pkg_name)).map_err(py_err)
    }

    fn capability_policy_json(&self) -> PyResult<String> {
        serde_json::to_string(&self.inner.to_capability_policy()).map_err(py_err)
    }

    fn metadata_json(&self) -> PyResult<String> {
        serde_json::to_string(&self.inner).map_err(py_err)
    }
}

#[pyfunction]
#[pyo3(signature = (
    spec_str,
    output_wasm_path,
    cache_dir = None,
    skill_dir = None,
    emit_adjacent_skill_md = false,
    keep_build_dir = None,
    moon_bin = None,
    moon_home = None,
    optimize = true,
    compile_timeout_ms = None,
))]
#[allow(clippy::too_many_arguments)]
fn build_env_wasm(
    py: Python<'_>,
    spec_str: &str,
    output_wasm_path: &str,
    cache_dir: Option<&str>,
    skill_dir: Option<&str>,
    emit_adjacent_skill_md: bool,
    keep_build_dir: Option<&str>,
    moon_bin: Option<&str>,
    moon_home: Option<&str>,
    optimize: bool,
    compile_timeout_ms: Option<u64>,
) -> PyResult<String> {
    let spec = spec_str.to_string();
    let opts = BuildEnvOptions {
        output_wasm_path: PathBuf::from(output_wasm_path),
        cache_dir: cache_dir.map(PathBuf::from),
        skill_dir: skill_dir.map(PathBuf::from),
        emit_adjacent_skill_md,
        keep_build_dir: keep_build_dir.map(PathBuf::from),
        moon_bin: moon_bin.map(ToOwned::to_owned),
        moon_home: moon_home.map(PathBuf::from),
        optimize,
        compile_timeout_ms,
    };
    let artifact = py
        .allow_threads(|| build_env_wasm_from_str(&spec, &opts))
        .map_err(py_err)?;
    serde_json::to_string(&artifact).map_err(py_err)
}

#[pyfunction]
fn parse_yaml_to_json(spec_str: &str) -> PyResult<String> {
    let val = parse_yaml_or_json(spec_str).map_err(py_err)?;
    serde_json::to_string(&val).map_err(py_err)
}

#[pyfunction]
fn render_env_sources(spec_str: &str) -> PyResult<String> {
    let spec = EnvSpec::from_yaml_or_json(spec_str).map_err(py_err)?;
    let sources = spec.render_sources().map_err(py_err)?;
    serde_json::to_string(&sources).map_err(py_err)
}

#[pymodule]
fn _native(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyStepOutcome>()?;
    m.add_class::<PyEvalOutcome>()?;
    m.add_class::<PySandboxPool>()?;
    m.add_class::<PyCodeModeEngine>()?;
    m.add_class::<PySkillPackage>()?;
    m.add_function(wrap_pyfunction!(build_env_wasm, m)?)?;
    m.add_function(wrap_pyfunction!(parse_yaml_to_json, m)?)?;
    m.add_function(wrap_pyfunction!(render_env_sources, m)?)?;
    Ok(())
}
