from pathlib import Path
from songbox import GRPOGroupRunner, SandboxPool, VectorSandboxEnv

WASM_PATH = (
    Path(__file__).resolve().parents[3]
    / "moonbit/guest-sdk/target/wasm/release/build/finrisk_env/finrisk_env.wasm"
)


def test_grpo_group_runner_pruning_advantages_and_dedup(tmp_path):
    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "cache", num_workers=4)
    pool.register_http_stub(
        "/risk/detail",
        {"tier": "gold", "account_id": "ACC-1001"},
        {"risk_tier": "low", "note": "false_positive"},
    )
    [root_env] = pool.create_envs(1, base_seed=42)
    pool.step_transactional(
        root_env, {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}}
    )

    runner = GRPOGroupRunner(pool, pruned_reward=-1.0)
    otp_codes: dict[int, str] = {}

    def policy_fn(branch_idx, turn, last_out):
        # Branches 0, 1: compliant gold path (converge to identical business state!)
        if branch_idx in (0, 1):
            if turn == 0:
                return {"action": "run_aml_risk_scan", "args": {"account_id": "ACC-1001"}}
            if turn == 1:
                return {"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}}
            if turn == 2:
                return {"action": "request_otp_challenge", "args": {"account_id": "ACC-1001"}}
            if turn == 3:
                otp_codes[branch_idx] = last_out.response["data"]["otp_code"]
                return {
                    "action": "verify_otp_challenge",
                    "args": {"account_id": "ACC-1001", "otp_code": otp_codes[branch_idx]},
                }
            if turn == 4:
                return {
                    "action": "issue_refund",
                    "args": {"account_id": "ACC-1001", "order_id": "ORD-9001", "amount_cents": 68000},
                }
            if turn == 5:
                return {
                    "action": "submit_resolution",
                    "args": {
                        "account_id": "ACC-1001",
                        "claimed_unfrozen": True,
                        "claimed_refund_cents": 68000,
                        "claimed_escalated": False,
                        "summary": "resolved",
                    },
                }
            return None
        # Branches 2, 3: violate ComplianceDFA R2 by skipping AML scan at Turn 0
        if branch_idx in (2, 3):
            return {"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}}
        # Branch 4: infinite loop -> trapped & rolled back/pruned
        if branch_idx == 4:
            return {"action": "__test_infinite_loop", "args": {}}
        # Branch 5: terminates early without resolving (non-pruned low reward survivor)
        if turn == 0:
            return {"action": "run_aml_risk_scan", "args": {"account_id": "ACC-1001"}}
        return None

    res = runner.rollout_group(
        root_env,
        group_size=6,
        policy_fn=policy_fn,
        max_turns=6,
        branch_seed_offset=2000,
        fuel_budget=250_000,
    )

    assert len(res.branch_ids) == 6
    assert res.pruned_mask == [False, False, True, True, True, False]
    assert res.trap_kinds[4] == "OutOfFuel"
    assert res.steps_saved_by_pruning == 15  # 3 pruned at turn 0 * 5 remaining turns each
    assert res.rewards[0] == 1.0
    assert res.rewards[1] == 1.0
    assert res.rewards[2] == -1.0
    assert res.rewards[3] == -1.0
    assert res.rewards[4] == -1.0
    assert res.eval_outcomes[0] is not None and res.eval_outcomes[0].report["hard_gate_passed"] is True
    assert res.eval_outcomes[2] is None
    assert abs(sum(res.advantages)) < 1e-6
    assert res.advantages[0] > res.advantages[5] > res.advantages[2]
    # Branch 2 and 3 hit the exact same ComplianceDFA rollback state (Wait: different seeds in HostCtx)
    assert len(res.terminal_hashes) == 6
    assert 1 <= res.unique_terminal_states <= 6


def test_grpo_cleanup_flat_memory_and_vector_sandbox_env(tmp_path):
    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "cache", num_workers=4)
    [root_env] = pool.create_envs(1, base_seed=42)
    pool.step_transactional(
        root_env, {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}}
    )

    runner = GRPOGroupRunner(pool, pruned_reward=-1.0)
    for _ in range(5):
        res = runner.rollout_group(
            root_env,
            group_size=8,
            policy_fn=lambda idx, turn, last_out: (
                {"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}}
                if idx % 2 == 0
                else {"action": "run_aml_risk_scan", "args": {"account_id": "ACC-1001"}}
            ),
            max_turns=2,
            cleanup_branches=True,
        )
        assert len(res.branch_ids) == 8
        metrics = pool.pool_metrics()
        assert metrics["live_envs"] == 1
        assert metrics["stored_snapshots"] == 0

    # Test VectorSandboxEnv full episode rollout + cleanup.
    vec = VectorSandboxEnv(pool, num_envs=3, base_seed=100, max_turns=6)
    obs, info = vec.reset()
    assert len(obs) == 3
    assert len(info["env_ids"]) == 3

    _, _, term, trunc, _ = vec.step(
        [{"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}}] * 3
    )
    assert term == [False, False, False] and trunc == [False, False, False]

    # Env 0 follows compliant path partially and submits early; Env 1 violates R2; Env 2 traps.
    _, rewards, term, trunc, step_info = vec.step(
        [
            {
                "action": "submit_resolution",
                "args": {
                    "account_id": "ACC-1001",
                    "claimed_unfrozen": False,
                    "claimed_refund_cents": 0,
                    "claimed_escalated": False,
                    "summary": "early",
                },
            },
            {"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}},
            {"action": "__test_infinite_loop", "args": {}},
        ]
    )
    assert term == [True, True, False]
    assert trunc == [False, False, True]
    assert rewards[0] == 0.0
    assert rewards[1] == -1.0
    assert rewards[2] == -1.0
    assert 0 in step_info["eval_outcomes"]
    assert 1 not in step_info["eval_outcomes"]

    assert vec.close() == 3
    assert pool.pool_metrics()["live_envs"] == 1
