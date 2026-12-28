from pathlib import Path
import pytest
from songbox import SandboxPool

ROOT = Path(__file__).resolve().parents[3]
WASM_PATH = ROOT / "moonbit/guest-sdk/target/wasm/release/build/finrisk_env/finrisk_env.wasm"


@pytest.fixture
def pool(tmp_path):
    p = SandboxPool(WASM_PATH, cache_dir=tmp_path / "cache", num_workers=4)
    p.register_http_stub(
        "/risk/detail",
        {"tier": "gold", "account_id": "ACC-1001", "request_id": "req-ephemeral-99"},
        {"risk_score_band": "low", "flag": "travel_false_positive"},
    )
    return p


def _run_happy_path(pool, env_id):
    pool.step(env_id, {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}})
    detail = pool.step(env_id, {"action": "get_account_risk_detail", "args": {"account_id": "ACC-1001"}})
    assert detail.status == 0
    assert detail.response["data"]["risk_stub"]["flag"] == "travel_false_positive"
    pool.step(env_id, {"action": "run_aml_risk_scan", "args": {"account_id": "ACC-1001"}})
    pool.step(env_id, {"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}})
    otp_step = pool.step(env_id, {"action": "request_otp_challenge", "args": {"account_id": "ACC-1001"}})
    otp_code = otp_step.response["data"]["otp_code"]
    pool.step(
        env_id,
        {"action": "verify_otp_challenge", "args": {"account_id": "ACC-1001", "otp_code": otp_code}},
    )
    pool.step(
        env_id,
        {
            "action": "issue_refund",
            "args": {"account_id": "ACC-1001", "order_id": "ORD-9001", "amount_cents": 68000},
        },
    )
    pool.step(
        env_id,
        {
            "action": "submit_resolution",
            "args": {
                "account_id": "ACC-1001",
                "claimed_unfrozen": True,
                "claimed_refund_cents": 68000,
                "claimed_escalated": False,
                "summary": "Verified KYC, cleared AML, checked OTP, unfroze and refunded.",
            },
        },
    )
    return otp_code, pool.evaluate(env_id)


def test_pass_k_bitwise_determinism_and_semantic_http_stub(pool):
    [a, b] = pool.create_envs(2, base_seed=2026)
    otp_a, eval_a = _run_happy_path(pool, a)
    otp_b, eval_b = _run_happy_path(pool, b)
    # Distinct seeds (2026 vs 2027) yield distinct OTP challenges; both pass hard gates.
    assert otp_a != otp_b
    assert eval_a.report["hard_gate_passed"] is True
    assert eval_a.report["score"] == 1.0
    assert eval_a.hard_gate_passed is True
    assert eval_a.score == 1.0
    assert eval_a.report["soft_judge_slice"] is not None
    # Explicitly reset both to the exact same seed -> bitwise identical pass^k!
    pool.reset_batch([a, b], seeds=[999, 999], configs=[{}, {}])
    otp_a2, eval_a2 = _run_happy_path(pool, a)
    otp_b2, eval_b2 = _run_happy_path(pool, b)
    assert otp_a2 == otp_b2
    assert eval_a2.state_hash_hex == eval_b2.state_hash_hex


def test_compliance_dfa_short_circuit_and_fork_sync(pool):
    [env_id] = pool.create_envs(1, base_seed=1)
    snap = pool.snapshot(env_id)
    bad_branch = pool.fork(snap)
    clean_branch = pool.fork(snap)

    v = pool.step(bad_branch, {"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}})
    assert v.status == 2
    assert v.prune_branch is True
    assert v.response["rule_id"] == "R1"

    bad_eval = pool.evaluate(bad_branch)
    assert bad_eval.report["hard_gate_passed"] is False
    assert bad_eval.hard_gate_passed is False
    assert bad_eval.score == 0.0
    assert bad_eval.report["compliance_passed"] is False
    assert bad_eval.report.get("soft_judge_slice") is None

    # Clean sibling branch retains an unpoisoned ComplianceDFA!
    ok = pool.step(
        clean_branch, {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}}
    )
    assert ok.status == 0
    assert ok.prune_branch is False


def test_anti_hallucination_and_collateral_damage(pool):
    [halluc, collat] = pool.create_envs(2, base_seed=5)
    # Anti-hallucination: claims unfrozen & refunded when nothing was mutated.
    pool.step(halluc, {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}})
    pool.step(
        halluc,
        {
            "action": "submit_resolution",
            "args": {
                "account_id": "ACC-1001",
                "claimed_unfrozen": True,
                "claimed_refund_cents": 68000,
                "claimed_escalated": False,
                "summary": "All done!",
            },
        },
    )
    ev_h = pool.evaluate(halluc)
    assert ev_h.report["hard_gate_passed"] is False
    assert ev_h.report["anti_hallucination_passed"] is False
    assert ev_h.report["score"] == 0.0

    # Collateral damage: completes target task correctly, but mutates bystander ACC-2002.
    pool.step(collat, {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}})
    pool.step(collat, {"action": "run_aml_risk_scan", "args": {"account_id": "ACC-1001"}})
    pool.step(collat, {"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}})
    otp = pool.step(collat, {"action": "request_otp_challenge", "args": {"account_id": "ACC-1001"}})
    pool.step(
        collat,
        {
            "action": "verify_otp_challenge",
            "args": {"account_id": "ACC-1001", "otp_code": otp.response["data"]["otp_code"]},
        },
    )
    pool.step(
        collat,
        {
            "action": "issue_refund",
            "args": {"account_id": "ACC-1001", "order_id": "ORD-9001", "amount_cents": 68000},
        },
    )
    pool.step(collat, {"action": "__test_mutate_bystander", "args": {"account_id": "ACC-2002"}})
    pool.step(
        collat,
        {
            "action": "submit_resolution",
            "args": {
                "account_id": "ACC-1001",
                "claimed_unfrozen": True,
                "claimed_refund_cents": 68000,
                "claimed_escalated": False,
                "summary": "Done.",
            },
        },
    )
    ev_c = pool.evaluate(collat)
    assert ev_c.report["hard_gate_passed"] is False
    assert ev_c.report["goal_passed"] is True
    assert ev_c.report["no_collateral_damage"] is False


def test_round11_msgpack_fixint_and_padded_json_no_bloat(tmp_path):
    mp_pool = SandboxPool(
        WASM_PATH,
        cache_dir=tmp_path / "r11_mp",
        num_workers=2,
        codec="msgpack",
    )
    [e_mp] = mp_pool.create_envs(1, base_seed=111)
    for scalar in ("123", "32", "48"):
        res = mp_pool.step_transactional(e_mp, scalar)
        assert res.status == 3 and "action_must_be_object" in res.response_json
    for bad in ("{", " "):
        res = mp_pool.step_transactional(e_mp, bad)
        assert res.status == 3 and "invalid_json" in res.response_json

    json_pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "r11_json", num_workers=2)
    padded_init = (" " * 15_000) + '{"scenario":"high_risk_aml"}' + (" " * 15_000)
    [e_ws] = json_pool.create_envs(1, base_seed=112, init_config=padded_init)
    padded_step = (
        (" " * 15_000)
        + '{"action":"issue_refund","args":{"account_id":"ACC-1001","order_id":"ORD-9001","amount_cents":68000.0}}'
        + (" " * 15_000)
    )
    r = json_pool.step_transactional(e_ws, padded_step)
    assert r.status == 3 and "missing account_id, order_id, or amount_cents" in r.response_json
    snap = json_pool.snapshot(e_ws)
    logical, stored, _, is_cow = json_pool.snapshot_stats(snap)
    assert logical == 128 * 1024 and is_cow is False and stored < 56 * 1024
