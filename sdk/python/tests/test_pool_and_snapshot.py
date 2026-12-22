from pathlib import Path
import json

import pytest
from songbox import SandboxPool

ROOT = Path(__file__).resolve().parents[3]
WASM_PATH = ROOT / "moonbit/guest-sdk/target/wasm/release/build/finrisk_env/finrisk_env.wasm"


@pytest.fixture
def pool(tmp_path):
    return SandboxPool(WASM_PATH, cache_dir=tmp_path / "cache", num_workers=4)


def test_cwasm_cache_and_mutable_globals(pool, tmp_path):
    m1 = pool.pool_metrics()
    assert m1["wasm_bytes_len"] > 20_000
    assert m1["cwasm_bytes_len"] > m1["wasm_bytes_len"]
    assert m1["exported_mut_globals"] >= 1

    # Re-open against same cache_dir & engine config -> cache hit!
    pool2 = SandboxPool(WASM_PATH, cache_dir=tmp_path / "cache", num_workers=4)
    m2 = pool2.pool_metrics()
    assert m2["cwasm_cache_hit"] is True


def test_mcts_snapshot_fork_isolation_and_state_hash_dedup(pool):
    [e0, e1] = pool.create_envs(2, base_seed=7)
    # Path A: lookup_customer -> verify_kyc
    pool.step_batch(
        [e0],
        [{"action": "lookup_customer", "args": {"user_id": "USR-1001"}}],
    )
    pool.step_batch(
        [e0],
        [{"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}}],
    )
    # Path B: verify_kyc -> lookup_customer
    pool.step(e1, {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}})
    pool.step(e1, {"action": "lookup_customer", "args": {"user_id": "USR-1001"}})

    # Canonical state hash is invariant to read-only action ordering & allocator history!
    assert pool.state_hash(e0) == pool.state_hash(e1)

    snap = pool.snapshot(e0)
    b1, b2 = pool.fork_n(snap, 2, branch_seed_offset=100)
    assert pool.state_hash(b1) == pool.state_hash(b2)

    out1 = pool.step(b1, {"action": "run_aml_risk_scan", "args": {"account_id": "ACC-1001"}})
    assert out1.status == 0
    # Forked sibling b2 remains completely untouched!
    assert pool.state_hash(b1) != pool.state_hash(b2)
    assert pool.state_hash(b2) == pool.state_hash(e0)

    # Rollback b1 back to pre-AML snapshot restores exact state hash.
    pool.rollback(b1, snap)
    assert pool.state_hash(b1) == pool.state_hash(e0)


def test_large_state_cow_64kb_page_tier(pool):
    [env_id] = pool.create_envs(1, base_seed=11)
    # Inflate linear memory heap past 256 KiB threshold to activate LargeCowPages tier.
    out = pool.step(env_id, {"action": "__test_inflate_state", "args": {"kilobytes": 320}})
    assert out.status == 0
    assert out.memory_bytes > 256 * 1024

    s_parent = pool.snapshot(env_id)
    logical, stored, reused, is_cow = pool.snapshot_stats(s_parent)
    assert is_cow is True
    assert logical > 256 * 1024
    assert stored > 0
    assert reused == 0

    child = pool.fork(s_parent)
    out_c = pool.step(child, {"action": "lookup_customer", "args": {"user_id": "USR-1001"}})
    assert out_c.status == 0
    s_child = pool.snapshot(child)
    _, child_stored, child_reused, child_is_cow = pool.snapshot_stats(s_child)
    assert child_is_cow is True
    assert child_reused >= 1
    assert child_stored < logical


def test_small_cow_4kb_zero_dedup_and_state_hash_batch(pool):
    [e0, e1] = pool.create_envs(2, base_seed=21)
    # Initial env keeps [0..0x10000] zeroed -> 4 KiB SmallCowChunks dedups zero chunks cleanly.
    s0 = pool.snapshot(e0)
    logical, stored, reused_blocks, is_large_cow = pool.snapshot_stats(s0)
    assert is_large_cow is False
    assert reused_blocks >= 16
    assert stored < logical // 2

    # Parallel batch hash computes lazy OnceLock state hashes cleanly and matches single calls.
    pool.step_batch(
        [e0, e1],
        [
            {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}},
            {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}},
        ],
    )
    batch_hashes = pool.state_hash_batch([e0, e1])
    assert len(batch_hashes) == 2
    assert batch_hashes[0] == batch_hashes[1]
    assert batch_hashes[0] == pool.state_hash(e0)
    assert len(batch_hashes[0]) == 64

