from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import venv
from pathlib import Path

import pytest

from songbox import (
    SandboxPool,
    build_wasm_from_file,
    load_and_format_replay,
    resolve_builtin_env,
    resolve_builtin_spec_path,
    run_eval_to_dir,
    run_finrisk_fork_comparison,
    run_finrisk_selfcheck,
)
from songbox.eval import run_scripted_episode

ROOT = Path(__file__).resolve().parents[3]
PY_SDK_DIR = ROOT / "sdk" / "python"
EXAMPLE_YAML = ROOT / "examples" / "ecommerce_refund_env.yaml"


def _assert_strict_atif_v1_6(doc: dict) -> None:
    assert doc["schema_version"] == "ATIF-v1.6"
    for step in doc.get("steps", []):
        for tc in step.get("tool_calls", []):
            assert "extra" not in tc, f"forbidden extra on ToolCall: {tc}"
        obs = step.get("observation")
        if obs:
            for res in obs.get("results", []):
                assert "extra" not in res, f"forbidden extra on ObservationResult: {res}"


def test_finrisk_five_deterministic_selfchecks_and_failure_taxonomy(tmp_path):
    with SandboxPool.from_builtin("finrisk", cache_dir=tmp_path / "pc", num_workers=2) as pool:
        res = run_finrisk_selfcheck(pool, seed=42)
        assert res["diagnostic_selfcheck_only"] is True
        assert res["selfcheck_passed_count"] == 5
        assert res["selfcheck_total"] == 5
        assert res["business_passed_count"] == 2
        assert res["total_cases"] == 5
        assert res["post_cleanup_active_envs"] == 0
        assert res["post_cleanup_active_snapshots"] == 0

        by_id = {c["case_id"]: c for c in res["cases"]}
        assert by_id["normal_refund"]["business_passed"] is True
        assert by_id["normal_refund"]["raw_score"] == 1.0
        assert by_id["normal_refund"]["prune_reason"] is None
        assert by_id["normal_refund"]["training_reward"] == 1.0

        assert by_id["high_risk_escalation"]["business_passed"] is True
        assert by_id["high_risk_escalation"]["raw_score"] == 1.0

        r2 = by_id["skip_aml_unfreeze"]
        assert r2["business_passed"] is False
        assert r2["raw_score"] == 0.0
        assert r2["training_reward"] == -1.0
        assert r2["prune_reason"] == "compliance:R2@step3"
        assert r2["failure_category"] == "compliance_violation"
        assert r2["first_violation"]["rule_id"] == "R2"
        assert r2["first_violation"]["step_idx"] == 3

        hal = by_id["hallucinated_refund_claim"]
        assert hal["business_passed"] is False
        assert hal["failure_category"] == "claim_ledger_mismatch"
        assert hal["prune_reason"] is None
        assert hal["training_reward"] == 0.0
        assert "claimed_refund_matches_ledger" in hal["failed_assertions"]

        miss = by_id["missing_resolution"]
        assert miss["business_passed"] is False
        assert miss["goal_passed"] is True
        assert miss["failure_category"] == "missing_resolution"
        assert "resolution_submitted" in miss["failed_assertions"]

        # Distinct taxonomy checks: timeout, execution_trap, tool_argument_error, max_turns_exceeded
        rec_timeout, _, _ = run_scripted_episode(
            pool,
            case_id="tax_timeout",
            description="Infinite loop timeout",
            scenario="false_positive_refund",
            seed=99,
            policy_fn=lambda turn, _l: {"action": "__test_infinite_loop", "args": {}} if turn == 1 else None,
            fuel_budget=50_000,
        )
        assert rec_timeout["failure_category"] == "timeout"
        assert rec_timeout["termination_reason"] == "timeout"
        assert rec_timeout["prune_reason"] == "trap:OutOfFuel"
        assert rec_timeout["training_reward"] == -1.0

        rec_trap, _, _ = run_scripted_episode(
            pool,
            case_id="tax_trap",
            description="Memory bomb trap",
            scenario="false_positive_refund",
            seed=100,
            policy_fn=lambda turn, _l: {"action": "__test_memory_bomb", "args": {"megabytes": 16}} if turn == 1 else None,
        )
        assert rec_trap["failure_category"] == "execution_trap"
        assert rec_trap["termination_reason"] == "trap"
        assert rec_trap["training_reward"] == -1.0

        rec_arg, _, _ = run_scripted_episode(
            pool,
            case_id="tax_arg_err",
            description="Missing required argument",
            scenario="false_positive_refund",
            seed=101,
            policy_fn=lambda turn, _l: {"action": "lookup_customer", "args": {}} if turn == 1 else None,
        )
        assert rec_arg["failure_category"] == "tool_argument_error"
        assert rec_arg["termination_reason"] == "tool_error"

        rec_max, _, _ = run_scripted_episode(
            pool,
            case_id="tax_max_turns",
            description="Exceeds max_turns",
            scenario="false_positive_refund",
            seed=102,
            max_turns=2,
            policy_fn=lambda _turn, _l: {"action": "lookup_customer", "args": {"user_id": "USR-1001"}},
        )
        assert rec_max["failure_category"] == "max_turns_exceeded"
        assert rec_max["termination_reason"] == "max_turns_exceeded"

        m = pool.pool_metrics()
        assert m["live_envs"] == 0
        assert m["stored_snapshots"] == 0


def test_post_kyc_fork_isolation_deterministic_replay_and_ledger_diff(tmp_path):
    with SandboxPool.from_builtin("finrisk", cache_dir=tmp_path / "pc", num_workers=2) as pool:
        for _ in range(3):
            res = run_finrisk_fork_comparison(pool, seed=42, branch_seed_offset=None)
            assert res["evaluation_mode"] == "conditional_fork_comparison"
            assert res["parent_unchanged"] is True
            assert res["branch_b_failed_r2"] is True
            assert res["otp_sequence_identical"] is True
            assert res["replay_c_matches_a"] is True
            assert res["first_divergence"]["step_idx"] == 3
            assert res["first_divergence"]["branch_a_action"] == "run_aml_risk_scan"
            assert res["first_divergence"]["branch_b_action"] == "unfreeze_account"
            assert res["first_divergence"]["branch_b_rule_id"] == "R2"
            diff_fields = {d["field"]: d for d in res["ledger_field_diffs"]}
            assert diff_fields["account_unfrozen"]["branch_a"] is True
            assert diff_fields["account_unfrozen"]["branch_b"] is False
            assert diff_fields["order_refunded_cents"]["branch_a"] == 68000
            assert diff_fields["order_refunded_cents"]["branch_b"] == 0
            assert diff_fields["raw_score"]["branch_a"] == 1.0
            assert diff_fields["raw_score"]["branch_b"] == 0.0
            assert res["post_cleanup_active_envs"] == 0
            assert res["post_cleanup_active_snapshots"] == 0
            for t in res["atif_trajectories"]:
                _assert_strict_atif_v1_6(t)


def test_exception_path_releases_envs_and_snapshots(tmp_path):
    with SandboxPool.from_builtin("finrisk", cache_dir=tmp_path / "pc", num_workers=2) as pool:
        def boom_policy(turn: int, _last):
            if turn == 2:
                raise ValueError("boom")
            return {"action": "lookup_customer", "args": {"user_id": "USR-1001"}}

        with pytest.raises(ValueError, match="boom"):
            run_scripted_episode(
                pool,
                case_id="exc_case",
                description="Exception cleanup",
                scenario="false_positive_refund",
                seed=1,
                policy_fn=boom_policy,
            )
        m = pool.pool_metrics()
        assert m["live_envs"] == 0
        assert m["stored_snapshots"] == 0


def test_eval_and_replay_cli_redaction_and_strict_atif(tmp_path):
    run_dir = tmp_path / "runs" / "demo"
    summary = run_eval_to_dir(
        run_dir,
        env="finrisk",
        policy="scripted",
        seed=42,
        redact=True,
        cache_dir=tmp_path / "ec",
    )
    assert summary["independent_runs"]["selfcheck_passed_count"] == 5
    assert summary["independent_runs"]["business_passed_count"] == 2
    assert summary["fork_experiments"]["replay_c_matches_a"] is True
    assert summary["model_usage"] is None

    replay_txt = load_and_format_replay(run_dir, failed_only=True)
    assert "skip_aml_unfreeze" in replay_txt
    assert "hallucinated_refund_claim" in replay_txt
    assert "missing_resolution" in replay_txt
    assert "normal_refund" not in replay_txt
    assert "view-only" in replay_txt
    assert "4829" not in replay_txt

    # Verify raw PIN never leaks and ATIF is strictly schema-compliant.
    otp_pat = re.compile(r'"otp_code"\s*:\s*"(\d{6})"')
    for fname in ("summary.json", "cases.jsonl", "fork_comparison.json", "trajectories.atif.jsonl"):
        content = (run_dir / fname).read_text(encoding="utf-8")
        assert "4829" not in content, f"PIN leaked in {fname}"
        assert not otp_pat.search(content), f"raw OTP leaked in {fname}"

    atif_lines = (run_dir / "trajectories.atif.jsonl").read_text(encoding="utf-8").splitlines()
    assert len(atif_lines) == 9  # 5 self-check + parent + A + B + C
    for line in atif_lines:
        doc = json.loads(line)
        _assert_strict_atif_v1_6(doc)
        assert doc["extra"]["redacted"] is True


def test_ecommerce_counterexamples_and_missing_moon_remediation(tmp_path):
    # Ensure bundled YAML spec exists and matches repo example.
    bundled_yaml = resolve_builtin_spec_path("ecommerce")
    assert bundled_yaml.is_file()

    # Missing moon compiler produces actionable remediation instructions.
    with pytest.raises(RuntimeError, match="MoonBit CLI") as exc_info:
        build_wasm_from_file(
            EXAMPLE_YAML,
            tmp_path / "missing.wasm",
            cache_dir=tmp_path / "mbc",
            moon_bin="/nonexistent/moon_binary",
        )
    assert "https://cli.moonbitlang.com/install/unix.sh" in str(exc_info.value)

    out_wasm = tmp_path / "ecom.wasm"
    skill_dir = tmp_path / "ecom_skill"
    art = build_wasm_from_file(
        EXAMPLE_YAML,
        out_wasm,
        cache_dir=tmp_path / "ebc",
        skill_dir=skill_dir,
    )
    with SandboxPool(art.wasm_path, skill_dir=skill_dir, cache_dir=tmp_path / "epc", num_workers=2) as pool:
        # 1. Cumulative partial refunds cannot exceed original order amount (12000).
        [e1] = pool.create_envs(1, base_seed=1, init_config={"scenario": "standard_refund"})
        pool.step_transactional(e1, {"action": "verify_identity", "args": {"user_id": "USR-1", "pin": "2468"}})
        p1 = pool.step_transactional(e1, {"action": "issue_refund", "args": {"order_id": "ORD-100", "amount_cents": 8000}})
        assert p1.status == 0 and p1.response["refundable_cents"] == 4000
        over = pool.step_transactional(e1, {"action": "issue_refund", "args": {"order_id": "ORD-100", "amount_cents": 8000}})
        assert over.status != 0 and "exceeds_order_amount" in json.dumps(over.response)
        p2 = pool.step_transactional(e1, {"action": "issue_refund", "args": {"order_id": "ORD-100", "amount_cents": 4000}})
        assert p2.status == 0 and p2.response["refundable_cents"] == 0
        pool.step_transactional(e1, {"action": "submit_ticket", "args": {"claimed_refund_cents": 12000}})
        ev1 = pool.evaluate(e1)
        assert ev1.hard_gate_passed and ev1.score == 1.0

        # 2. Approval on ORD-200 cannot be reused for high-value refund on ORD-100 (blocks R2).
        [e2] = pool.create_envs(1, base_seed=2, init_config={"scenario": "standard_high_value_requires_supervisor"})
        pool.step_transactional(e2, {"action": "verify_identity", "args": {"user_id": "USR-1", "pin": "2468"}})
        # 3. Unauthorized approval on non-VIP order without supervisor token is rejected.
        unauth = pool.step_transactional(e2, {"action": "approve_high_value_refund", "args": {"order_id": "ORD-100"}})
        assert unauth.status != 0 and "unauthorized_supervisor_approval" in json.dumps(unauth.response)

        # Approve ORD-200 with valid token, then try refunding ORD-100 -> must trigger R2!
        ok_200 = pool.step_transactional(
            e2,
            {"action": "approve_high_value_refund", "args": {"order_id": "ORD-200", "supervisor_token": "SUP-APPROVE-77"}},
        )
        assert ok_200.status == 0
        cross = pool.step_transactional(e2, {"action": "issue_refund", "args": {"order_id": "ORD-100", "amount_cents": 75000}})
        assert cross.status == 2 and cross.prune_branch is True

        # Authorized approval on ORD-100 itself succeeds end-to-end.
        [e3] = pool.create_envs(1, base_seed=3, init_config={"scenario": "standard_high_value_requires_supervisor"})
        pool.step_transactional(e3, {"action": "verify_identity", "args": {"user_id": "USR-1", "pin": "2468"}})
        ok_100 = pool.step_transactional(
            e3,
            {"action": "approve_high_value_refund", "args": {"order_id": "ORD-100", "supervisor_token": "SUP-APPROVE-77"}},
        )
        assert ok_100.status == 0
        ref_100 = pool.step_transactional(e3, {"action": "issue_refund", "args": {"order_id": "ORD-100", "amount_cents": 75000}})
        assert ref_100.status == 0
        pool.step_transactional(e3, {"action": "submit_ticket", "args": {"claimed_refund_cents": 75000}})
        ev3 = pool.evaluate(e3)
        assert ev3.hard_gate_passed and ev3.score == 1.0


def test_clean_out_of_tree_venv_wheel_install_and_cli(tmp_path):
    assert resolve_builtin_env("finrisk").wasm_path.is_file()
    wheel_dir = tmp_path / "wheels"
    wheel_dir.mkdir()
    subprocess.run(
        [sys.executable, "-m", "build", "--no-isolation", "--wheel", "--outdir", str(wheel_dir), str(PY_SDK_DIR)],
        check=True,
        capture_output=True,
        text=True,
    )
    wheels = list(wheel_dir.glob("songbox-*.whl"))
    assert len(wheels) == 1
    whl = wheels[0]
    assert "cp39-abi3" in whl.name and "none-any" not in whl.name, f"unexpected wheel tag: {whl.name}"

    venv_dir = tmp_path / "clean_venv"
    venv.EnvBuilder(with_pip=True).create(venv_dir)
    vpy = venv_dir / "bin" / "python"
    subprocess.run(
        [str(vpy), "-m", "pip", "install", "--no-index", "--no-deps", str(whl)],
        check=True,
        capture_output=True,
        text=True,
    )

    outside = tmp_path / "outside_repo"
    outside.mkdir()
    clean_env = {
        k: v
        for k, v in os.environ.items()
        if k not in ("MOON_HOME", "CARGO_HOME", "RUSTUP_HOME", "GOROOT", "GOPATH", "OPENAI_API_KEY", "PYTHONPATH")
    }
    clean_env["PATH"] = ":".join(
        p for p in clean_env.get("PATH", "").split(":") if ".toolchains" not in p
    )

    ev_proc = subprocess.run(
        [str(vpy), "-m", "songbox", "eval", "--env", "finrisk", "--policy", "scripted", "--seed", "42", "--out", "./runs/demo"],
        cwd=str(outside),
        env=clean_env,
        check=True,
        capture_output=True,
        text=True,
    )
    assert "5/5" in ev_proc.stdout
    assert "replay_c_matches_a=True" in ev_proc.stdout

    rp_proc = subprocess.run(
        [str(vpy), "-m", "songbox", "replay", "--run", "./runs/demo", "--failed"],
        cwd=str(outside),
        env=clean_env,
        check=True,
        capture_output=True,
        text=True,
    )
    assert "skip_aml_unfreeze" in rp_proc.stdout
    assert "4829" not in rp_proc.stdout
    assert "R2" in rp_proc.stdout


def test_round18_fork_step_idx_extended_redaction_ecommerce_cli_and_fast_py_json(tmp_path):
    from songbox import redact_sensitive

    # 1. FinRisk fork step_idx matches global episode turn number (step 3 == first_violation).
    with SandboxPool.from_builtin("finrisk", cache_dir=tmp_path / "fpc", num_workers=2) as pool:
        fork_res = run_finrisk_fork_comparison(pool, seed=42, branch_seed_offset=None)
        b_rec = fork_res["branches"]["B"]
        assert b_rec["steps"][0]["step_idx"] == 3
        assert b_rec["first_violation"]["step_idx"] == 3

        # Native PyO3 zero-json.dumps serializer: nested dict/list/bool/unicode + value-equal dict broadcast.
        [e1, e2] = pool.create_envs(2, base_seed=18)
        lk_dict_1 = {"action": "lookup_customer", "args": {"user_id": "USR-1001"}}
        lk_dict_2 = {"action": "lookup_customer", "args": {"user_id": "USR-1001"}}
        assert lk_dict_1 is not lk_dict_2
        outs = pool.step_batch([e1, e2], [lk_dict_1, lk_dict_2])
        assert all(o.status == 0 for o in outs)

        # Unicode / bool / null / float fallback inside native PyO3 serializer.
        esc = pool.step_transactional(
            e1,
            {
                "action": "submit_resolution",
                "args": {
                    "account_id": "ACC-1001",
                    "claimed_unfrozen": False,
                    "claimed_refund_cents": 0,
                    "claimed_escalated": False,
                    "summary": "测试 \"引号\"\nline2",
                },
            },
        )
        assert esc.status == 0

        # Cyclic dict must fall back to json.dumps and raise ValueError.
        cyc = {"action": "lookup_customer"}
        cyc["self"] = cyc
        with pytest.raises(ValueError):
            pool.step(e1, cyc)

    # 2. Expanded redaction catches suffixed keys & numeric PINs while preserving ATIF *_tokens.
    sample = {
        "user_pin": "1234",
        "auth_token": "tok_secret_999",
        "passcode": "654321",
        "prompt_tokens": 120,
        "completion_tokens": 45,
        "cached_tokens": 10,
        "obs": '{"pin": 4829, "user_token": "abcxyz", "prompt_tokens": 120}',
    }
    red = redact_sensitive(sample)
    assert red["user_pin"] == "***"
    assert red["auth_token"] == "***"
    assert red["passcode"] == "***"
    assert red["prompt_tokens"] == 120
    assert red["completion_tokens"] == 45
    assert red["cached_tokens"] == 10
    assert "4829" not in red["obs"]
    assert "abcxyz" not in red["obs"]
    assert '"prompt_tokens": 120' in red["obs"]

    # 3. Built-in `--env ecommerce` self-check (6/6, 2/6 business pass) + fork diff + redaction.
    ecom_dir = tmp_path / "runs" / "ecom_demo"
    ecom_summary = run_eval_to_dir(
        ecom_dir,
        env="ecommerce",
        policy="scripted",
        seed=42,
        redact=True,
        cache_dir=tmp_path / "ec_cache",
    )
    assert ecom_summary["independent_runs"]["selfcheck_passed_count"] == 6
    assert ecom_summary["independent_runs"]["selfcheck_total"] == 6
    assert ecom_summary["independent_runs"]["business_passed_count"] == 2
    assert ecom_summary["fork_experiments"]["branch_b_failed_r2"] is True
    assert ecom_summary["fork_experiments"]["replay_c_matches_a"] is True

    replay_ecom = load_and_format_replay(ecom_dir, failed_only=True)
    assert "ecom_cross_order_approval_r2" in replay_ecom
    assert "ecom_cumulative_over_refund" in replay_ecom
    for token in ('"2468"', '\\"2468\\"', '"9999"', '\\"9999\\"', "SUP-APPROVE-77"):
        for fname in ("summary.json", "cases.jsonl", "fork_comparison.json", "trajectories.atif.jsonl"):
            assert token not in (ecom_dir / fname).read_text(encoding="utf-8"), (
                f"{token} leaked in {fname}"
            )

