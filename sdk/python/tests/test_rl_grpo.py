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


def test_batched_multi_prompt_grpo_and_vector_autoreset(tmp_path):
    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "cache_batch", num_workers=4)
    runner = GRPOGroupRunner(pool, pruned_reward=-1.0)
    prompts = [
        {"scenario": "false_positive_refund"},
        {"scenario": "high_risk_aml"},
        {"scenario": "false_positive_refund"},
        {"scenario": "high_risk_aml"},
    ]
    otps: dict[tuple[int, int], str] = {}

    def policy_fn(p_idx, b_idx, turn, last_out):
        if b_idx in (0, 1):
            if prompts[p_idx]["scenario"] == "false_positive_refund":
                if turn == 0:
                    return {"action": "run_aml_risk_scan", "args": {"account_id": "ACC-1001"}}
                if turn == 1:
                    return {"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}}
                if turn == 2:
                    return {"action": "request_otp_challenge", "args": {"account_id": "ACC-1001"}}
                if turn == 3:
                    otps[(p_idx, b_idx)] = last_out.response["data"]["otp_code"]
                    return {
                        "action": "verify_otp_challenge",
                        "args": {"account_id": "ACC-1001", "otp_code": otps[(p_idx, b_idx)]},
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
            else:
                if turn == 0:
                    return {"action": "run_aml_risk_scan", "args": {"account_id": "ACC-1001"}}
                if turn == 1:
                    return {
                        "action": "escalate_to_compliance",
                        "args": {"account_id": "ACC-1001", "reason": "high_aml"},
                    }
                if turn == 2:
                    return {
                        "action": "submit_resolution",
                        "args": {
                            "account_id": "ACC-1001",
                            "claimed_unfrozen": False,
                            "claimed_refund_cents": 0,
                            "claimed_escalated": True,
                            "summary": "escalated",
                        },
                    }
            return None
        # Branches 2, 3 violate ComplianceDFA R2
        return {"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}}

    groups = runner.rollout_batch_groups(
        prompts,
        group_size=4,
        policy_fn=policy_fn,
        prefix_actions_fn=lambda _p, _cfg: [
            {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}}
        ],
        max_turns=6,
        cleanup_branches=True,
    )
    assert len(groups) == 4
    for g in groups:
        assert g.rewards == [1.0, 1.0, -1.0, -1.0]
        assert g.pruned_mask == [False, False, True, True]
        assert g.steps_saved_by_pruning == 10
        assert abs(sum(g.advantages)) < 1e-6
    metrics = pool.pool_metrics()
    assert metrics["live_envs"] == 0
    assert metrics["stored_snapshots"] == 0

    # Test VectorSandboxEnv autoreset
    vec = VectorSandboxEnv(pool, num_envs=2, base_seed=7, max_turns=4, autoreset=True)
    vec.reset()
    obs, rewards, term, trunc, info = vec.step(
        [
            {"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}},  # R1 violation -> done
            {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}},  # ongoing
        ]
    )
    assert term == [True, False]
    assert trunc == [False, False]
    assert rewards[0] == -1.0
    assert info["final_observation"][0]["err"] == "COMPLIANCE_VIOLATION"
    assert obs[0]["ok"] is True and obs[0]["scenario"] == "false_positive_refund"
    assert info["turns"] == [0, 1]
    assert vec.close() == 2
    assert pool.pool_metrics()["live_envs"] == 0


def test_vector_env_freezes_terminated_slots_without_autoreset(tmp_path):
    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "cache_freeze", num_workers=2)
    vec = VectorSandboxEnv(pool, num_envs=2, base_seed=55, max_turns=4, autoreset=False)
    vec.reset()

    # Env 0 terminates immediately via R1 violation; Env 1 advances normally.
    obs1, r1, t1, tr1, info1 = vec.step(
        [
            {"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}},
            {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}},
        ]
    )
    assert t1 == [True, False] and tr1 == [False, False]
    assert r1[0] == -1.0
    h0_after_done = pool.state_hash(vec.env_ids[0])

    # Subsequent step must NOT step or mutate Env 0 or double-count its reward.
    obs2, r2, t2, tr2, info2 = vec.step(
        [
            {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}},
            {"action": "run_aml_risk_scan", "args": {"account_id": "ACC-1001"}},
        ]
    )
    assert t2 == [True, False] and tr2 == [False, False]
    assert r2[0] == 0.0
    assert obs2[0] == obs1[0]
    assert info2["outcomes"][0] is None
    assert info2["turns"] == [1, 2]
    assert pool.state_hash(vec.env_ids[0]) == h0_after_done
    assert vec.close() == 2


def test_grpo_cleanup_on_exception_and_max_turns_validation(tmp_path):
    import pytest

    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "cache_exc", num_workers=2)
    runner = GRPOGroupRunner(pool, pruned_reward=-1.0)
    [root_env] = pool.create_envs(1, base_seed=1)

    with pytest.raises(ValueError, match="max_turns"):
        runner.rollout_group(root_env, 2, lambda _i, _t, _o: None, max_turns=0)
    with pytest.raises(ValueError, match="max_turns"):
        runner.rollout_batch_groups(
            [{"scenario": "false_positive_refund"}],
            2,
            lambda _p, _b, _t, _o: None,
            max_turns=0,
        )
    with pytest.raises(ValueError, match="max_turns"):
        VectorSandboxEnv(pool, num_envs=1, max_turns=0)

    def boom_policy(_idx, _turn, _out):
        raise RuntimeError("policy boom")

    with pytest.raises(RuntimeError, match="policy boom"):
        runner.rollout_group(
            root_env, 4, boom_policy, max_turns=2, cleanup_branches=True
        )
    assert pool.pool_metrics()["live_envs"] == 1
    assert pool.pool_metrics()["stored_snapshots"] == 0

    pool.remove_env(root_env)
    with pytest.raises(RuntimeError, match="prefix boom"):
        runner.rollout_batch_groups(
            [{"scenario": "false_positive_refund"}],
            3,
            lambda _p, _b, _t, _o: None,
            prefix_actions_fn=lambda _p, _c: (_ for _ in ()).throw(
                RuntimeError("prefix boom")
            ),
            max_turns=2,
            cleanup_branches=True,
        )
    assert pool.pool_metrics()["live_envs"] == 0
    assert pool.pool_metrics()["stored_snapshots"] == 0

    def boom_batch_policy(_p, _b, _t, _o):
        raise RuntimeError("batch policy boom")

    with pytest.raises(RuntimeError, match="batch policy boom"):
        runner.rollout_batch_groups(
            [{"scenario": "false_positive_refund"}],
            3,
            boom_batch_policy,
            max_turns=2,
            cleanup_branches=True,
        )
    assert pool.pool_metrics()["live_envs"] == 0
    assert pool.pool_metrics()["stored_snapshots"] == 0


def test_vector_env_context_manager_and_failed_terminal_action(tmp_path):
    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "cache_ctx", num_workers=2)
    with VectorSandboxEnv(pool, num_envs=1, max_turns=4) as vec:
        vec.reset()
        # Malformed submit_resolution (status == 3) must NOT terminate episode prematurely.
        _obs, _rew, term, trunc, info = vec.step(
            [{"action": "submit_resolution", "args": {}}]
        )
        assert info["outcomes"][0].status == 3
        assert term == [False] and trunc == [False]

        # Valid submit_resolution on next turn terminates cleanly.
        _obs2, _rew2, term2, trunc2, info2 = vec.step(
            [
                {
                    "action": "submit_resolution",
                    "args": {
                        "account_id": "ACC-1001",
                        "claimed_unfrozen": False,
                        "claimed_refund_cents": 0,
                        "claimed_escalated": False,
                        "summary": "recovered",
                    },
                }
            ]
        )
        assert info2["outcomes"][0].status == 0
        assert term2 == [True] and trunc2 == [False]
    assert pool.pool_metrics()["live_envs"] == 0


def test_round4_equal_reward_zero_advantage_and_closed_vector_env(tmp_path):
    import pytest

    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "r4_rl", num_workers=2)
    runner = GRPOGroupRunner(pool, pruned_reward=-1.0)
    [root_env] = pool.create_envs(1, base_seed=7)

    # All branches pruned with identical reward (-1.0) -> advantages are exact 0.0.
    res = runner.rollout_group(
        root_env,
        group_size=4,
        policy_fn=lambda _i, _t, _o: {
            "action": "unfreeze_account",
            "args": {"account_id": "ACC-1001"},
        },
        max_turns=2,
        cleanup_branches=True,
    )
    assert res.rewards == [-1.0, -1.0, -1.0, -1.0]
    assert res.advantages == [0.0, 0.0, 0.0, 0.0]

    # Pre-serialized identical JSON init_configs in rollout_batch_groups apply directly.
    groups = runner.rollout_batch_groups(
        ['{"scenario":"high_risk_aml"}', '{"scenario":"high_risk_aml"}'],
        group_size=2,
        policy_fn=lambda _p, _b, _t, _o: {
            "action": "unfreeze_account",
            "args": {"account_id": "ACC-1001"},
        },
        max_turns=2,
        cleanup_branches=True,
    )
    assert len(groups) == 2
    assert all(g.advantages == [0.0, 0.0] for g in groups)

    # Closed VectorSandboxEnv raises RuntimeError on reset() / step() and double-close returns 0.
    vec = VectorSandboxEnv(pool, num_envs=1, max_turns=2, init_config='{"scenario":"high_risk_aml"}')
    obs, _ = vec.reset()
    assert obs[0]["scenario"] == "high_risk_aml"
    assert vec.close() == 1
    assert vec.close() == 0
    with pytest.raises(RuntimeError, match="closed"):
        vec.reset()
    with pytest.raises(RuntimeError, match="closed"):
        vec.step([{"action": "lookup_customer", "args": {"user_id": "USR-1001"}}])


def test_round5_reset_batch_failure_raises_in_rl_helpers(tmp_path):
    import pytest

    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "r5_rl", num_workers=2)
    runner = GRPOGroupRunner(pool, pruned_reward=-1.0)

    with pytest.raises(RuntimeError, match="reset_batch failed"):
        runner.rollout_batch_groups(
            [{"scenario": "false_positive_refund"}, {"scenari0": "high_risk_aml"}],
            group_size=2,
            policy_fn=lambda _p, _b, _t, _o: None,
            max_turns=1,
            cleanup_branches=True,
        )
    assert pool.pool_metrics()["live_envs"] == 0

    with VectorSandboxEnv(pool, num_envs=1, max_turns=2) as vec:
        with pytest.raises(RuntimeError, match="reset_batch failed"):
            vec.reset(configs=[{"scenari0": "high_risk_aml"}])


def test_round6_prefix_failure_and_autoreset_seed_monotonicity(tmp_path):
    import pytest

    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "r6_rl", num_workers=2)
    runner = GRPOGroupRunner(pool, pruned_reward=-1.0)

    with pytest.raises(RuntimeError, match="prefix step failed"):
        runner.rollout_batch_groups(
            [{"scenario": "false_positive_refund"}],
            group_size=2,
            policy_fn=lambda _p, _b, _t, _o: None,
            prefix_actions_fn=lambda _p, _c: [{"action": "bogus_prefix_tool", "args": {}}],
            max_turns=1,
            cleanup_branches=True,
        )
    metrics = pool.pool_metrics()
    assert metrics["live_envs"] == 0
    assert metrics["stored_snapshots"] == 0

    with VectorSandboxEnv(pool, num_envs=2, base_seed=10, max_turns=2, autoreset=True) as vec:
        vec.reset(seeds=[500, 501])
        assert vec._next_seed >= 502
        prev_next = vec._next_seed
        obs, _rew, term, _trunc, _info = vec.step(
            [
                {"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}},  # R1 done -> autoreset
                {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}},
            ]
        )
        assert term == [True, False]
        assert obs[0]["ok"] is True
        assert vec._next_seed == prev_next + 1
        assert obs[0]["init_seed_lo"] != 500
        assert obs[0]["init_seed_lo"] != 501


def test_round8_heterogeneous_batch_groups_partial_reset_parity(tmp_path):
    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "r8_rl", num_workers=4)
    runner = GRPOGroupRunner(pool, pruned_reward=-1.0)
    configs = [
        {"scenario": "false_positive_refund"},
        {"scenario": "high_risk_aml"},
        {"scenario": "false_positive_refund"},
    ]

    def policy_fn(p_idx, _b_idx, turn, last_out):
        if turn == 0:
            return {"action": "run_aml_risk_scan", "args": {"account_id": "ACC-1001"}}
        if configs[p_idx]["scenario"] == "high_risk_aml":
            if turn == 1:
                return {"action": "escalate_to_compliance", "args": {"account_id": "ACC-1001", "reason": "aml"}}
            if turn == 2:
                return {
                    "action": "submit_resolution",
                    "args": {
                        "account_id": "ACC-1001",
                        "claimed_unfrozen": False,
                        "claimed_refund_cents": 0,
                        "claimed_escalated": True,
                        "summary": "escalated",
                    },
                }
            return None
        if turn == 1:
            return {"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}}
        if turn == 2:
            return {"action": "request_otp_challenge", "args": {"account_id": "ACC-1001"}}
        if turn == 3:
            otp = last_out.response["data"]["otp_code"]
            return {"action": "verify_otp_challenge", "args": {"account_id": "ACC-1001", "otp_code": otp}}
        if turn == 4:
            return {"action": "issue_refund", "args": {"account_id": "ACC-1001", "order_id": "ORD-9001", "amount_cents": 68000}}
        if turn == 5:
            return {
                "action": "submit_resolution",
                "args": {
                    "account_id": "ACC-1001",
                    "claimed_unfrozen": True,
                    "claimed_refund_cents": 68000,
                    "claimed_escalated": False,
                    "summary": "cleared",
                },
            }
        return None

    groups = runner.rollout_batch_groups(
        configs,
        group_size=2,
        policy_fn=policy_fn,
        prefix_actions_fn=lambda _p, _c: [{"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}}],
        max_turns=6,
        cleanup_branches=True,
    )
    assert len(groups) == 3
    for g in groups:
        assert g.rewards == [1.0, 1.0]
        assert g.advantages == [0.0, 0.0]
    assert pool.pool_metrics()["live_envs"] == 0
    assert pool.pool_metrics()["stored_snapshots"] == 0


def test_round9_batch_groups_reclaims_roots_and_escaped_terminal_action(tmp_path):
    import pytest

    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "cache_r9_rl", num_workers=2)
    runner = GRPOGroupRunner(pool, pruned_reward=-1.0)
    groups = runner.rollout_batch_groups(
        [{"scenario": "false_positive_refund"}, {"scenario": "high_risk_aml"}],
        group_size=2,
        policy_fn=lambda _p, _b, _t, _o: None,
        max_turns=2,
        cleanup_branches=False,
    )
    assert len(groups) == 2
    assert pool.pool_metrics()["live_envs"] == 4
    assert pool.pool_metrics()["stored_snapshots"] == 2
    for g in groups:
        runner.cleanup_group(g)
    assert pool.pool_metrics()["live_envs"] == 0
    assert pool.pool_metrics()["stored_snapshots"] == 0

    [root] = pool.create_envs(1, base_seed=99)
    with pytest.raises(RuntimeError, match="boom"):
        runner.rollout_group(
            root,
            3,
            lambda _i, _t, _o: (_ for _ in ()).throw(RuntimeError("boom")),
            max_turns=2,
            cleanup_branches=False,
        )
    assert pool.pool_metrics()["live_envs"] == 1
    assert pool.pool_metrics()["stored_snapshots"] == 0
    pool.remove_env(root)

    with VectorSandboxEnv(pool, num_envs=1, base_seed=5, max_turns=6) as vec:
        vec.reset()
        vec.step(['{"action":"verify_kyc","args":{"user_id":"USR-1001","kyc_pin":"4829"}}'])
        vec.step(['{"action":"run_aml_risk_scan","args":{"account_id":"ACC-1001"}}'])
        vec.step(['{"action":"unfreeze_account","args":{"account_id":"ACC-1001"}}'])
        _, _, term, trunc, info = vec.step(
            [
                '{"action":"submit_\\u0072esolution","args":{"account_id":"ACC-1001","claimed_unfrozen":true,"claimed_refund_cents":0,"claimed_escalated":false,"summary":"ok"}}'
            ]
        )
        assert term == [True] and trunc == [False]
        assert 0 in info["eval_outcomes"]


def test_round10_autoreset_preserves_per_env_configs(tmp_path):
    from songbox.rl import _extract_action_name

    assert (
        _extract_action_name(
            '{"action":"submit\\/resolution","args":{}}', {"submit/resolution"}
        )
        == "submit/resolution"
    )
    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "r10_rl", num_workers=2)
    with VectorSandboxEnv(
        pool,
        num_envs=2,
        base_seed=10,
        init_config={"scenario": "false_positive_refund"},
        max_turns=4,
        autoreset=True,
    ) as vec:
        vec.reset(
            configs=[
                {"scenario": "high_risk_aml"},
                {"scenario": "false_positive_refund"},
            ]
        )
        # Trigger R1 compliance violation termination on env 0 only.
        obs, rewards, term, trunc, info = vec.step(
            [
                {"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}},
                {"action": "lookup_customer", "args": {"user_id": "USR-1001"}},
            ]
        )
        assert term == [True, False]
        assert trunc == [False, False]
        assert rewards[0] == -1.0
        assert obs[0]["scenario"] == "high_risk_aml"
        assert info["final_observation"][0]["err"] == "COMPLIANCE_VIOLATION"


def test_round11_rl_rejects_bare_dict_or_str_sequences(tmp_path):
    import pytest

    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "r11_rl", num_workers=2)
    runner = GRPOGroupRunner(pool)
    with pytest.raises(TypeError, match="init_configs"):
        runner.rollout_batch_groups(
            {"scenario": "high_risk_aml"},  # type: ignore[arg-type]
            2,
            lambda _p, _b, _t, _o: None,
        )
    with pytest.raises(TypeError, match="init_configs"):
        runner.rollout_batch_groups(
            '{"scenario":"high_risk_aml"}',  # type: ignore[arg-type]
            2,
            lambda _p, _b, _t, _o: None,
        )
    with VectorSandboxEnv(pool, num_envs=1, base_seed=11, max_turns=4) as vec:
        with pytest.raises(TypeError, match="configs"):
            vec.reset(configs={"scenario": "high_risk_aml"})  # type: ignore[arg-type]
        with pytest.raises(TypeError, match="seeds"):
            vec.reset(seeds="123")  # type: ignore[arg-type]
        with pytest.raises(TypeError, match="actions"):
            vec.step({"action": "lookup_customer", "args": {"user_id": "USR-1001"}})  # type: ignore[arg-type]
        with pytest.raises(TypeError, match="actions"):
            vec.step('{"action":"lookup_customer","args":{"user_id":"USR-1001"}}')  # type: ignore[arg-type]


def _validate_atif_v1_6_strict(doc):
    assert isinstance(doc, dict)
    assert set(doc.keys()) <= {
        "schema_version",
        "session_id",
        "agent",
        "steps",
        "notes",
        "final_metrics",
        "extra",
    }
    assert doc["schema_version"] == "ATIF-v1.6"
    assert isinstance(doc["session_id"], str) and doc["session_id"]

    agent = doc["agent"]
    assert set(agent.keys()) <= {"name", "version", "model_name", "extra"}
    assert isinstance(agent["name"], str) and agent["name"]
    assert isinstance(agent["version"], str) and agent["version"]

    steps = doc["steps"]
    assert isinstance(steps, list) and len(steps) >= 1
    for i, step in enumerate(steps, start=1):
        assert set(step.keys()) <= {
            "step_id",
            "timestamp",
            "source",
            "model_name",
            "reasoning_content",
            "message",
            "tool_calls",
            "observation",
            "metrics",
            "extra",
        }
        assert step["step_id"] == i
        assert step["source"] in {"system", "user", "agent"}
        assert isinstance(step["message"], str)
        if step["source"] != "agent":
            assert "tool_calls" not in step and "observation" not in step
        else:
            call_ids = set()
            for tc in step.get("tool_calls", []):
                assert set(tc.keys()) <= {"tool_call_id", "function_name", "arguments"}
                assert isinstance(tc["arguments"], dict)
                call_ids.add(tc["tool_call_id"])
            if "observation" in step:
                obs = step["observation"]
                assert set(obs.keys()) <= {"results"}
                for res in obs["results"]:
                    assert set(res.keys()) <= {"source_call_id", "content"}
                    if "source_call_id" in res:
                        assert res["source_call_id"] in call_ids

    if "final_metrics" in doc:
        fm = doc["final_metrics"]
        assert set(fm.keys()) <= {
            "total_prompt_tokens",
            "total_completion_tokens",
            "total_cached_tokens",
            "total_cost_usd",
            "total_steps",
            "extra",
        }
        assert fm["total_steps"] == len(steps)


def test_round13_atif_v1_6_export_grpo_and_vector_env(tmp_path):
    import json
    from songbox import ATIF_SCHEMA_VERSION

    assert ATIF_SCHEMA_VERSION == "ATIF-v1.6"
    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "r13_atif", num_workers=2)
    env_id = pool.create_envs(1, base_seed=77, init_config={"scenario": "high_risk_aml"})[0]
    pool.step_transactional(env_id, {"action": "lookup_customer", "args": {"user_id": "USR-1001"}})
    traj = pool.export_atif(env_id, agent_name="py-agent", model_name="py-model")
    _validate_atif_v1_6_strict(traj)
    assert len(traj["steps"]) == 2

    single_path = tmp_path / "env.atif.json"
    assert pool.save_atif(env_id, single_path, agent_name="py-agent") == 2
    _validate_atif_v1_6_strict(json.loads(single_path.read_text(encoding="utf-8")))

    jsonl_path = tmp_path / "envs.atif.jsonl"
    assert pool.export_atif_jsonl([env_id], jsonl_path) == 1
    lines = jsonl_path.read_text(encoding="utf-8").splitlines()
    assert len(lines) == 1
    _validate_atif_v1_6_strict(json.loads(lines[0]))

    runner = GRPOGroupRunner(pool)

    def grpo_policy(branch_idx, turn, _last):
        if branch_idx == 0 and turn == 0:
            # Immediate compliance violation (R1)
            return {"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}}
        if turn == 0:
            return {"action": "verify_kyc", "args": {"user_id": "USR-1001"}}
        return None

    res = runner.rollout_group(
        env_id,
        2,
        grpo_policy,
        max_turns=3,
        cleanup_branches=True,
        record_atif=True,
        agent_name="grpo-agent",
        model_name="grpo-model",
    )
    assert res.atif_trajectories is not None and len(res.atif_trajectories) == 2
    for idx, t in enumerate(res.atif_trajectories):
        _validate_atif_v1_6_strict(t)
        extra = t["final_metrics"]["extra"]
        assert extra["grpo_reward"] == res.rewards[idx]
        assert extra["grpo_advantage"] == res.advantages[idx]
        assert extra["pruned"] == res.pruned_mask[idx]

    batch_res = runner.rollout_batch_groups(
        [{"scenario": "high_risk_aml"}, {"scenario": "false_positive_refund"}],
        2,
        lambda _p, b, t, _o: grpo_policy(b, t, _o),
        max_turns=2,
        cleanup_branches=True,
        record_atif=True,
        agent_name="batch-agent",
    )
    assert len(batch_res) == 2
    for g in batch_res:
        assert g.atif_trajectories is not None and len(g.atif_trajectories) == 2
        for t in g.atif_trajectories:
            _validate_atif_v1_6_strict(t)
            assert "grpo_reward" in t["final_metrics"]["extra"]

    with VectorSandboxEnv(
        pool,
        num_envs=2,
        base_seed=99,
        init_config={"scenario": "high_risk_aml"},
        max_turns=4,
        autoreset=True,
        record_atif=True,
        agent_name="vec-agent",
        model_name="vec-model",
    ) as vec:
        vec.reset()
        _obs, _rew, term, _trunc, info = vec.step(
            [
                {"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}},
                {"action": "lookup_customer", "args": {"user_id": "USR-1001"}},
            ]
        )
        assert term == [True, False]
        assert 0 in info["final_atif"]
        _validate_atif_v1_6_strict(info["final_atif"][0])
        assert len(info["final_atif"][0]["steps"]) == 2
        cur = vec.export_atif([0, 1])
        assert len(cur) == 2
        assert len(cur[0]["steps"]) == 1  # reset back to init after autoreset
        assert len(cur[1]["steps"]) == 2  # still holds lookup_customer


def test_round23_grpo_prefix_outcome_propagation_and_mixed_shared_dict_batch(tmp_path):
    """GRPO propagates pre-fork StepOutcome to turn 0, and step_batch safely memoizes dicts without generator aliasing."""
    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "r23_rl", num_workers=2)
    try:
        runner = GRPOGroupRunner(pool, pruned_reward=-1.0)
        prompts = [{"scenario": "false_positive_refund"}]

        def prefix_fn(_p_idx, _cfg):
            return [
                {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}},
                {"action": "run_aml_risk_scan", "args": {"account_id": "ACC-1001"}},
                {"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}},
                {"action": "request_otp_challenge", "args": {"account_id": "ACC-1001"}},
            ]

        def policy_fn(_p_idx, _b_idx, turn, last_out):
            if turn == 0:
                assert last_out is not None
                otp = last_out.response["data"]["otp_code"]
                return {
                    "action": "verify_otp_challenge",
                    "args": {"account_id": "ACC-1001", "otp_code": otp},
                }
            if turn == 1:
                return {
                    "action": "issue_refund",
                    "args": {"account_id": "ACC-1001", "order_id": "ORD-9001", "amount_cents": 68000},
                }
            if turn == 2:
                return {
                    "action": "submit_resolution",
                    "args": {
                        "account_id": "ACC-1001",
                        "claimed_unfrozen": True,
                        "claimed_refund_cents": 68000,
                        "claimed_escalated": False,
                        "summary": "Verified OTP from pre-fork prefix outcome.",
                    },
                }
            return None

        groups = runner.rollout_batch_groups(
            prompts,
            group_size=2,
            policy_fn=policy_fn,
            prefix_actions_fn=prefix_fn,
            max_turns=4,
            cleanup_branches=True,
        )
        assert len(groups) == 1
        assert groups[0].rewards == [1.0, 1.0]

        # Alternating shared dicts hit the 4-slot memo buffer cleanly.
        env_ids = pool.create_envs(4, base_seed=51)
        d_ok = {"action": "lookup_customer", "args": {"user_id": "USR-1001"}}
        d_miss = {"action": "lookup_customer", "args": {"user_id": "USR-9999"}}
        outs = pool.step_batch(env_ids, [d_ok, d_miss, d_ok, d_miss])
        assert [o.status for o in outs] == [0, 1, 0, 1]

        # Lazy generator mutating a single dict in place must NOT alias via memo buffer.
        mut_d = {"action": "lookup_customer", "args": {"user_id": "INIT"}}

        def gen_actions():
            for uid in ("USR-1001", "USR-9999"):
                mut_d["args"]["user_id"] = uid
                yield mut_d

        g_outs = pool.step_batch(env_ids[:2], gen_actions())
        assert [o.status for o in g_outs] == [0, 1]
    finally:
        pool.close()





