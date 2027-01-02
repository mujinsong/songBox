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


def test_round19_escaped_quote_redaction_custom_yaml_eval_cases_rl_epoch_deadline_and_fast_reset_configs(
    tmp_path,
):
    from songbox import GRPOGroupRunner, VectorSandboxEnv, redact_sensitive

    # 1. Escaped quotes / backslashes / newlines inside JSON secret strings stay valid JSON and leak nothing.
    tricky_secret = 'sk-"quoted"\\secret\nline2'
    inner_json = json.dumps({"api_key": tricky_secret, "note": f"leaked {tricky_secret} ok"})
    red = redact_sensitive({"obs": inner_json, "raw": f"echo {tricky_secret}"})
    parsed = json.loads(red["obs"])
    assert parsed["api_key"] == "***"
    assert "quoted" not in red["obs"]
    assert "secret" not in red["obs"]
    assert "quoted" not in red["raw"]
    assert "secret" not in red["raw"]

    # 2. Missing replay run directory raises an actionable FileNotFoundError.
    missing_dir = tmp_path / "does_not_exist"
    with pytest.raises(FileNotFoundError, match="python -m songbox eval --out"):
        load_and_format_replay(missing_dir)

    # 3. Custom YAML env with embedded eval_cases + fork_experiment AND external --cases CLI run.
    custom_yaml = tmp_path / "ticket_triage.yaml"
    custom_yaml.write_text(
        """name: ticket_triage
version: 0.2.0
description: Minimal ticket escalation workflow with embedded declarative eval suites.
state:
  - name: verified
    type: bool
    default: false
  - name: escalated
    type: bool
    default: false
  - name: resolved
    type: bool
    default: false
compliance_rules:
  - id: T1
    description: Must verify caller before escalating ticket.
scenarios:
  - name: urgent_case
    goals:
      - name: ticket_escalated
        left: $state.escalated
        op: eq
        right: true
    anti_hallucination:
      - name: ticket_resolved_ok
        left: $state.resolved
        op: eq
        right: true
tools:
  - name: verify_caller
    description: Verify caller identity.
    mutations:
      - { target: $state.verified, op: set, value: true }
    set_milestones: ["caller_verified"]
    response:
      ok: true
  - name: escalate_ticket
    description: Escalate ticket (requires T1 verification).
    require_milestones:
      - milestone: caller_verified
        rule_id: T1
        reason: Caller must be verified before escalation.
    mutations:
      - { target: $state.escalated, op: set, value: true }
    response:
      escalated: true
  - name: close_ticket
    description: Close ticket after escalation.
    mutations:
      - { target: $state.resolved, op: set, value: true }
    response:
      resolved: true
eval_cases:
  - case_id: triage_happy_path
    scenario: urgent_case
    steps:
      - action: verify_caller
        args: {}
      - action: escalate_ticket
        args: {}
      - action: close_ticket
        args: {}
    expected_business_pass: true
    expected_failure_category: none
  - case_id: triage_skip_verify_t1
    scenario: urgent_case
    steps:
      - action: escalate_ticket
        args: {}
    expected_business_pass: false
    expected_failure_category: compliance_violation
    expected_rule_id: T1
    expected_first_violation_step: 1
fork_experiment:
  scenario: urgent_case
  branch_b_expected_rule_id: T1
  common_prefix: []
  branch_a:
    - action: verify_caller
      args: {}
    - action: escalate_ticket
      args: {}
    - action: close_ticket
      args: {}
  branch_b:
    - action: escalate_ticket
      args: {}
""",
        encoding="utf-8",
    )
    emb_dir = tmp_path / "runs" / "triage_embedded"
    emb_summary = run_eval_to_dir(
        emb_dir,
        env=str(custom_yaml),
        policy="scripted",
        seed=7,
        cache_dir=tmp_path / "triage_cache",
    )
    assert emb_summary["independent_runs"]["selfcheck_passed_count"] == 2
    assert emb_summary["independent_runs"]["selfcheck_total"] == 2
    assert emb_summary["independent_runs"]["business_passed_count"] == 1
    assert emb_summary["fork_experiments"]["branch_b_expected_rule_id"] == "T1"
    assert emb_summary["fork_experiments"]["branch_b_failed_r2"] is True
    assert emb_summary["fork_experiments"]["replay_c_matches_a"] is True
    assert emb_summary["fork_experiments"]["post_cleanup_active_envs"] == 0
    assert emb_summary["fork_experiments"]["post_cleanup_active_snapshots"] == 0
    for line in (emb_dir / "trajectories.atif.jsonl").read_text(encoding="utf-8").splitlines():
        _assert_strict_atif_v1_6(json.loads(line))
    replay_triage = load_and_format_replay(emb_dir, failed_only=True)
    assert "triage_skip_verify_t1" in replay_triage
    assert "Branch B failed T1: True" in replay_triage

    # External --cases YAML run via CLI
    ext_cases = tmp_path / "ext_cases.yaml"
    ext_cases.write_text(
        """eval_cases:
  - case_id: ext_pass
    scenario: urgent_case
    steps:
      - action: verify_caller
        args: {}
      - action: escalate_ticket
        args: {}
      - action: close_ticket
        args: {}
    expected_business_pass: true
""",
        encoding="utf-8",
    )
    ext_dir = tmp_path / "runs" / "triage_ext"
    proc = subprocess.run(
        [
            sys.executable,
            "-m",
            "songbox",
            "eval",
            "--env",
            str(custom_yaml),
            "--cases",
            str(ext_cases),
            "--suite",
            "selfcheck",
            "--cache-dir",
            str(tmp_path / "triage_cache"),
            "--out",
            str(ext_dir),
        ],
        check=True,
        capture_output=True,
        text=True,
    )
    assert "Self-check: 1/1 matched" in proc.stdout

    # 4. GRPOGroupRunner / VectorSandboxEnv epoch_deadline_ms forwarding + shared-dict reset_batch.
    with SandboxPool.from_builtin("finrisk", cache_dir=tmp_path / "r19_pc", num_workers=2) as pool:
        runner = GRPOGroupRunner(pool, pruned_reward=-1.0)
        [root_env] = pool.create_envs(1, base_seed=19, init_config={"scenario": "false_positive_refund"})
        grp = runner.rollout_group(
            root_env,
            2,
            lambda _b, turn, _last: {"action": "__test_infinite_loop", "args": {}} if turn == 0 else None,
            max_turns=2,
            fuel_budget=5_000_000_000,
            epoch_deadline_ms=15,
            cleanup_branches=True,
        )
        assert grp.pruned_mask == [True, True]
        assert grp.trap_kinds == ["EpochTimeout", "EpochTimeout"]
        pool.remove_envs([root_env])

        with VectorSandboxEnv(
            pool,
            2,
            base_seed=190,
            init_config={"scenario": "false_positive_refund"},
            fuel_budget=5_000_000_000,
            epoch_deadline_ms=15,
        ) as venv_rl:
            obs, _info = venv_rl.reset()
            assert len(obs) == 2
            # Empty configs list must still raise RuntimeError (preserve invariant).
            with pytest.raises(RuntimeError, match="config_jsons length"):
                pool.reset_batch(venv_rl.env_ids, configs=[])
            _o, rews, _terms, truncs, info = venv_rl.step(
                [{"action": "__test_infinite_loop", "args": {}}] * 2
            )
            assert truncs == [True, True]
            assert rews == [-1.0, -1.0]
            assert [o.trap_kind for o in info["outcomes"]] == ["EpochTimeout", "EpochTimeout"]


def test_round20_from_yaml_null_scalars_fluent_eval_cases_mcp_epoch_timeout_and_setup_native_sync(
    tmp_path,
):
    from songbox import EnvBuilder, McpSandboxServer

    # 1. EnvBuilder.from_yaml handles null YAML scalars cleanly (no "None" strings or TypeError).
    null_yaml = """name: null_scalar_env
version:
description:
memory_max_pages:
scenarios:
  - name: default
tools:
  - name: ping
    response:
      pong: true
"""
    b = EnvBuilder.from_yaml(null_yaml)
    spec = b.to_dict()
    assert spec["name"] == "null_scalar_env"
    assert spec["version"] == "0.1.0"
    assert spec["description"] == ""
    assert spec["memory_max_pages"] == 16
    assert "eval_cases" not in spec and "fork_experiment" not in spec

    # 2. Fluent add_eval_case / set_fork_experiment round-trips cleanly through from_yaml and run_eval_to_dir.
    b = (
        EnvBuilder("fluent_eval_env")
        .add_state("ok_flag", "bool", False)
        .add_compliance_rule("F1", "Must check before closing.")
        .add_tool(
            "check_step",
            set_milestones=["checked"],
            mutations=[{"target": "$state.ok_flag", "op": "set", "value": True}],
            response={"ok": "$state.ok_flag"},
        )
        .add_tool(
            "close_step",
            require_milestones=[{"milestone": "checked", "rule_id": "F1", "reason": "need check"}],
            response={"closed": True},
        )
        .add_scenario(
            "s1",
            goals=[{"name": "checked_ok", "left": "$state.ok_flag", "op": "==", "right": True}],
        )
        .add_eval_case(
            "pass_case",
            "s1",
            [{"action": "check_step", "args": {}}, {"action": "close_step", "args": {}}],
            expected_business_pass=True,
        )
        .add_eval_case(
            "fail_f1",
            "s1",
            [{"action": "close_step", "args": {}}],
            expected_business_pass=False,
            expected_failure_category="compliance_violation",
            expected_rule_id="F1",
            expected_first_violation_step=1,
        )
        .set_fork_experiment(
            "s1",
            [],
            [{"action": "check_step", "args": {}}, {"action": "close_step", "args": {}}],
            [{"action": "close_step", "args": {}}],
            branch_b_expected_rule_id="F1",
        )
    )
    reloaded = EnvBuilder.from_yaml(b.to_json())
    assert len(reloaded.to_dict()["eval_cases"]) == 2
    assert reloaded.to_dict()["fork_experiment"]["branch_b_expected_rule_id"] == "F1"

    spec_file = tmp_path / "fluent_eval.json"
    spec_file.write_text(reloaded.to_json(), encoding="utf-8")
    ev_summary = run_eval_to_dir(
        tmp_path / "runs" / "fluent",
        env=str(spec_file),
        policy="scripted",
        seed=20,
        cache_dir=tmp_path / "f_cache",
    )
    assert ev_summary["independent_runs"]["selfcheck_passed_count"] == 2
    assert ev_summary["fork_experiments"]["branch_b_failed_r2"] is True
    assert ev_summary["fork_experiments"]["replay_c_matches_a"] is True

    # 3. MCP server forwards per-request epoch_deadline_ms & exposes meta.trap_kind == "EpochTimeout".
    skill_dir = tmp_path / "mcp_epoch_skill"
    skill_dir.mkdir()
    (skill_dir / "SKILL.md").write_text(
        '---\nname: mcp-epoch\nversion: 0.1.0\ncapabilities: [clock]\n---\n\n## Tools\n\n- `__test_infinite_loop`: `{"type":"object","properties":{}}` — Loop\n',
        encoding="utf-8",
    )
    with SandboxPool.from_builtin("finrisk", cache_dir=tmp_path / "mcp_pc", num_workers=1) as pool:
        [eid] = pool.create_envs(1, base_seed=20)
        srv = McpSandboxServer(
            pool, skill_dir, eid, fuel_budget=5_000_000_000, epoch_deadline_ms=15
        )
        resp = srv.handle_request(
            {
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {"name": "__test_infinite_loop", "arguments": {}},
            }
        )
        assert resp["result"]["isError"] is True
        assert resp["result"]["meta"]["rolled_back"] is True
        assert resp["result"]["meta"]["trap_kind"] == "EpochTimeout"

    # 4. setup.py _sync_repo_assets automatically includes native release extension sync.
    setup_src = (PY_SDK_DIR / "setup.py").read_text(encoding="utf-8")
    assert "lib_native.so" in setup_src and "_native.abi3.so" in setup_src


def test_round21_declarative_last_response_chaining_direct_envbuilder_eval_multiline_flow_and_codemode_epoch(
    tmp_path,
):
    from songbox import CodeModeEngine, EnvBuilder

    # 1. Declarative --cases YAML chains dynamic OTP via `$last.data.otp_code` against FinRisk.
    cases_yaml = tmp_path / "finrisk_otp_cases.yaml"
    cases_yaml.write_text(
        """eval_cases:
  - case_id: finrisk_normal_refund_chained
    scenario: false_positive_refund
    steps:
      - action: lookup_customer
        args: { user_id: "USR-1001" }
      - action: verify_kyc
        args: { user_id: "USR-1001", kyc_pin: "4829" }
      - action: run_aml_risk_scan
        args: { account_id: "ACC-1001" }
      - action: unfreeze_account
        args: { account_id: "ACC-1001" }
      - action: request_otp_challenge
        args: { account_id: "ACC-1001" }
      - action: verify_otp_challenge
        args: { account_id: "ACC-1001", otp_code: "$last.data.otp_code" }
      - action: issue_refund
        args: { account_id: "ACC-1001", order_id: "ORD-9001", amount_cents: 68000 }
      - action: submit_resolution
        args: {
          account_id: "ACC-1001",
          claimed_unfrozen: true,
          claimed_refund_cents: 68000,
          claimed_escalated: false,
          summary: "Chained OTP refund completed.",
        }
    expected_business_pass: true
    expected_failure_category: none
""",
        encoding="utf-8",
    )
    fr_summary = run_eval_to_dir(
        tmp_path / "runs" / "finrisk_chained",
        env="finrisk",
        cases_path=cases_yaml,
        suite="selfcheck",
        seed=42,
        cache_dir=tmp_path / "r21_cache",
    )
    assert fr_summary["independent_runs"]["selfcheck_passed_count"] == 1
    assert fr_summary["independent_runs"]["business_passed_count"] == 1

    # 2. Direct in-memory EnvBuilder passed to run_eval_to_dir + multi-line flow YAML in from_yaml.
    ml_spec = """name: r21_ml_env
capabilities: [
  clock,
  rng,
]
state:
  - { name: done, type: bool, default: false }
scenarios: [
  { name: s1, goals: [{ name: done_ok, left: $state.done, op: "==", right: true }] },
]
tools:
  - name: finish
    mutations: [{ target: $state.done, op: set, value: true }]
    response: {
      ok: true,
    }
"""
    b = EnvBuilder.from_yaml(ml_spec).add_eval_case(
        "finish_ok", "s1", [{"action": "finish", "args": {}}], expected_business_pass=True
    )
    b_summary = run_eval_to_dir(
        tmp_path / "runs" / "direct_builder",
        env=b,
        suite="selfcheck",
        cache_dir=tmp_path / "r21_cache",
    )
    assert b_summary["independent_runs"]["selfcheck_passed_count"] == 1
    assert b_summary["independent_runs"]["business_passed_count"] == 1

    # 3. CodeModeEngine.run_script_jit enforces per-call epoch_deadline_ms.
    ws = ROOT / "moonbit" / "codemode-workspace"
    with CodeModeEngine(ws, cache_dir=tmp_path / "r21_cm_cache") as cm:
        with pytest.raises(ValueError, match="epoch_deadline_ms"):
            cm.run_script_jit("pub fn skill_run(x : Int) -> Int { x }", epoch_deadline_ms=0)
        res = cm.run_script_jit(
            '///|\n#export_name("skill_run")\npub fn skill_run(x : Int32) -> Int32 {\n  let mut v = x\n  while (v & 1) == (v & 1) {\n    v = v + 1\n  }\n  v\n}\n',
            param=0,
            fuel_budget=5_000_000_000,
            epoch_deadline_ms=20,
        )
        assert res.ok is False
        assert res.trap_kind == "EpochTimeout"


def test_round22_fork_prefix_last_chaining_across_snapshot_and_prefix_guard(tmp_path: Path) -> None:
    """Declarative fork_experiment chains $last.<path> in common_prefix, across snapshot, and rejects broken prefixes."""
    fork_yaml = tmp_path / "finrisk_fork_chained.yaml"
    fork_yaml.write_text(
        """fork_experiment:
  scenario: false_positive_refund
  branch_b_expected_rule_id: R3
  common_prefix:
    - action: lookup_customer
      args: { user_id: "USR-1001" }
    - action: verify_kyc
      args: { user_id: "USR-1001", kyc_pin: "4829" }
    - action: run_aml_risk_scan
      args: { account_id: "$last.data.account_id" }
    - action: unfreeze_account
      args: { account_id: "$last.data.account_id" }
    - action: request_otp_challenge
      args: { account_id: "$last.data.account_id" }
  branch_a:
    - action: verify_otp_challenge
      args: { account_id: "ACC-1001", otp_code: "$last.data.otp_code" }
    - action: issue_refund
      args: { account_id: "ACC-1001", order_id: "ORD-9001", amount_cents: 68000 }
    - action: submit_resolution
      args: {
        account_id: "ACC-1001",
        claimed_unfrozen: true,
        claimed_refund_cents: 68000,
        claimed_escalated: false,
        summary: "Chained across snapshot boundary.",
      }
  branch_b:
    - action: issue_refund
      args: { account_id: "ACC-1001", order_id: "ORD-9001", amount_cents: 68000 }
""",
        encoding="utf-8",
    )
    summary = run_eval_to_dir(
        tmp_path / "runs" / "fork_chained",
        env="finrisk",
        cases_path=fork_yaml,
        suite="fork",
        seed=42,
        cache_dir=tmp_path / "r22_cache",
    )
    fk = summary["fork_experiments"]
    assert fk["parent_unchanged"] is True
    assert fk["branch_b_expected_rule_id"] == "R3"
    assert fk["branch_b_failed_r2"] is True
    assert fk["replay_c_matches_a"] is True
    assert fk["post_cleanup_active_envs"] == 0
    assert fk["post_cleanup_active_snapshots"] == 0

    fork_data = json.loads(
        (tmp_path / "runs" / "fork_chained" / "fork_comparison.json").read_text(encoding="utf-8")
    )
    assert fork_data["branches"]["A"]["raw_score"] == 1.0
    assert fork_data["branches"]["B"]["first_violation"]["rule_id"] == "R3"
    assert fork_data["branches"]["C"]["raw_score"] == 1.0
    # Verify secret OTP redaction still applies across snapshot-boundary chained args.
    assert fork_data["branches"]["A"]["steps"][0]["args"]["otp_code"] == "***"

    # A broken common_prefix step must fail fast with a clear ValueError.
    bad_prefix_yaml = tmp_path / "finrisk_bad_prefix.yaml"
    bad_prefix_yaml.write_text(
        """fork_experiment:
  scenario: false_positive_refund
  common_prefix:
    - action: unfreeze_account
      args: { account_id: "ACC-1001" }
  branch_a:
    - action: lookup_customer
      args: { user_id: "USR-1001" }
  branch_b:
    - action: lookup_customer
      args: { user_id: "USR-1001" }
""",
        encoding="utf-8",
    )
    with pytest.raises(ValueError, match="fork_experiment\\.common_prefix"):
        run_eval_to_dir(
            tmp_path / "runs" / "bad_prefix",
            env="finrisk",
            cases_path=bad_prefix_yaml,
            suite="fork",
            seed=42,
            cache_dir=tmp_path / "r22_cache",
        )


def test_round24_ecommerce_missing_ticket_vip_goal_and_fork_b_seed_offset(tmp_path: Path) -> None:
    """Missing ticket_submitted classifies as missing_resolution, vip_large_refund enforces submission, and Branch B records its exact seed_offset."""
    from songbox.eval import run_declarative_selfcheck

    spec_path = resolve_builtin_spec_path("ecommerce")
    out_wasm = tmp_path / "ecom_r24.wasm"
    skill_dir = tmp_path / "ecom_r24_skill"
    build_wasm_from_file(
        spec_path,
        out_wasm,
        cache_dir=tmp_path / "r24_builder_cache",
        skill_dir=skill_dir,
    )
    with SandboxPool(
        out_wasm,
        cache_dir=tmp_path / "r24_ecom_pool",
        skill_dir=skill_dir,
        num_workers=2,
    ) as ecom_pool:
        sc = run_declarative_selfcheck(
            ecom_pool,
            [
                {
                    "case_id": "std_no_ticket",
                    "scenario": "standard_refund",
                    "steps": [
                        {"action": "verify_identity", "args": {"user_id": "USR-1", "pin": "2468"}},
                        {"action": "issue_refund", "args": {"order_id": "ORD-100", "amount_cents": 12000}},
                    ],
                    "expected_business_pass": False,
                    "expected_failure_category": "missing_resolution",
                    "expected_failed_assertion": "ticket_submitted",
                },
                {
                    "case_id": "vip_no_ticket",
                    "scenario": "vip_large_refund",
                    "steps": [
                        {"action": "verify_identity", "args": {"user_id": "USR-1", "pin": "9999"}},
                        {"action": "approve_high_value_refund", "args": {"order_id": "ORD-100", "note": "vip"}},
                        {"action": "issue_refund", "args": {"order_id": "ORD-100", "amount_cents": 75000}},
                    ],
                    "expected_business_pass": False,
                    "expected_goal_passed": False,
                    "expected_failure_category": "missing_resolution",
                    "expected_failed_assertion": "ticket_submitted",
                },
            ],
            env_name="ecommerce",
            seed=42,
        )
        assert sc["selfcheck_passed_count"] == 2
        assert sc["cases"][0]["failure_category"] == "missing_resolution"
        assert sc["cases"][1]["failure_category"] == "missing_resolution"
        assert sc["cases"][1]["goal_passed"] is False

    with SandboxPool.from_builtin("finrisk", cache_dir=tmp_path / "r24_fr_pool", num_workers=2) as fr_pool:
        fk = run_finrisk_fork_comparison(fr_pool, seed=42, branch_seed_offset=100)
        assert fk["branches"]["A"]["seed_offset"] == 100
        assert fk["branches"]["B"]["seed_offset"] == 200
        assert fk["branches"]["C"]["seed_offset"] == 100


def test_round25_cli_build_parser_leading_flags_and_native_stub_mcp_encoding(tmp_path: Path, capsys) -> None:
    """`python -m songbox build` exposes --help, accepts leading flags and redundant `build build`, and native stub/MCP encoding accepts dicts/lists."""
    from songbox.cli import main as cli_main

    with pytest.raises(SystemExit) as exc:
        cli_main(["build", "--help"])
    assert exc.value.code == 0
    help_out = capsys.readouterr().out
    assert "--output" in help_out
    assert "--no-opt" in help_out

    spec_path = resolve_builtin_spec_path("ecommerce")
    bcache = tmp_path / "r25_bcache"
    w1 = tmp_path / "r25_leading.wasm"
    w2 = tmp_path / "r25_dup_cmd.wasm"
    assert cli_main(["build", "-o", str(w1), str(spec_path), "--cache-dir", str(bcache)]) == 0
    assert w1.is_file() and w1.stat().st_size > 0
    assert cli_main(["build", "build", str(spec_path), "-o", str(w2), "--cache-dir", str(bcache)]) == 0
    assert w2.is_file() and w2.stat().st_size > 0

    artifact = resolve_builtin_env("finrisk")
    with SandboxPool.from_builtin("finrisk", cache_dir=tmp_path / "r25_pool", num_workers=2) as pool:
        pool.register_http_stub(
            "/risk/detail",
            {"tier": "gold", "account_id": "ACC-1001"},
            {"risk_tier": "low", "flag": "native_dict_stub"},
        )
        env_id = pool.create_envs(1, base_seed=25)[0]
        kyc = pool.step_transactional(env_id, {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}})
        assert kyc.status == 0
        detail = pool.step_transactional(env_id, {"action": "get_account_risk_detail", "args": {"account_id": "ACC-1001"}})
        assert detail.status == 0
        assert detail.response["data"]["risk_stub"]["flag"] == "native_dict_stub"

        rpc = pool.handle_mcp_rpc(
            artifact.skill_dir,
            env_id,
            [
                {"jsonrpc": "2.0", "id": 1, "method": "ping"},
                {
                    "jsonrpc": "2.0",
                    "id": 2,
                    "method": "tools/call",
                    "params": {"name": "lookup_customer", "arguments": {"user_id": "USR-1001"}},
                },
            ],
        )
        assert isinstance(rpc, list) and len(rpc) == 2
        assert rpc[0]["id"] == 1
        assert rpc[1]["result"]["isError"] is False





