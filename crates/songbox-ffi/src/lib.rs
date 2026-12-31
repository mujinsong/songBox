use songbox_core::{
    build_env_wasm_from_str, parse_yaml_or_json, schema_to_mbti, AbiCodec, AtifExportOptions,
    BuildEnvOptions, CodeModeEngine, EnvSpec, PoolConfig, SandboxPool, SkillPackage, ToolContract,
};
use std::cell::RefCell;
use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;

thread_local! {
    static LAST_ERROR: RefCell<Option<String>> = const { RefCell::new(None) };
}

fn set_last_error(msg: impl Into<String>) {
    LAST_ERROR.with(|slot| *slot.borrow_mut() = Some(msg.into()));
}

fn clear_last_error() {
    LAST_ERROR.with(|slot| *slot.borrow_mut() = None);
}

fn to_c_string(s: String) -> *mut c_char {
    CString::new(s)
        .unwrap_or_else(|_| CString::new("{\"error\":\"nul byte in output\"}").unwrap())
        .into_raw()
}

unsafe fn read_c_str<'a>(ptr: *const c_char, name: &str) -> Result<&'a str, String> {
    if ptr.is_null() {
        return Err(format!("null pointer for {name}"));
    }
    CStr::from_ptr(ptr)
        .to_str()
        .map_err(|e| format!("invalid utf8 for {name}: {e}"))
}

#[repr(C)]
pub struct SongBoxPool(SandboxPool);

#[repr(C)]
pub struct SongBoxCodeMode(CodeModeEngine);

#[no_mangle]
pub extern "C" fn songbox_last_error() -> *mut c_char {
    LAST_ERROR.with(|slot| match slot.borrow().as_ref() {
        Some(msg) => to_c_string(msg.clone()),
        None => std::ptr::null_mut(),
    })
}

#[no_mangle]
pub unsafe extern "C" fn songbox_string_free(s: *mut c_char) {
    if !s.is_null() {
        drop(CString::from_raw(s));
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_pool_create(config_json: *const c_char) -> *mut SongBoxPool {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        let cfg_str = read_c_str(config_json, "config_json")?;
        let val: serde_json::Value =
            serde_json::from_str(cfg_str).map_err(|e| format!("invalid config json: {e}"))?;
        if !val.is_object() {
            return Err("config_json must be a JSON object".to_string());
        }
        let wasm_path = val
            .get("wasm_path")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| "missing or empty wasm_path".to_string())?;
        let mut cfg = PoolConfig::new(wasm_path);
        if let Some(v) = val.get("cache_dir") {
            if !v.is_null() {
                let p = v
                    .as_str()
                    .ok_or_else(|| "cache_dir must be a string".to_string())?;
                cfg.cache_dir = p.into();
            }
        }
        if let Some(v) = val.get("num_workers") {
            if !v.is_null() {
                let n = v
                    .as_u64()
                    .filter(|&n| n > 0)
                    .ok_or_else(|| "num_workers must be a positive integer".to_string())?;
                cfg.num_workers = n as usize;
            }
        }
        if let Some(v) = val.get("max_memory_bytes") {
            if !v.is_null() {
                let m = v
                    .as_u64()
                    .filter(|&m| m > 0)
                    .ok_or_else(|| "max_memory_bytes must be a positive integer".to_string())?;
                cfg.max_memory_bytes = m as usize;
            }
        }
        if let Some(v) = val.get("keep_resident_bytes") {
            if !v.is_null() {
                cfg.keep_resident_bytes = v
                    .as_u64()
                    .ok_or_else(|| "keep_resident_bytes must be a non-negative integer".to_string())?
                    as usize;
            }
        }
        if let Some(v) = val.get("max_trajectory_records") {
            if !v.is_null() {
                cfg.max_trajectory_records = v
                    .as_u64()
                    .ok_or_else(|| {
                        "max_trajectory_records must be a non-negative integer".to_string()
                    })? as usize;
            }
        }
        if let Some(v) = val.get("default_fuel_budget") {
            if !v.is_null() {
                let f = v
                    .as_u64()
                    .filter(|&f| f > 0)
                    .ok_or_else(|| "default_fuel_budget must be a positive integer".to_string())?;
                cfg.default_fuel_budget = f;
            }
        }
        if let Some(v) = val.get("default_epoch_deadline_ms") {
            if !v.is_null() {
                let e = v
                    .as_u64()
                    .filter(|&e| e > 0)
                    .ok_or_else(|| "default_epoch_deadline_ms must be a positive integer".to_string())?;
                cfg.default_epoch_deadline_ms = e;
            }
        }
        if let Some(v) = val.get("base_clock_ms") {
            if !v.is_null() {
                cfg.base_clock_ms = v
                    .as_u64()
                    .ok_or_else(|| "base_clock_ms must be a non-negative integer".to_string())?;
            }
        }
        if let Some(v) = val.get("clock_step_delta_ms") {
            if !v.is_null() {
                cfg.clock_step_delta_ms = v.as_u64().ok_or_else(|| {
                    "clock_step_delta_ms must be a non-negative integer".to_string()
                })?;
            }
        }
        if let Some(v) = val.get("eager_state_hash") {
            if !v.is_null() {
                cfg.eager_state_hash = v
                    .as_bool()
                    .ok_or_else(|| "eager_state_hash must be a boolean".to_string())?;
            }
        }
        if let Some(v) = val.get("codec") {
            if !v.is_null() {
                let c = v
                    .as_str()
                    .ok_or_else(|| "codec must be a string".to_string())?;
                cfg.codec = AbiCodec::from_name(c).map_err(|e| e.to_string())?;
            }
        }
        if let Some(v) = val.get("skill_dir") {
            if !v.is_null() {
                let skill_dir = v
                    .as_str()
                    .ok_or_else(|| "skill_dir must be a string".to_string())?;
                if !skill_dir.is_empty() {
                    cfg = cfg.with_skill_dir(skill_dir).map_err(|e| e.to_string())?;
                }
            }
        }
        if let Some(v) = val.get("allow_clock") {
            if !v.is_null() {
                cfg.policy.allow_clock = v
                    .as_bool()
                    .ok_or_else(|| "allow_clock must be a boolean".to_string())?;
            }
        }
        if let Some(v) = val.get("allow_rng") {
            if !v.is_null() {
                cfg.policy.allow_rng = v
                    .as_bool()
                    .ok_or_else(|| "allow_rng must be a boolean".to_string())?;
            }
        }
        if let Some(v) = val.get("allow_memfs") {
            if !v.is_null() {
                let b = v
                    .as_bool()
                    .ok_or_else(|| "allow_memfs must be a boolean".to_string())?;
                cfg.policy.allow_memfs = b;
                cfg.policy.max_memfs_bytes = if b { 512 * 1024 } else { 0 };
            }
        }
        if let Some(v) = val.get("allow_http") {
            if !v.is_null() {
                let b = v
                    .as_bool()
                    .ok_or_else(|| "allow_http must be a boolean".to_string())?;
                cfg.policy.allowed_http_prefixes = if b {
                    vec!["/".to_string()]
                } else {
                    Vec::new()
                };
            }
        }
        if let Some(v) = val.get("allow_outbox") {
            if !v.is_null() {
                let b = v
                    .as_bool()
                    .ok_or_else(|| "allow_outbox must be a boolean".to_string())?;
                cfg.policy.allow_outbox = b;
                cfg.policy.max_outbox_entries = if b { 128 } else { 0 };
            }
        }
        let pool = SandboxPool::new(cfg).map_err(|e| e.to_string())?;
        Ok::<_, String>(Box::into_raw(Box::new(SongBoxPool(pool))))
    }));
    match res {
        Ok(Ok(ptr)) => ptr,
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_pool_create");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_pool_destroy(pool: *mut SongBoxPool) {
    if !pool.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            drop(Box::from_raw(pool));
        }));
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_create_envs(
    pool: *mut SongBoxPool,
    count: u64,
    base_seed: u64,
    init_config_json: *const c_char,
) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        let cfg = if init_config_json.is_null() {
            "{}"
        } else {
            read_c_str(init_config_json, "init_config_json")?
        };
        let ids = (*pool)
            .0
            .create_envs(count as usize, base_seed, cfg)
            .map_err(|e| e.to_string())?;
        serde_json::to_string(&ids).map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_create_envs");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_reset_batch(
    pool: *mut SongBoxPool,
    env_ids_json: *const c_char,
    seeds_json: *const c_char,
    configs_json: *const c_char,
) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        let ids: Vec<u64> =
            serde_json::from_str(read_c_str(env_ids_json, "env_ids_json")?)
                .map_err(|e| e.to_string())?;
        let seeds: Vec<u64> =
            serde_json::from_str(read_c_str(seeds_json, "seeds_json")?)
                .map_err(|e| e.to_string())?;
        let cfgs: Vec<String> =
            serde_json::from_str(read_c_str(configs_json, "configs_json")?)
                .map_err(|e| e.to_string())?;
        let out = (*pool)
            .0
            .reset_batch(&ids, &seeds, &cfgs)
            .map_err(|e| e.to_string())?;
        serde_json::to_string(&out).map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_reset_batch");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_step_batch(
    pool: *mut SongBoxPool,
    env_ids_json: *const c_char,
    actions_json: *const c_char,
    transactional: i32,
    fuel_budget: u64,
) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        let ids: Vec<u64> =
            serde_json::from_str(read_c_str(env_ids_json, "env_ids_json")?)
                .map_err(|e| e.to_string())?;
        let actions: Vec<String> =
            serde_json::from_str(read_c_str(actions_json, "actions_json")?)
                .map_err(|e| e.to_string())?;
        let fuel = if fuel_budget == 0 {
            None
        } else {
            Some(fuel_budget)
        };
        let out = (*pool)
            .0
            .step_batch(&ids, &actions, transactional != 0, fuel, None)
            .map_err(|e| e.to_string())?;
        serde_json::to_string(&out).map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_step_batch");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_step_batch_same_action(
    pool: *mut SongBoxPool,
    env_ids: *const u64,
    count: usize,
    action_json: *const c_char,
    transactional: i32,
    fuel_budget: u64,
) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        let ids: &[u64] = if count == 0 {
            &[]
        } else {
            if env_ids.is_null() {
                return Err("null env_ids pointer for non-zero count".to_string());
            }
            std::slice::from_raw_parts(env_ids, count)
        };
        let action = read_c_str(action_json, "action_json")?;
        let fuel = if fuel_budget == 0 {
            None
        } else {
            Some(fuel_budget)
        };
        let out = (*pool)
            .0
            .step_batch_same_action(ids, action, transactional != 0, fuel, None)
            .map_err(|e| e.to_string())?;
        serde_json::to_string(&out).map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_step_batch_same_action");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_step(
    pool: *mut SongBoxPool,
    env_id: u64,
    action_json: *const c_char,
    fuel_budget: u64,
) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        let action = read_c_str(action_json, "action_json")?;
        let fuel = if fuel_budget == 0 {
            None
        } else {
            Some(fuel_budget)
        };
        let out = (*pool)
            .0
            .step(env_id, action, fuel, None)
            .map_err(|e| e.to_string())?;
        serde_json::to_string(&out).map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_step");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_step_transactional(
    pool: *mut SongBoxPool,
    env_id: u64,
    action_json: *const c_char,
    fuel_budget: u64,
) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        let action = read_c_str(action_json, "action_json")?;
        let fuel = if fuel_budget == 0 {
            None
        } else {
            Some(fuel_budget)
        };
        let out = (*pool)
            .0
            .step_transactional(env_id, action, fuel, None)
            .map_err(|e| e.to_string())?;
        serde_json::to_string(&out).map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_step_transactional");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_step_with_options(
    pool: *mut SongBoxPool,
    env_id: u64,
    action_json: *const c_char,
    transactional: i32,
    fuel_budget: u64,
    epoch_deadline_ms: u64,
) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        let action = read_c_str(action_json, "action_json")?;
        let fuel = if fuel_budget == 0 {
            None
        } else {
            Some(fuel_budget)
        };
        let deadline = if epoch_deadline_ms == 0 {
            None
        } else {
            Some(epoch_deadline_ms)
        };
        let out = if transactional != 0 {
            (*pool)
                .0
                .step_transactional(env_id, action, fuel, deadline)
        } else {
            (*pool).0.step(env_id, action, fuel, deadline)
        }
        .map_err(|e| e.to_string())?;
        serde_json::to_string(&out).map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_step_with_options");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_step_batch_with_options(
    pool: *mut SongBoxPool,
    env_ids_json: *const c_char,
    actions_json: *const c_char,
    transactional: i32,
    fuel_budget: u64,
    epoch_deadline_ms: u64,
) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        let ids: Vec<u64> =
            serde_json::from_str(read_c_str(env_ids_json, "env_ids_json")?)
                .map_err(|e| e.to_string())?;
        let actions: Vec<String> =
            serde_json::from_str(read_c_str(actions_json, "actions_json")?)
                .map_err(|e| e.to_string())?;
        let fuel = if fuel_budget == 0 {
            None
        } else {
            Some(fuel_budget)
        };
        let deadline = if epoch_deadline_ms == 0 {
            None
        } else {
            Some(epoch_deadline_ms)
        };
        let out = (*pool)
            .0
            .step_batch(&ids, &actions, transactional != 0, fuel, deadline)
            .map_err(|e| e.to_string())?;
        serde_json::to_string(&out).map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_step_batch_with_options");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_step_batch_same_action_with_options(
    pool: *mut SongBoxPool,
    env_ids: *const u64,
    count: usize,
    action_json: *const c_char,
    transactional: i32,
    fuel_budget: u64,
    epoch_deadline_ms: u64,
) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        let ids: &[u64] = if count == 0 {
            &[]
        } else {
            if env_ids.is_null() {
                return Err("null env_ids pointer for non-zero count".to_string());
            }
            std::slice::from_raw_parts(env_ids, count)
        };
        let action = read_c_str(action_json, "action_json")?;
        let fuel = if fuel_budget == 0 {
            None
        } else {
            Some(fuel_budget)
        };
        let deadline = if epoch_deadline_ms == 0 {
            None
        } else {
            Some(epoch_deadline_ms)
        };
        let out = (*pool)
            .0
            .step_batch_same_action(ids, action, transactional != 0, fuel, deadline)
            .map_err(|e| e.to_string())?;
        serde_json::to_string(&out).map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_step_batch_same_action_with_options");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_snapshot(pool: *mut SongBoxPool, env_id: u64) -> u64 {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        (*pool).0.snapshot(env_id).map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(id)) => id,
        Ok(Err(e)) => {
            set_last_error(e);
            0
        }
        Err(_) => {
            set_last_error("panic in songbox_snapshot");
            0
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_fork(
    pool: *mut SongBoxPool,
    snapshot_id: u64,
    has_seed_offset: i32,
    seed_offset: u64,
) -> u64 {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        let offset = if has_seed_offset != 0 {
            Some(seed_offset)
        } else {
            None
        };
        (*pool)
            .0
            .fork(snapshot_id, offset)
            .map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(id)) => id,
        Ok(Err(e)) => {
            set_last_error(e);
            0
        }
        Err(_) => {
            set_last_error("panic in songbox_fork");
            0
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_fork_n(
    pool: *mut SongBoxPool,
    snapshot_id: u64,
    count: u64,
    has_seed_offset: i32,
    seed_offset: u64,
) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        let offset = if has_seed_offset != 0 {
            Some(seed_offset)
        } else {
            None
        };
        let ids = (*pool)
            .0
            .fork_n(snapshot_id, count as usize, offset)
            .map_err(|e| e.to_string())?;
        serde_json::to_string(&ids).map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_fork_n");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_rollback(
    pool: *mut SongBoxPool,
    env_id: u64,
    snapshot_id: u64,
) -> i32 {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        (*pool)
            .0
            .rollback(env_id, snapshot_id)
            .map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(())) => 0,
        Ok(Err(e)) => {
            set_last_error(e);
            -1
        }
        Err(_) => {
            set_last_error("panic in songbox_rollback");
            -1
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_state_hash(pool: *mut SongBoxPool, env_id: u64) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        (*pool).0.state_hash_hex(env_id).map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_state_hash");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_memory_hash(pool: *mut SongBoxPool, env_id: u64) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        (*pool).0.memory_hash_hex(env_id).map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_memory_hash");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_read_memfs(
    pool: *mut SongBoxPool,
    env_id: u64,
    path: *const c_char,
    out_len: *mut usize,
    out_found: *mut i32,
) -> *mut u8 {
    clear_last_error();
    if !out_len.is_null() {
        *out_len = 0;
    }
    if !out_found.is_null() {
        *out_found = -1;
    }
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        if out_len.is_null() {
            return Err("null out_len pointer".to_string());
        }
        if out_found.is_null() {
            return Err("null out_found pointer".to_string());
        }
        let path_s = read_c_str(path, "path")?;
        (*pool).0.read_memfs(env_id, path_s).map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(Some(bytes))) => {
            *out_found = 1;
            *out_len = bytes.len();
            if bytes.is_empty() {
                std::ptr::null_mut()
            } else {
                let boxed = bytes.into_boxed_slice();
                Box::into_raw(boxed) as *mut u8
            }
        }
        Ok(Ok(None)) => {
            *out_found = 0;
            *out_len = 0;
            std::ptr::null_mut()
        }
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_read_memfs");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_write_memfs(
    pool: *mut SongBoxPool,
    env_id: u64,
    path: *const c_char,
    data: *const u8,
    len: usize,
) -> i32 {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        let path_s = read_c_str(path, "path")?;
        let slice = if len == 0 {
            &[]
        } else {
            if data.is_null() {
                return Err("null data pointer for non-zero len".to_string());
            }
            std::slice::from_raw_parts(data, len)
        };
        (*pool)
            .0
            .write_memfs(env_id, path_s, slice)
            .map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(true)) => 1,
        Ok(Ok(false)) => 0,
        Ok(Err(e)) => {
            set_last_error(e);
            -1
        }
        Err(_) => {
            set_last_error("panic in songbox_write_memfs");
            -1
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_drain_outbox(pool: *mut SongBoxPool, env_id: u64) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        let events = (*pool).0.drain_outbox(env_id).map_err(|e| e.to_string())?;
        serde_json::to_string(&events).map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_drain_outbox");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_drain_trajectories(pool: *mut SongBoxPool) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        let records = (*pool).0.drain_trajectories();
        serde_json::to_string(&records).map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_drain_trajectories");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_export_trajectories_jsonl(
    pool: *mut SongBoxPool,
    path: *const c_char,
) -> i64 {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        let p = read_c_str(path, "path")?;
        (*pool)
            .0
            .export_trajectories_jsonl(p)
            .map(|n| n as i64)
            .map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(n)) => n,
        Ok(Err(e)) => {
            set_last_error(e);
            -1
        }
        Err(_) => {
            set_last_error("panic in songbox_export_trajectories_jsonl");
            -1
        }
    }
}

unsafe fn parse_atif_opts(opts_json: *const c_char) -> Result<AtifExportOptions, String> {
    if opts_json.is_null() {
        return Ok(AtifExportOptions::default());
    }
    let s = read_c_str(opts_json, "opts_json")?;
    if s.trim().is_empty() {
        return Ok(AtifExportOptions::default());
    }
    serde_json::from_str(s).map_err(|e| format!("invalid atif opts json: {e}"))
}

#[no_mangle]
pub unsafe extern "C" fn songbox_export_atif_json(
    pool: *mut SongBoxPool,
    env_id: u64,
    opts_json: *const c_char,
) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        let opts = parse_atif_opts(opts_json)?;
        (*pool)
            .0
            .export_atif_json(env_id, &opts)
            .map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_export_atif_json");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_export_atif_batch_json(
    pool: *mut SongBoxPool,
    env_ids_json: *const c_char,
    opts_json: *const c_char,
) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        let ids: Vec<u64> = serde_json::from_str(read_c_str(env_ids_json, "env_ids_json")?)
            .map_err(|e| e.to_string())?;
        let opts = parse_atif_opts(opts_json)?;
        let trajs = (*pool)
            .0
            .export_atif_batch(&ids, &opts)
            .map_err(|e| e.to_string())?;
        serde_json::to_string(&trajs).map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_export_atif_batch_json");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_write_atif_file(
    pool: *mut SongBoxPool,
    env_id: u64,
    path: *const c_char,
    opts_json: *const c_char,
) -> i64 {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        let p = read_c_str(path, "path")?;
        let opts = parse_atif_opts(opts_json)?;
        (*pool)
            .0
            .write_atif_file(env_id, p, &opts)
            .map(|n| n as i64)
            .map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(n)) => n,
        Ok(Err(e)) => {
            set_last_error(e);
            -1
        }
        Err(_) => {
            set_last_error("panic in songbox_write_atif_file");
            -1
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_export_atif_jsonl(
    pool: *mut SongBoxPool,
    env_ids_json: *const c_char,
    path: *const c_char,
    opts_json: *const c_char,
) -> i64 {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        let ids: Vec<u64> = serde_json::from_str(read_c_str(env_ids_json, "env_ids_json")?)
            .map_err(|e| e.to_string())?;
        let p = read_c_str(path, "path")?;
        let opts = parse_atif_opts(opts_json)?;
        (*pool)
            .0
            .export_atif_jsonl(&ids, p, &opts)
            .map(|n| n as i64)
            .map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(n)) => n,
        Ok(Err(e)) => {
            set_last_error(e);
            -1
        }
        Err(_) => {
            set_last_error("panic in songbox_export_atif_jsonl");
            -1
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_telemetry_snapshot(pool: *mut SongBoxPool) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        let snap = (*pool).0.telemetry_snapshot();
        serde_json::to_string(&snap).map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_telemetry_snapshot");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_state_hash_batch(
    pool: *mut SongBoxPool,
    env_ids_json: *const c_char,
) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        let ids: Vec<u64> = serde_json::from_str(read_c_str(env_ids_json, "env_ids_json")?)
            .map_err(|e| e.to_string())?;
        let hashes = (*pool).0.state_hash_batch(&ids).map_err(|e| e.to_string())?;
        serde_json::to_string(&hashes).map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_state_hash_batch");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_evaluate(pool: *mut SongBoxPool, env_id: u64) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        let out = (*pool).0.evaluate(env_id).map_err(|e| e.to_string())?;
        serde_json::to_string(&out).map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_evaluate");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_evaluate_batch(
    pool: *mut SongBoxPool,
    env_ids_json: *const c_char,
) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        let ids: Vec<u64> = serde_json::from_str(read_c_str(env_ids_json, "env_ids_json")?)
            .map_err(|e| e.to_string())?;
        let out = (*pool)
            .0
            .evaluate_batch(&ids)
            .map_err(|e| e.to_string())?;
        serde_json::to_string(&out).map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_evaluate_batch");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_register_http_stub(
    pool: *mut SongBoxPool,
    endpoint: *const c_char,
    query_json: *const c_char,
    response_json: *const c_char,
) -> i32 {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        let ep = read_c_str(endpoint, "endpoint")?;
        let q = read_c_str(query_json, "query_json")?;
        let r = read_c_str(response_json, "response_json")?;
        (*pool).0.register_http_stub(ep, q, r);
        Ok::<_, String>(())
    }));
    match res {
        Ok(Ok(())) => 0,
        Ok(Err(e)) => {
            set_last_error(e);
            -1
        }
        Err(_) => {
            set_last_error("panic in songbox_register_http_stub");
            -1
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_snapshot_stats(
    pool: *mut SongBoxPool,
    snapshot_id: u64,
) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        let (logical_bytes, stored_bytes, reused_pages, is_cow_tier) = (*pool)
            .0
            .snapshot_stats(snapshot_id)
            .map_err(|e| e.to_string())?;
        Ok::<_, String>(
            serde_json::json!({
                "logical_bytes": logical_bytes,
                "stored_bytes": stored_bytes,
                "reused_pages": reused_pages,
                "is_cow_tier": is_cow_tier,
            })
            .to_string(),
        )
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_snapshot_stats");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_remove_env(pool: *mut SongBoxPool, env_id: u64) -> i32 {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        Ok::<_, String>(if (*pool).0.remove_env(env_id) { 1 } else { 0 })
    }));
    match res {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            set_last_error(e);
            -1
        }
        Err(_) => {
            set_last_error("panic in songbox_remove_env");
            -1
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_remove_envs(
    pool: *mut SongBoxPool,
    env_ids_json: *const c_char,
) -> i64 {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        let ids: Vec<u64> = serde_json::from_str(read_c_str(env_ids_json, "env_ids_json")?)
            .map_err(|e| e.to_string())?;
        Ok::<_, String>((*pool).0.remove_envs(&ids) as i64)
    }));
    match res {
        Ok(Ok(n)) => n,
        Ok(Err(e)) => {
            set_last_error(e);
            -1
        }
        Err(_) => {
            set_last_error("panic in songbox_remove_envs");
            -1
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_remove_snapshot(
    pool: *mut SongBoxPool,
    snapshot_id: u64,
) -> i32 {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        Ok::<_, String>(if (*pool).0.remove_snapshot(snapshot_id) {
            1
        } else {
            0
        })
    }));
    match res {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            set_last_error(e);
            -1
        }
        Err(_) => {
            set_last_error("panic in songbox_remove_snapshot");
            -1
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_export_snapshot(
    pool: *mut SongBoxPool,
    snapshot_id: u64,
    out_len: *mut usize,
) -> *mut u8 {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        if out_len.is_null() {
            return Err("null out_len pointer".to_string());
        }
        let bytes = (*pool)
            .0
            .export_snapshot(snapshot_id)
            .map_err(|e| e.to_string())?;
        let boxed = bytes.into_boxed_slice();
        let len = boxed.len();
        let ptr = Box::into_raw(boxed) as *mut u8;
        *out_len = len;
        Ok::<_, String>(ptr)
    }));
    match res {
        Ok(Ok(ptr)) => ptr,
        Ok(Err(e)) => {
            if !out_len.is_null() {
                *out_len = 0;
            }
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            if !out_len.is_null() {
                *out_len = 0;
            }
            set_last_error("panic in songbox_export_snapshot");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_bytes_free(ptr: *mut u8, len: usize) {
    if !ptr.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len)));
        }));
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_import_snapshot(
    pool: *mut SongBoxPool,
    data: *const u8,
    len: usize,
) -> u64 {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        if data.is_null() || len == 0 {
            return Err("null or empty snapshot buffer".to_string());
        }
        let slice = std::slice::from_raw_parts(data, len);
        (*pool)
            .0
            .import_snapshot(slice)
            .map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(id)) => id,
        Ok(Err(e)) => {
            set_last_error(e);
            0
        }
        Err(_) => {
            set_last_error("panic in songbox_import_snapshot");
            0
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_export_openai_tools(skill_dir: *const c_char) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        let dir = read_c_str(skill_dir, "skill_dir")?;
        let pkg = SkillPackage::load_from_dir(dir).map_err(|e| e.to_string())?;
        Ok::<_, String>(pkg.to_openai_tools_json().to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_export_openai_tools");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_export_mcp_tools(skill_dir: *const c_char) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        let dir = read_c_str(skill_dir, "skill_dir")?;
        let pkg = SkillPackage::load_from_dir(dir).map_err(|e| e.to_string())?;
        Ok::<_, String>(pkg.to_mcp_tools_json().to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_export_mcp_tools");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_skill_to_mbti(
    skill_dir: *const c_char,
    pkg_name: *const c_char,
) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        let dir = read_c_str(skill_dir, "skill_dir")?;
        let pkg_s = if pkg_name.is_null() {
            "songbox/skill"
        } else {
            let s = read_c_str(pkg_name, "pkg_name")?;
            if s.trim().is_empty() {
                "songbox/skill"
            } else {
                s
            }
        };
        let pkg = SkillPackage::load_from_dir(dir).map_err(|e| e.to_string())?;
        serde_json::to_string(&pkg.to_mbti(pkg_s)).map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_skill_to_mbti");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_schema_to_mbti(
    pkg_name: *const c_char,
    tools_json: *const c_char,
) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        let pkg_s = read_c_str(pkg_name, "pkg_name")?;
        let tools_s = read_c_str(tools_json, "tools_json")?;
        let tools: Vec<ToolContract> =
            serde_json::from_str(tools_s).map_err(|e| e.to_string())?;
        let gen = schema_to_mbti(pkg_s, &tools);
        serde_json::to_string(&gen).map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_schema_to_mbti");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_codemode_create(
    config_json: *const c_char,
) -> *mut SongBoxCodeMode {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        let cfg_str = read_c_str(config_json, "config_json")?;
        let val: serde_json::Value =
            serde_json::from_str(cfg_str).map_err(|e| format!("invalid codemode config json: {e}"))?;
        if !val.is_object() {
            return Err("codemode config_json must be a JSON object".to_string());
        }
        let workspace_dir = val
            .get("workspace_dir")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| "missing or empty workspace_dir".to_string())?;
        let cache_dir = match val.get("cache_dir") {
            Some(v) if !v.is_null() => v
                .as_str()
                .ok_or_else(|| "cache_dir must be a string".to_string())?,
            _ => ".songbox_cache/codemode",
        };
        let moon_bin = match val.get("moon_bin") {
            Some(v) if !v.is_null() => v
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| "moon_bin must be a non-empty string".to_string())?,
            _ => "moon",
        };
        let moon_home = match val.get("moon_home") {
            Some(v) if !v.is_null() => {
                let s = v
                    .as_str()
                    .ok_or_else(|| "moon_home must be a string".to_string())?;
                if s.is_empty() {
                    std::env::var_os("MOON_HOME").map(PathBuf::from)
                } else {
                    Some(PathBuf::from(s))
                }
            }
            _ => std::env::var_os("MOON_HOME").map(PathBuf::from),
        };
        let engine = CodeModeEngine::new(workspace_dir, cache_dir, moon_bin, moon_home)
            .map_err(|e| e.to_string())?;
        if let Some(v) = val.get("max_script_bytes") {
            if !v.is_null() {
                let n = v
                    .as_u64()
                    .filter(|&n| n > 0)
                    .ok_or_else(|| "max_script_bytes must be a positive integer".to_string())?;
                engine
                    .set_max_script_bytes(n as usize)
                    .map_err(|e| e.to_string())?;
            }
        }
        if let Some(v) = val.get("compile_timeout_ms") {
            if !v.is_null() {
                let ms = v
                    .as_u64()
                    .filter(|&ms| ms > 0)
                    .ok_or_else(|| "compile_timeout_ms must be a positive integer".to_string())?;
                engine
                    .set_compile_timeout_ms(ms)
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok::<_, String>(Box::into_raw(Box::new(SongBoxCodeMode(engine))))
    }));
    match res {
        Ok(Ok(ptr)) => ptr,
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_codemode_create");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_codemode_destroy(engine: *mut SongBoxCodeMode) {
    if !engine.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            drop(Box::from_raw(engine));
        }));
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_codemode_register_symbols(
    engine: *mut SongBoxCodeMode,
    symbols_json: *const c_char,
) -> i32 {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if engine.is_null() {
            return Err("null codemode engine".to_string());
        }
        let s = read_c_str(symbols_json, "symbols_json")?;
        let symbols: Vec<String> = serde_json::from_str(s).map_err(|e| e.to_string())?;
        (*engine).0.register_symbols(symbols);
        Ok::<_, String>(())
    }));
    match res {
        Ok(Ok(())) => 0,
        Ok(Err(e)) => {
            set_last_error(e);
            -1
        }
        Err(_) => {
            set_last_error("panic in songbox_codemode_register_symbols");
            -1
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_codemode_check_and_distill(
    engine: *mut SongBoxCodeMode,
    script_src: *const c_char,
) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if engine.is_null() {
            return Err("null codemode engine".to_string());
        }
        let src = read_c_str(script_src, "script_src")?;
        let diag = (*engine).0.check_and_distill(src).map_err(|e| e.to_string())?;
        serde_json::to_string(&diag).map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_codemode_check_and_distill");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_codemode_run_jit(
    engine: *mut SongBoxCodeMode,
    script_src: *const c_char,
    param: i32,
    fuel_budget: u64,
) -> *mut c_char {
    songbox_codemode_run_jit_with_options(engine, script_src, param, fuel_budget, 0)
}

#[no_mangle]
pub unsafe extern "C" fn songbox_codemode_run_jit_with_options(
    engine: *mut SongBoxCodeMode,
    script_src: *const c_char,
    param: i32,
    fuel_budget: u64,
    epoch_deadline_ms: u64,
) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if engine.is_null() {
            return Err("null codemode engine".to_string());
        }
        let src = read_c_str(script_src, "script_src")?;
        let fuel = if fuel_budget == 0 {
            2_000_000
        } else {
            fuel_budget
        };
        let deadline = if epoch_deadline_ms == 0 {
            None
        } else {
            Some(epoch_deadline_ms)
        };
        let out = (*engine)
            .0
            .run_script_jit_with_options(src, param, fuel, deadline)
            .map_err(|e| e.to_string())?;
        serde_json::to_string(&out).map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_codemode_run_jit_with_options");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_codemode_cached_count(engine: *mut SongBoxCodeMode) -> u64 {
    if engine.is_null() {
        return 0;
    }
    catch_unwind(AssertUnwindSafe(|| (*engine).0.cached_skill_count() as u64)).unwrap_or(0)
}

#[no_mangle]
pub unsafe extern "C" fn songbox_handle_mcp_rpc(
    pool: *mut SongBoxPool,
    skill_dir: *const c_char,
    env_id: u64,
    request_json: *const c_char,
    fuel_budget: u64,
) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        let dir = read_c_str(skill_dir, "skill_dir")?;
        let req = read_c_str(request_json, "request_json")?;
        let fuel = if fuel_budget == 0 {
            None
        } else {
            Some(fuel_budget)
        };
        (*pool)
            .0
            .handle_mcp_rpc(dir, env_id, req, fuel)
            .map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_handle_mcp_rpc");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_handle_mcp_rpc_with_options(
    pool: *mut SongBoxPool,
    skill_dir: *const c_char,
    env_id: u64,
    request_json: *const c_char,
    fuel_budget: u64,
    epoch_deadline_ms: u64,
) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        let dir = read_c_str(skill_dir, "skill_dir")?;
        let req = read_c_str(request_json, "request_json")?;
        let fuel = if fuel_budget == 0 {
            None
        } else {
            Some(fuel_budget)
        };
        let deadline = if epoch_deadline_ms == 0 {
            None
        } else {
            Some(epoch_deadline_ms)
        };
        (*pool)
            .0
            .handle_mcp_rpc_with_options(dir, env_id, req, fuel, deadline)
            .map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_handle_mcp_rpc_with_options");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_pool_metrics(pool: *mut SongBoxPool) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        if pool.is_null() {
            return Err("null pool".to_string());
        }
        let m = (*pool).0.pool_metrics();
        serde_json::to_string(&m).map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_pool_metrics");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_build_env_wasm(
    spec_str: *const c_char,
    opts_json: *const c_char,
) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        let spec = read_c_str(spec_str, "spec_str")?;
        let opts_str = read_c_str(opts_json, "opts_json")?;
        let opts: BuildEnvOptions =
            serde_json::from_str(opts_str).map_err(|e| format!("invalid build opts json: {e}"))?;
        let art = build_env_wasm_from_str(spec, &opts).map_err(|e| e.to_string())?;
        serde_json::to_string(&art).map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_build_env_wasm");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_parse_yaml_to_json(spec_str: *const c_char) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        let spec = read_c_str(spec_str, "spec_str")?;
        let val = parse_yaml_or_json(spec).map_err(|e| e.to_string())?;
        serde_json::to_string(&val).map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_parse_yaml_to_json");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn songbox_render_env_sources(spec_str: *const c_char) -> *mut c_char {
    clear_last_error();
    let res = catch_unwind(AssertUnwindSafe(|| {
        let spec_s = read_c_str(spec_str, "spec_str")?;
        let spec = EnvSpec::from_yaml_or_json(spec_s).map_err(|e| e.to_string())?;
        let sources = spec.render_sources().map_err(|e| e.to_string())?;
        serde_json::to_string(&sources).map_err(|e| e.to_string())
    }));
    match res {
        Ok(Ok(s)) => to_c_string(s),
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("panic in songbox_render_env_sources");
            std::ptr::null_mut()
        }
    }
}
