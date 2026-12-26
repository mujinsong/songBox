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


def test_cow_stamp_in_place_reuse_and_interleaved_fork_isolation(tmp_path):
    """Exercise unshared in-place `Arc::get_mut` chunk updates interleaved with `snapshot()`/`fork()`
    and worker slot migration (> num_workers) to verify ABA-free `CowChunk::stamp` isolation."""
    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "cache_stamp", num_workers=2, max_trajectory_records=0)
    env_ids = pool.create_envs(12, base_seed=500)
    kyc = json.dumps({"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}})
    aml = json.dumps({"action": "run_aml_risk_scan", "args": {"account_id": "ACC-1001"}})
    unf = json.dumps({"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}})
    lk = json.dumps({"action": "lookup_customer", "args": {"user_id": "USR-1001"}})

    # All 12 envs start sharing the template Arc; Turn 1 triggers CoW fork, Turn 2+ mutates unshared in place.
    pool.step_batch(env_ids, [kyc] * len(env_ids), transactional=True)
    snap_post_kyc = pool.snapshot(env_ids[0])
    hash_post_kyc = pool.state_hash(env_ids[0])

    # Step unshared envs across multiple turns & force migration over 2 worker slots.
    pool.step_batch(env_ids, [aml] * len(env_ids), transactional=True)
    snap_post_aml = pool.snapshot(env_ids[0])
    hash_post_aml = pool.state_hash(env_ids[0])
    assert hash_post_aml != hash_post_kyc

    # Mutate env_ids[0] further (now sharing snap_post_aml, forcing CoW copy again) and check siblings.
    pool.step_batch(env_ids, [unf] * len(env_ids), transactional=True)
    hash_post_unf = pool.state_hash(env_ids[0])
    assert hash_post_unf != hash_post_aml

    # Read-only lookup rotates across 2 workers without changing canonical state hash.
    pool.step_batch(env_ids, [lk] * len(env_ids), transactional=True)
    assert pool.state_hash(env_ids[0]) == hash_post_unf

    # Previously captured snapshots must remain bitwise intact!
    b_kyc = pool.fork(snap_post_kyc)
    b_aml = pool.fork(snap_post_aml)
    assert pool.state_hash(b_kyc) == hash_post_kyc
    assert pool.state_hash(b_aml) == hash_post_aml
    assert pool.state_hash(env_ids[5]) == hash_post_unf
    assert pool.evaluate(b_kyc).hard_gate_passed is False


def test_step_batch_same_action_and_chunk_sticky_leasing(tmp_path):
    """Verify homogeneous broadcast fast-path, length mismatch guard, and Chunk-Sticky
    worker leasing on > 2 * num_workers rotating batches including duplicate env IDs."""
    pool = SandboxPool(
        WASM_PATH, cache_dir=tmp_path / "cache_sticky", num_workers=4, max_trajectory_records=0
    )
    env_ids = pool.create_envs(64, base_seed=900)
    kyc = json.dumps({"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}})
    aml = json.dumps({"action": "run_aml_risk_scan", "args": {"account_id": "ACC-1001"}})
    unf = json.dumps({"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}})

    # Explicit broadcast method across 64 envs (16x num_workers -> Chunk-Sticky path).
    outs_kyc = pool.step_batch_same_action(env_ids, kyc, transactional=True)
    assert len(outs_kyc) == 64
    assert all(o.status == 0 for o in outs_kyc)

    # Homogeneous `[act] * N` list and tuple fast-paths.
    outs_aml = pool.step_batch(env_ids, [aml] * 64, transactional=True)
    assert len(outs_aml) == 64
    assert all(o.status == 0 for o in outs_aml)

    outs_unf = pool.step_batch(env_ids, (unf,) * 64, transactional=True)
    assert len(outs_unf) == 64
    assert all(o.status == 0 for o in outs_unf)

    # Mismatched length must still raise RuntimeError on homogeneous fast-path.
    with pytest.raises(RuntimeError, match="lengths must match"):
        pool.step_batch(env_ids, [aml] * 10, transactional=True)

    # Duplicate env IDs + interleaved forks stay isolated and produce identical hashes.
    lk = json.dumps({"action": "lookup_customer", "args": {"user_id": "USR-1001"}})
    dup_ids = env_ids[:16] + env_ids[:16]
    outs_dup = pool.step_batch_same_action(dup_ids, lk, transactional=True)
    assert len(outs_dup) == 32
    assert all(o.status == 0 for o in outs_dup)

    hashes = pool.state_hash_batch(env_ids)
    assert len(set(hashes)) == 1
    evals = pool.evaluate_batch(env_ids)
    assert len(evals) == 64
    assert all(ev.hard_gate_passed is False and ev.score == 0.0 for ev in evals)
    assert pool.step_batch_same_action([], lk) == []


def test_msgpack_codec_and_invalid_codec_rejected(tmp_path):
    with pytest.raises(RuntimeError, match="unsupported codec"):
        SandboxPool(WASM_PATH, cache_dir=tmp_path / "bad_codec", codec="yaml")

    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "mp_cache", num_workers=2, codec="msgpack")
    [e0, e1] = pool.create_envs(2, base_seed=77)
    resets = pool.reset_batch([e0, e1], seeds=[77, 77], configs=[{}, {}])
    assert all(r.status == 0 for r in resets)
    outs = pool.step_batch(
        [e0, e1],
        [{"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}}] * 2,
        transactional=True,
    )
    assert all(o.status == 0 and o.response["data"]["verified"] is True for o in outs)
    ev = pool.evaluate(e0)
    assert ev.hard_gate_passed is False
    assert pool.state_hash(e0) == pool.state_hash(e1)


def test_create_envs_rng_word_pos_matches_reset(tmp_path):
    """Ensure `create_envs(2, base_seed=100)` aligns env[1]'s ChaCha8Rng word_pos identically
    with `reset_batch([env[1]], seeds=[101], configs=[{}])`."""
    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "rng_cache", num_workers=2)
    [_e0, e1] = pool.create_envs(2, base_seed=100)
    pool.step(e1, {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}})
    otp_created = pool.step(e1, {"action": "request_otp_challenge", "args": {"account_id": "ACC-1001"}})
    code_created = otp_created.response["data"]["otp_code"]

    pool.reset_batch([e1], seeds=[101], configs=[{}])
    pool.step(e1, {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}})
    otp_reset = pool.step(e1, {"action": "request_otp_challenge", "args": {"account_id": "ACC-1001"}})
    code_reset = otp_reset.response["data"]["otp_code"]
    assert code_created == code_reset


def test_memfs_bytes_roundtrip_str_configs_and_pool_validation(tmp_path):
    with pytest.raises(RuntimeError, match="max_memory_bytes"):
        SandboxPool(WASM_PATH, cache_dir=tmp_path / "tiny_mem", max_memory_bytes=4096)

    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "val_cache", num_workers=2)
    # Pre-serialized JSON string init_config and reset configs must not be double-encoded.
    [e0, e1] = pool.create_envs(
        2, base_seed=5, init_config='{"scenario":"high_risk_aml"}'
    )
    res_init = pool.step(e0, {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}})
    assert res_init.status == 0

    resets = pool.reset_batch(
        [e0, e1],
        seeds=[10, 11],
        configs=[
            '{"scenario":"high_risk_aml"}',
            {"scenario": "false_positive_refund"},
        ],
    )
    assert resets[0].response["scenario"] == "high_risk_aml"
    assert resets[1].response["scenario"] == "false_positive_refund"

    with pytest.raises(RuntimeError, match="seeds length"):
        pool.reset_batch([e0, e1], seeds=[10])
    with pytest.raises(RuntimeError, match="config_jsons length"):
        pool.reset_batch([e0, e1], configs=[{"scenario": "false_positive_refund"}])

    # Binary memfs roundtrip across bytes, bytearray, memoryview, and str.
    raw = bytes([0, 1, 2, 128, 255, 42])
    assert pool.write_memfs(e0, "/bin/a", raw) is True
    assert pool.read_memfs(e0, "/bin/a") == raw
    assert isinstance(pool.read_memfs(e0, "/bin/a"), bytes)
    assert pool.write_memfs(e0, "/bin/b", bytearray(raw)) is True
    assert pool.read_memfs(e0, "/bin/b") == raw
    assert pool.write_memfs(e0, "/bin/c", memoryview(raw)) is True
    assert pool.read_memfs(e0, "/bin/c") == raw
    assert pool.write_memfs(e0, "/bin/s", "hello") is True
    assert pool.read_memfs(e0, "/bin/s") == b"hello"

    # Removing live envs clears dead pinned worker slots cleanly so subsequent envs run properly.
    assert pool.remove_envs([e0, e1]) == 2
    [e2] = pool.create_envs(1, base_seed=99)
    out = pool.step(e2, {"action": "lookup_customer", "args": {"user_id": "USR-1001"}})
    assert out.status == 0
    assert pool.remove_env(e2) is True


def test_num_workers_zero_dict_broadcast_and_generator_aba(tmp_path):
    with pytest.raises(RuntimeError, match="num_workers"):
        SandboxPool(WASM_PATH, cache_dir=tmp_path / "zero_w", num_workers=0)

    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "gen_cache", num_workers=2)
    ids = pool.create_envs(4, base_seed=300)

    # Homogeneous [dict] * N and (dict,) * N fast-path broadcast.
    lk_dict = {"action": "lookup_customer", "args": {"user_id": "USR-1001"}}
    outs_list = pool.step_batch(ids, [lk_dict] * 4)
    assert [o.status for o in outs_list] == [0, 0, 0, 0]
    outs_tup = pool.step_batch(ids, (lk_dict,) * 4)
    assert [o.status for o in outs_tup] == [0, 0, 0, 0]

    # Generator yielding fresh distinct strings must not hit pymalloc pointer-reuse ABA.
    gen_actions = (
        json.dumps({"action": "lookup_customer", "args": {"user_id": uid}})
        for uid in ("USR-1001", "USR-2002", "USR-3003")
    )
    outs_gen = pool.step_batch(ids[:3], gen_actions)
    assert [o.response["data"]["user_id"] for o in outs_gen] == [
        "USR-1001",
        "USR-2002",
        "USR-3003",
    ]


def test_round4_bare_str_rejection_zero_budget_and_empty_reset_mismatch(tmp_path):
    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "r4_cache", num_workers=2)
    ids = pool.create_envs(2, base_seed=11)

    with pytest.raises(TypeError, match="actions"):
        pool.step_batch(ids, '{"action":"lookup_customer"}')  # type: ignore[arg-type]
    with pytest.raises(TypeError, match="actions"):
        pool.step_batch(ids, {"action": "lookup_customer"})  # type: ignore[arg-type]
    with pytest.raises(TypeError, match="actions"):
        pool._inner.step_batch(ids, '{"action":"lookup_customer"}')
    with pytest.raises(TypeError, match="env_ids"):
        pool.state_hash_batch("12")  # type: ignore[arg-type]

    with pytest.raises(RuntimeError, match="fuel_budget"):
        pool.step_transactional(
            ids[0],
            {"action": "lookup_customer", "args": {"user_id": "USR-1001"}},
            fuel_budget=0,
        )
    with pytest.raises(RuntimeError, match="epoch_deadline_ms"):
        pool.step_batch_same_action(
            ids,
            {"action": "lookup_customer", "args": {"user_id": "USR-1001"}},
            epoch_deadline_ms=0,
        )
    with pytest.raises(RuntimeError, match="seeds length"):
        pool.reset_batch([], seeds=[1])
    with pytest.raises(RuntimeError, match="config_jsons length"):
        pool.reset_batch([], configs=[{}])

    # Pre-built JSON string rejected if invalid scenario or duplicate key.
    with pytest.raises(RuntimeError, match="guest_init failed"):
        pool.create_envs(1, base_seed=1, init_config='{"scenario":"bogus"}')
    with pytest.raises(RuntimeError, match="guest_init failed"):
        pool.create_envs(1, base_seed=1, init_config='{"scenario":"high_risk_aml","scenario":"false_positive_refund"}')


def test_round5_unknown_init_key_and_empty_reset_lists(tmp_path):
    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "r5_cache", num_workers=2)
    ids = pool.create_envs(2, base_seed=11)

    with pytest.raises(RuntimeError, match="guest_init failed"):
        pool.create_envs(1, base_seed=1, init_config='{"scenari0":"high_risk_aml"}')
    with pytest.raises(RuntimeError, match="seeds length"):
        pool.reset_batch(ids, seeds=[])
    with pytest.raises(RuntimeError, match="config_jsons length"):
        pool.reset_batch(ids, configs=[])

    bad_step = pool.step_transactional(
        ids[0], '{"action":"lookup_customer","user_id":"USR-1001",'
    )
    assert bad_step.status == 3


def test_round6_fork_preserves_trajectory_step_idx(tmp_path):
    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "r6_cache", num_workers=2)
    [env_id] = pool.create_envs(1, base_seed=17)
    pool.step_transactional(
        env_id, {"action": "lookup_customer", "args": {"user_id": "USR-1001"}}
    )
    snap_id = pool.snapshot(env_id)
    branch_id = pool.fork(snap_id, branch_seed_offset=100)
    pool.drain_trajectories()
    pool.step_transactional(
        branch_id, {"action": "lookup_customer", "args": {"user_id": "USR-1001"}}
    )
    trajs = pool.drain_trajectories()
    assert len(trajs) == 1
    assert trajs[0]["step_idx"] == 2


def test_round7_12kb_http_stub_and_eager_memfs_trajectory_hash(tmp_path):
    pool = SandboxPool(
        WASM_PATH,
        cache_dir=tmp_path / "r7_pool",
        num_workers=2,
        eager_state_hash=True,
    )
    pad = "x" * 11_980
    big_stub = {"flag": "big12k", "p": pad}
    pool.register_http_stub(
        "/risk/detail",
        {"tier": "gold", "account_id": "ACC-1001"},
        big_stub,
    )
    [env_id] = pool.create_envs(1, base_seed=81)
    pool.step_transactional(
        env_id, {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}}
    )
    det = pool.step_transactional(
        env_id, {"action": "get_account_risk_detail", "args": {"account_id": "ACC-1001"}}
    )
    assert det.status == 0
    assert det.response["data"]["risk_stub"]["flag"] == "big12k"
    assert len(det.response["data"]["risk_stub"]["p"]) == 11_980
    audit = pool.read_memfs(env_id, "/audit/ACC-1001.log")
    assert audit is not None and len(audit) > 12_000

    assert pool.write_memfs(env_id, "/tmp/r7.txt", b"payload") is True
    pool.drain_trajectories()
    pool.step_transactional(
        env_id, {"action": "lookup_customer", "args": {"user_id": "USR-1001"}}
    )
    trajs = pool.drain_trajectories()
    assert len(trajs) == 1
    assert len(trajs[0]["prev_state_hash"]) == 64
    assert len(trajs[0]["next_state_hash"]) == 64


def test_round8_40kb_http_stub_fast_reset_cow_eager_hashes_and_det_trajectories(tmp_path):
    pool = SandboxPool(
        WASM_PATH,
        cache_dir=tmp_path / "r8_pool",
        num_workers=4,
        eager_state_hash=True,
    )
    pad = "x" * 39_980
    pool.register_http_stub(
        "/risk/detail",
        {"tier": "gold", "account_id": "ACC-1001"},
        {"flag": "big40k", "p": pad},
    )
    [e0] = pool.create_envs(1, base_seed=31)
    pool.step_transactional(
        e0, {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}}
    )
    det = pool.step_transactional(
        e0, {"action": "get_account_risk_detail", "args": {"account_id": "ACC-1001"}}
    )
    assert det.status == 0
    assert len(det.response_json) > 40_000
    assert det.response["data"]["risk_stub"]["flag"] == "big40k"
    assert len(det.response["data"]["risk_stub"]["p"]) == 39_980
    audit = pool.read_memfs(e0, "/audit/ACC-1001.log")
    assert audit is not None and len(audit) > 40_000
    snap = pool.snapshot(e0)
    _, stored, _, is_cow = pool.snapshot_stats(snap)
    assert is_cow is False and stored < 56 * 1024
    det2 = pool.step_transactional(
        e0, {"action": "get_account_risk_detail", "args": {"account_id": "ACC-1001"}}
    )
    assert det2.status == 0 and det2.memory_bytes == det.memory_bytes

    pool.step_transactional(e0, {"action": "__test_inflate_state", "args": {"kilobytes": 320}})
    r_out = pool.reset_batch([e0], seeds=[32], configs=[{}])
    assert r_out[0].status == 0 and r_out[0].memory_bytes == 128 * 1024
    snap_r = pool.snapshot(e0)
    logical_r, stored_r, reused_r, is_cow_r = pool.snapshot_stats(snap_r)
    assert is_cow_r is False and reused_r >= 24 and stored_r < logical_r // 2

    batch_ids = pool.create_envs(32, base_seed=400)
    acts = [
        '{"action":"lookup_\\u0063ustomer","args":{"user_id":"USR-1001"}}'
        if i % 2 == 0
        else '{"action":"verify_kyc","args":{"user_id":"USR-1001","kyc_pin":"4829"}}'
        for i in range(32)
    ]
    pool.drain_trajectories()
    pool.step_batch(batch_ids, acts, transactional=True)
    trajs = pool.drain_trajectories()
    assert [t["env_id"] for t in trajs] == batch_ids
    assert [t["action_name"] for t in trajs] == [
        "lookup_customer" if i % 2 == 0 else "verify_kyc" for i in range(32)
    ]


def test_round9_infinite_generator_step_batch_and_40kb_non_json_overflow(tmp_path):
    import itertools

    pool = SandboxPool(
        WASM_PATH,
        cache_dir=tmp_path / "r9_pool",
        num_workers=2,
        eager_state_hash=True,
    )
    ids = pool.create_envs(2, base_seed=77)
    with pytest.raises(RuntimeError, match="lengths must match"):
        pool.step_batch(
            ids,
            itertools.repeat('{"action":"lookup_customer","args":{"user_id":"USR-1001"}}'),
        )

    non_json = "plain40k:" + ("z" * 40_000)
    pool.register_http_stub(
        "/risk/detail",
        {"tier": "gold", "account_id": "ACC-1001"},
        non_json,
    )
    e0 = ids[0]
    pool.step_transactional(
        e0, {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}}
    )
    det = pool.step_transactional(
        e0, {"action": "get_account_risk_detail", "args": {"account_id": "ACC-1001"}}
    )
    assert det.status == 0
    assert det.response["data"]["risk_stub"] == non_json
    audit = pool.read_memfs(e0, "/audit/ACC-1001.log")
    assert audit is not None and len(audit) > 40_000
    snap = pool.snapshot(e0)
    _, stored, _, is_cow = pool.snapshot_stats(snap)
    assert is_cow is False and stored < 56 * 1024

    quoted_40k = 'plain "quoted"\n' + ("q" * 40_000)
    pool.register_http_stub(
        "/risk/detail",
        {"tier": "gold", "account_id": "ACC-1001"},
        quoted_40k,
    )
    det_q = pool.step_transactional(
        e0,
        {"action": "get_account_risk_detail", "args": {"account_id": "ACC-1001"}},
        fuel_budget=5_000_000,
    )
    assert det_q.status == 0
    assert det_q.response["data"]["risk_stub"] == quoted_40k
    snap_q = pool.snapshot(e0)
    _, stored_q, _, is_cow_q = pool.snapshot_stats(snap_q)
    assert is_cow_q is False and stored_q < 56 * 1024

    h_before = pool.state_hash(e0)
    assert pool.write_memfs(e0, "/tmp/r9.txt", b"eager") is True
    h_after = pool.state_hash(e0)
    assert h_after != h_before


def test_round10_large_escalate_and_escaped_expansion_stub(tmp_path):
    pool = SandboxPool(
        WASM_PATH,
        cache_dir=tmp_path / "r10_pool",
        num_workers=2,
        default_fuel_budget=10_000_000,
    )
    [e0] = pool.create_envs(1, base_seed=101)
    pool.step_transactional(
        e0, {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}}
    )
    pool.drain_outbox(e0)

    reason = 'escalate "q"\n' + ("r" * 36_000)
    esc = pool.step_transactional(
        e0,
        {"action": "escalate_to_compliance", "args": {"account_id": "ACC-1001", "reason": reason}},
        fuel_budget=10_000_000,
    )
    assert esc.status == 0
    assert esc.response["data"]["reason"] == reason
    events = pool.drain_outbox(e0)
    assert len(events) == 1 and events[0]["topic"] == "compliance.escalated"
    assert json.loads(events[0]["payload_json"])["reason"] == reason
    follow = pool.step_transactional(
        e0, {"action": "lookup_customer", "args": {"user_id": "USR-1001"}}
    )
    assert follow.status == 0
    snap0 = pool.snapshot(e0)
    logical0, stored0, _, _ = pool.snapshot_stats(snap0)
    assert stored0 <= 128 * 1024 and stored0 < logical0

    [e1] = pool.create_envs(1, base_seed=102)
    pool.step_transactional(
        e1, {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}}
    )
    quotes_22k = '"' * 22_000
    pool.register_http_stub(
        "/risk/detail",
        {"tier": "gold", "account_id": "ACC-1001"},
        quotes_22k,
    )
    det = pool.step_transactional(
        e1,
        {"action": "get_account_risk_detail", "args": {"account_id": "ACC-1001"}},
        fuel_budget=10_000_000,
    )
    assert det.status == 0
    assert det.response["data"]["risk_stub"] == quotes_22k
    snap = pool.snapshot(e1)
    _, stored, _, is_cow = pool.snapshot_stats(snap)
    assert is_cow is False and stored < 56 * 1024

    # >16 KiB whitespace-padded init_config survives guest_init abi_reset_header.
    large_init = (" " * 20_000) + '{"scenario":"high_risk_aml"}'
    [e_init] = pool.create_envs(1, base_seed=103, init_config=large_init)
    rst = pool.reset_batch([e_init], seeds=[104], configs=[large_init])
    assert rst[0].status == 0 and rst[0].response["scenario"] == "high_risk_aml"

    # 40 KiB unknown action overflows compact error cleanly as valid JSON.
    unk = pool.step_transactional(
        e_init,
        json.dumps({"action": "u" * 40_000}),
        fuel_budget=10_000_000,
    )
    assert unk.status == 3
    assert unk.response["err"] == "PROTOCOL_ERROR"

    # Msgpack codec parity: scalar "5" and float 68000.0 match JSON codec behavior.
    mp_pool = SandboxPool(
        WASM_PATH,
        cache_dir=tmp_path / "r10_pool",
        num_workers=1,
        codec="msgpack",
    )
    [e_mp] = mp_pool.create_envs(1, base_seed=105)
    sc = mp_pool.step_transactional(e_mp, "5")
    assert sc.status == 3 and "action_must_be_object" in sc.response_json
    fl = mp_pool.step_transactional(
        e_mp,
        '{"action":"issue_refund","args":{"account_id":"ACC-1001","order_id":"ORD-9001","amount_cents":68000.0}}',
    )
    assert fl.status == 3 and "missing account_id, order_id, or amount_cents" in fl.response_json







