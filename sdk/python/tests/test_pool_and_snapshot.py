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


def test_cross_pool_snapshot_export_import_bitwise_continuation_and_tamper_check(tmp_path):
    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "cache_a", num_workers=2)
    pool.register_http_stub(
        "/risk/detail",
        {"tier": "gold", "account_id": "ACC-1001"},
        {"risk_tier": "low", "note": "portable"},
    )
    [e0] = pool.create_envs(1, base_seed=4242)
    pool.step_transactional(
        e0, {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}}
    )
    pool.step_transactional(
        e0, {"action": "get_account_risk_detail", "args": {"account_id": "ACC-1001"}}
    )
    pool.step_transactional(
        e0, {"action": "run_aml_risk_scan", "args": {"account_id": "ACC-1001"}}
    )
    pool.step_transactional(
        e0, {"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}}
    )

    snap = pool.snapshot(e0)
    blob = pool.export_snapshot(snap)
    assert len(blob) < 48 * 1024  # sparse zero-suppressed < 48 KiB vs 128 KiB logical memory

    pool2 = SandboxPool(WASM_PATH, cache_dir=tmp_path / "cache_b", num_workers=2)
    snap2 = pool2.import_snapshot(blob)
    env1 = pool.fork(snap)
    env2 = pool2.fork(snap2)

    assert pool.state_hash(env1) == pool2.state_hash(env2)
    assert pool.read_memfs(env1, "/audit/ACC-1001.log") == pool2.read_memfs(
        env2, "/audit/ACC-1001.log"
    )
    assert pool.drain_outbox(env1) == pool2.drain_outbox(env2)

    # Verify ChaCha8Rng stream state continues identically across pools!
    otp1 = pool.step_transactional(
        env1, {"action": "request_otp_challenge", "args": {"account_id": "ACC-1001"}}
    )
    otp2 = pool2.step_transactional(
        env2, {"action": "request_otp_challenge", "args": {"account_id": "ACC-1001"}}
    )
    assert otp1.response["data"]["otp_code"] == otp2.response["data"]["otp_code"]
    assert pool.state_hash(env1) == pool2.state_hash(env2)

    # Flip 1 byte and confirm BLAKE3 integrity check rejects corrupted blob.
    tampered = bytearray(blob)
    tampered[len(tampered) // 2] ^= 0x55
    with pytest.raises(RuntimeError):
        pool2.import_snapshot(bytes(tampered))


def test_readonly_evaluate_and_state_hash_preserve_worker_pin(tmp_path):
    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "cache_pin", num_workers=2)
    [e0] = pool.create_envs(1, base_seed=33)
    pool.step_transactional(
        e0, {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}}
    )
    hits0 = pool.telemetry_snapshot()["worker_hot_hits"]
    _ = pool.state_hash(e0)
    _ = pool.evaluate(e0)
    _ = pool.evaluate(e0)
    pool.step_transactional(
        e0, {"action": "lookup_customer", "args": {"user_id": "USR-1001"}}
    )
    hits1 = pool.telemetry_snapshot()["worker_hot_hits"]
    assert hits1 >= hits0 + 4

