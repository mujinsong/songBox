from pathlib import Path
import pytest
from songbox import SandboxPool

ROOT = Path(__file__).resolve().parents[3]
WASM_PATH = ROOT / "moonbit/guest-sdk/target/wasm/release/build/finrisk_env/finrisk_env.wasm"


@pytest.fixture
def pool(tmp_path):
    return SandboxPool(
        WASM_PATH,
        cache_dir=tmp_path / "cache",
        num_workers=4,
        max_memory_bytes=2 * 1024 * 1024,
    )


def test_fuel_fuse_and_transactional_rollback(pool):
    [attacker, healthy] = pool.create_envs(2, base_seed=33)
    pool.step_transactional(
        attacker, {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}}
    )
    pre_hash = pool.state_hash(attacker)

    trap = pool.step_transactional(
        attacker,
        {"action": "__test_infinite_loop", "args": {}},
        fuel_budget=50_000,
    )
    assert trap.trap_kind == "OutOfFuel"
    assert trap.rolled_back is True
    assert pool.state_hash(attacker) == pre_hash
    assert pool.drain_outbox(attacker) == []

    # Healthy tenant continues unaffected right after malicious trap!
    ok = pool.step_transactional(
        healthy, {"action": "lookup_customer", "args": {"user_id": "USR-1001"}}
    )
    assert ok.status == 0
    assert ok.trap_kind is None


def test_epoch_wall_clock_fuse(pool):
    [env_id] = pool.create_envs(1, base_seed=44)
    trap = pool.step_transactional(
        env_id,
        {"action": "__test_infinite_loop", "args": {}},
        fuel_budget=500_000_000_000,
        epoch_deadline_ms=30,
    )
    assert trap.trap_kind == "EpochTimeout"
    assert trap.rolled_back is True


def test_memory_page_hard_cap(pool):
    [env_id] = pool.create_envs(1, base_seed=55)
    pre_hash = pool.state_hash(env_id)
    bomb = pool.step_transactional(
        env_id,
        {"action": "__test_memory_bomb", "args": {"megabytes": 16}},
        fuel_budget=5_000_000,
    )
    assert bomb.trap_kind is not None
    assert bomb.rolled_back is True
    assert pool.state_hash(env_id) == pre_hash


def test_strict_low_fuel_budget_not_clamped(pool):
    [env_id] = pool.create_envs(1, base_seed=66)
    pre_hash = pool.state_hash(env_id)
    trap = pool.step_transactional(
        env_id,
        {"action": "lookup_customer", "args": {"user_id": "USR-1001"}},
        fuel_budget=1_000,
    )
    assert trap.trap_kind == "OutOfFuel"
    assert trap.rolled_back is True
    assert trap.fuel_consumed <= 1_000
    assert pool.state_hash(env_id) == pre_hash


def test_round12_anti_jailbreak_codemode_limits_path_traversal_and_cache_perms(tmp_path):
    import os
    import shutil
    import stat
    from songbox import CodeModeEngine

    cache_dir = tmp_path / "secure_pool_cache"
    pool = SandboxPool(WASM_PATH, cache_dir=cache_dir, num_workers=2)
    assert stat.S_IMODE(os.stat(cache_dir).st_mode) == 0o700

    [e0] = pool.create_envs(1, base_seed=121)
    assert pool.write_memfs(e0, "../../../../etc/passwd", b"guest-virtual-only") is True
    assert pool.read_memfs(e0, "../../../../etc/passwd") == b"guest-virtual-only"
    assert Path("/etc/passwd").read_bytes() != b"guest-virtual-only"

    ws_src = ROOT / "moonbit/codemode-workspace"
    ws_copy = tmp_path / "ws12"
    shutil.copytree(
        ws_src,
        ws_copy,
        ignore=shutil.ignore_patterns("target", "_build"),
    )
    fake_moon = tmp_path / "fake_moon.sh"
    fake_moon.write_text("#!/bin/sh\nsleep 15\n", encoding="utf-8")
    os.chmod(fake_moon, 0o755)

    cm_cache = tmp_path / "secure_cm_cache"
    cm = CodeModeEngine(
        ws_copy,
        cache_dir=cm_cache,
        moon_bin=str(fake_moon),
        max_script_bytes=256,
        compile_timeout_ms=150,
    )
    assert stat.S_IMODE(os.stat(cm_cache).st_mode) == 0o700
    assert stat.S_IMODE(os.stat(cm_cache / "skills").st_mode) == 0o700

    big_src = "x" * 512
    big_diag = cm.check_and_distill(big_src)
    assert big_diag.ok is False and "[LIMIT]" in big_diag.compact_prompt
    big_res = cm.run_script_jit(big_src, param=0, fuel_budget=100_000)
    assert big_res.ok is False and big_res.trap_kind == "ScriptTooLarge"

    hang_res = cm.run_script_jit("pub fn skill_run(x : Int32) -> Int32 { x }\n", param=0)
    assert hang_res.ok is False and hang_res.trap_kind == "CompileTimeout"

    wf = cm.run_atomic_workflow(
        pool,
        e0,
        "pub fn skill_run(x : Int32) -> Int32 { x }\n",
        lambda _r: [],
    )
    assert wf["ok"] is False and wf["stage"] == "static_check"
    assert wf["rolled_back"] is False
    assert "[TIMEOUT]" in wf["diagnostics"].compact_prompt
