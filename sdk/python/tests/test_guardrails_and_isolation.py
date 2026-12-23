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
