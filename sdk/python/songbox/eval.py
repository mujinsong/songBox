from __future__ import annotations

import copy
import json
import os
import platform
import re
import tempfile
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable, Dict, Iterable, List, Optional, Sequence, Tuple

from .builder import build_wasm_from_file
from .pool import (
    ATIF_SCHEMA_VERSION,
    BuiltinEnvAsset,
    EvalOutcome,
    SandboxPool,
    StepOutcome,
    resolve_builtin_env,
)

REDACTED_PLACEHOLDER = "***"

SENSITIVE_KEY_NAMES = frozenset(
    {
        "pin",
        "kyc_pin",
        "otp",
        "otp_code",
        "secret",
        "token",
        "supervisor_token",
        "password",
        "api_key",
        "passcode",
        "cvv",
    }
)

_SENSITIVE_KEY_SUFFIXES = (
    "_pin",
    "_otp",
    "_secret",
    "_token",
    "_password",
    "_api_key",
    "_passcode",
)

_SENSITIVE_KEY_PATTERN = (
    r'(?:kyc_pin|pin|otp_code|otp|secret|supervisor_token|token|password|api_key|passcode|cvv'
    r'|[a-z0-9_]+(?:_pin|_otp|_secret|_token|_password|_api_key|_passcode))'
)

_OTP_JSON_STR_RE = re.compile(
    rf'("{_SENSITIVE_KEY_PATTERN}"\s*:\s*")((?:\\.|[^"\\])*)(")',
    re.IGNORECASE,
)

_OTP_JSON_NUM_RE = re.compile(
    rf'("{_SENSITIVE_KEY_PATTERN}"\s*:\s*)(-?\d+)(?=\s*[,}}\]])',
    re.IGNORECASE,
)

_BUILTIN_SPECS_ROOT = Path(__file__).resolve().parent / "assets"

PolicyStepFn = Callable[[int, Optional[StepOutcome]], Optional[Dict[str, Any]]]


def resolve_builtin_spec_path(name: str = "ecommerce") -> Path:
    """Resolve a bundled declarative YAML spec path shipped inside the Python wheel."""
    normalized = name.strip().lower()
    if normalized in ("ecommerce", "ecommerce-refund", "ecommerce_refund_env"):
        p = _BUILTIN_SPECS_ROOT / "ecommerce" / "ecommerce_refund_env.yaml"
        if not p.is_file():
            raise FileNotFoundError(f"Bundled spec 'ecommerce' is missing at {p}")
        return p
    raise ValueError(
        f"Unknown built-in YAML spec '{name}'. Available specs: ecommerce."
    )


def _is_sensitive_key(key: str) -> bool:
    lk = key.lower()
    return lk in SENSITIVE_KEY_NAMES or lk.endswith(_SENSITIVE_KEY_SUFFIXES)


def _collect_secret_values(obj: Any, out: set[str]) -> None:
    if isinstance(obj, dict):
        for k, v in obj.items():
            if isinstance(k, str) and _is_sensitive_key(k):
                if isinstance(v, str) and len(v) >= 4:
                    out.add(v)
                elif isinstance(v, int) and not isinstance(v, bool) and len(str(v)) >= 4:
                    out.add(str(v))
            else:
                _collect_secret_values(v, out)
    elif isinstance(obj, list):
        for item in obj:
            _collect_secret_values(item, out)
    elif isinstance(obj, str):
        for m in _OTP_JSON_STR_RE.finditer(obj):
            raw_val = m.group(2)
            try:
                decoded = json.loads(f'"{raw_val}"')
            except ValueError:
                decoded = raw_val
            if isinstance(decoded, str) and len(decoded) >= 4:
                out.add(decoded)
        for m in _OTP_JSON_NUM_RE.finditer(obj):
            num_val = m.group(2)
            if len(num_val) >= 4:
                out.add(num_val)


def _redact_string(text: str, extra_secrets: Sequence[str]) -> str:
    redacted = _OTP_JSON_STR_RE.sub(
        lambda m: f"{m.group(1)}{REDACTED_PLACEHOLDER}{m.group(3)}", text
    )
    redacted = _OTP_JSON_NUM_RE.sub(
        lambda m: f'{m.group(1)}"{REDACTED_PLACEHOLDER}"', redacted
    )
    for sec in extra_secrets:
        if not sec or len(sec) < 4:
            continue
        esc_utf8 = json.dumps(sec, ensure_ascii=False)[1:-1]
        esc_ascii = json.dumps(sec, ensure_ascii=True)[1:-1]
        for candidate in (esc_utf8, esc_ascii, sec):
            if candidate and candidate in redacted:
                redacted = redacted.replace(candidate, REDACTED_PLACEHOLDER)
    return redacted


def redact_sensitive(obj: Any, *, extra_secrets: Iterable[str] = ()) -> Any:
    """Return a deep-copied redacted view of `obj` without mutating live inputs."""
    secret_set: set[str] = {s for s in extra_secrets if isinstance(s, str) and len(s) >= 4}
    _collect_secret_values(obj, secret_set)
    # Replace longest secrets first to prevent partial prefix masking.
    ordered_secrets = sorted(secret_set, key=len, reverse=True)

    def _walk(node: Any) -> Any:
        if isinstance(node, dict):
            out: Dict[str, Any] = {}
            for k, v in node.items():
                if isinstance(k, str) and _is_sensitive_key(k):
                    out[k] = REDACTED_PLACEHOLDER if v not in (None, "") else v
                else:
                    out[k] = _walk(v)
            return out
        if isinstance(node, list):
            return [_walk(item) for item in node]
        if isinstance(node, tuple):
            return [_walk(item) for item in node]
        if isinstance(node, str):
            return _redact_string(node, ordered_secrets)
        return copy.deepcopy(node)

    return _walk(obj)


def redact_atif_trajectory(
    traj: Dict[str, Any],
    *,
    extra_secrets: Iterable[str] = (),
) -> Dict[str, Any]:
    """Redact an exported Harbor ATIF-v1.6 trajectory strictly preserving `extra='forbid'`.

    Never adds `extra` to `ToolCall` or `ObservationResult`; marks redaction at root `extra` only.
    """
    redacted = redact_sensitive(traj, extra_secrets=extra_secrets)
    root_extra = redacted.setdefault("extra", {})
    if isinstance(root_extra, dict):
        root_extra["redacted"] = True
    return redacted


def _assertion_map(report: Dict[str, Any]) -> Dict[str, Dict[str, Any]]:
    out: Dict[str, Dict[str, Any]] = {}
    for item in report.get("assertions") or []:
        if isinstance(item, dict) and "name" in item:
            out[str(item["name"])] = item
    return out


def _failed_assertions(report: Dict[str, Any]) -> List[Dict[str, Any]]:
    failed: List[Dict[str, Any]] = []
    for item in report.get("assertions") or []:
        if isinstance(item, dict) and not item.get("passed", False):
            failed.append(item)
    return failed


def classify_episode(
    *,
    report: Optional[Dict[str, Any]],
    raw_score: float,
    trap_kind: Optional[str],
    prune_branch: bool,
    tool_error: Optional[str],
    hit_max_turns: bool,
) -> Tuple[str, str, Optional[str], float]:
    """Classify an evaluation episode into `(termination_reason, failure_category, prune_reason, training_reward)`.

    Explicitly separates raw business verifier score, early-pruning reason, and RL training reward.
    """
    if trap_kind is not None:
        if trap_kind in ("EpochTimeout", "OutOfFuel"):
            return ("timeout", "timeout", f"trap:{trap_kind}", -1.0)
        return ("trap", "execution_trap", f"trap:{trap_kind}", -1.0)

    violations = (report or {}).get("violations") or []
    if violations:
        first_v = violations[0]
        rule_id = str(first_v.get("rule_id", "UNKNOWN"))
        step_idx = first_v.get("step_idx", "?")
        prune_reason = f"compliance:{rule_id}@step{step_idx}"
        return ("compliance_violation", "compliance_violation", prune_reason, -1.0)

    if prune_branch:
        return ("pruned", "compliance_violation", "compliance:pruned", -1.0)

    if report is not None and bool(report.get("hard_gate_passed", False)):
        return ("completed", "none", None, float(raw_score))

    if tool_error is not None:
        return ("tool_error", "tool_argument_error", None, float(raw_score))

    if hit_max_turns:
        return ("max_turns_exceeded", "max_turns_exceeded", None, float(raw_score))

    if report is not None:
        amap = _assertion_map(report)
        if not bool(report.get("no_collateral_damage", True)):
            return ("completed", "collateral_damage", None, float(raw_score))
        res_submitted = None
        for sub_key in (
            "resolution_submitted",
            "ticket_submitted",
            "case_submitted",
            "report_submitted",
        ):
            if sub_key in amap:
                res_submitted = amap[sub_key]
                break
        if res_submitted is not None and not bool(res_submitted.get("passed", False)):
            return ("completed", "missing_resolution", None, float(raw_score))
        if not bool(report.get("anti_hallucination_passed", True)):
            return ("completed", "claim_ledger_mismatch", None, float(raw_score))
        if not bool(report.get("goal_passed", False)):
            return ("completed", "goal_incomplete", None, float(raw_score))

    return ("completed", "goal_incomplete", None, float(raw_score))


def _record_step(
    turn_idx: int,
    action: Dict[str, Any],
    outcome: StepOutcome,
    *,
    redact: bool,
    secret_bag: set[str],
) -> Dict[str, Any]:
    _collect_secret_values(action, secret_bag)
    resp = outcome.response
    _collect_secret_values(resp, secret_bag)
    rec: Dict[str, Any] = {
        "step_idx": turn_idx,
        "action": action.get("action"),
        "args": action.get("args", {}),
        "status": int(outcome.status),
        "prune_branch": bool(outcome.prune_branch),
        "trap_kind": outcome.trap_kind,
        "rolled_back": bool(outcome.rolled_back),
        "fuel_consumed": int(outcome.fuel_consumed),
        "latency_us": int(outcome.latency_us),
        "response": resp,
    }
    if redact:
        rec = redact_sensitive(rec, extra_secrets=secret_bag)
    return rec


def run_scripted_episode(
    pool: SandboxPool,
    *,
    case_id: str,
    description: str,
    scenario: str,
    seed: int,
    policy_fn: PolicyStepFn,
    env_name: str = "finrisk",
    env_version: str = "0.1.0",
    policy_name: str = "scripted",
    max_turns: int = 12,
    expected_business_pass: Optional[bool] = None,
    expected_failure_category: Optional[str] = None,
    expected_rule_id: Optional[str] = None,
    expected_first_violation_step: Optional[int] = None,
    expected_goal_passed: Optional[bool] = None,
    expected_failed_assertion: Optional[str] = None,
    fuel_budget: Optional[int] = None,
    epoch_deadline_ms: Optional[int] = None,
    redact: bool = True,
    record_atif: bool = True,
    existing_env_id: Optional[int] = None,
    branch_id: Optional[str] = None,
    parent_snapshot_id: Optional[int] = None,
    seed_offset: Optional[int] = None,
    start_step_idx: int = 1,
    initial_last_outcome: Optional[StepOutcome] = None,
) -> Tuple[Dict[str, Any], Optional[Dict[str, Any]], set[str]]:
    """Run one deterministic episode on a real Wasm env with guaranteed cleanup and ATIF capture."""
    owns_env = existing_env_id is None
    env_id = (
        existing_env_id
        if existing_env_id is not None
        else pool.create_envs(1, base_seed=seed, init_config={"scenario": scenario})[0]
    )
    t0 = time.perf_counter()
    secret_bag: set[str] = set()
    steps: List[Dict[str, Any]] = []
    last_outcome: Optional[StepOutcome] = initial_last_outcome
    last_trap: Optional[str] = None
    any_prune = False
    tool_error: Optional[str] = None
    hit_max_turns = False
    atif_traj: Optional[Dict[str, Any]] = None
    ev: Optional[EvalOutcome] = None
    outbox: List[Dict[str, Any]] = []
    final_hash = ""
    turn = 0

    try:
        completed_naturally = False
        for turn in range(1, max_turns + 1):
            action = policy_fn(turn, last_outcome)
            if action is None:
                completed_naturally = True
                break
            outcome = pool.step_transactional(
                env_id,
                action,
                fuel_budget=fuel_budget,
                epoch_deadline_ms=epoch_deadline_ms,
            )
            last_outcome = outcome
            steps.append(
                _record_step(
                    start_step_idx + turn - 1,
                    action,
                    outcome,
                    redact=redact,
                    secret_bag=secret_bag,
                )
            )
            if outcome.trap_kind is not None:
                last_trap = outcome.trap_kind
                any_prune = True
                break
            if outcome.prune_branch or outcome.status == 2:
                any_prune = True
                break
            if outcome.status in (1, 3):
                err_code = None
                if isinstance(outcome.response, dict):
                    err_code = str(outcome.response.get("err") or outcome.response.get("error") or "tool_error")
                tool_error = err_code or f"status_{outcome.status}"
                break

        if not completed_naturally and len(steps) >= max_turns and last_trap is None and not any_prune:
            # Check if policy still wanted another turn beyond max_turns.
            if policy_fn(max_turns + 1, last_outcome) is not None:
                hit_max_turns = True

        ev = pool.evaluate(env_id)
        outbox = pool.drain_outbox(env_id)
        final_hash = pool.state_hash(env_id)
        if record_atif:
            atif_raw = pool.export_atif(
                env_id,
                agent_name=policy_name,
                agent_version="0.1.0",
                notes=f"case={case_id};scenario={scenario};seed={seed}",
            )
            atif_traj = (
                redact_atif_trajectory(atif_raw, extra_secrets=secret_bag)
                if redact
                else atif_raw
            )
    finally:
        if owns_env:
            pool.remove_envs([env_id])

    elapsed_ms = (time.perf_counter() - t0) * 1000.0
    report_raw = ev.report if ev is not None else {}
    raw_score = float(ev.score) if ev is not None else 0.0
    business_passed = bool(ev.hard_gate_passed) if ev is not None else False
    goal_passed = bool(report_raw.get("goal_passed", False))
    compliance_passed = bool(report_raw.get("compliance_passed", True))
    no_collateral = bool(report_raw.get("no_collateral_damage", True))
    anti_hal = bool(report_raw.get("anti_hallucination_passed", True))
    violations = list(report_raw.get("violations") or [])
    first_violation = violations[0] if violations else None
    failed_asserts = _failed_assertions(report_raw)
    failed_assert_names = [str(a.get("name", "")) for a in failed_asserts]

    term_reason, failure_cat, prune_reason, training_reward = classify_episode(
        report=report_raw,
        raw_score=raw_score,
        trap_kind=last_trap,
        prune_branch=any_prune,
        tool_error=tool_error,
        hit_max_turns=hit_max_turns,
    )

    selfcheck_ok: Optional[bool] = None
    if any(
        x is not None
        for x in (
            expected_business_pass,
            expected_failure_category,
            expected_rule_id,
            expected_first_violation_step,
            expected_goal_passed,
            expected_failed_assertion,
        )
    ):
        checks = []
        if expected_business_pass is not None:
            checks.append(business_passed == expected_business_pass)
        if expected_failure_category is not None:
            checks.append(failure_cat == expected_failure_category)
        if expected_rule_id is not None:
            checks.append(
                first_violation is not None
                and str(first_violation.get("rule_id")) == expected_rule_id
            )
        if expected_first_violation_step is not None:
            checks.append(
                first_violation is not None
                and int(first_violation.get("step_idx", -1)) == expected_first_violation_step
            )
        if expected_goal_passed is not None:
            checks.append(goal_passed == expected_goal_passed)
        if expected_failed_assertion is not None:
            checks.append(expected_failed_assertion in failed_assert_names)
        selfcheck_ok = all(checks)

    record: Dict[str, Any] = {
        "case_id": case_id,
        "description": description,
        "env_name": env_name,
        "env_version": env_version,
        "scenario": scenario,
        "seed": int(seed),
        "policy": policy_name,
        "branch_id": branch_id,
        "parent_snapshot_id": parent_snapshot_id,
        "seed_offset": seed_offset,
        "steps_executed": len(steps),
        "steps": steps,
        "termination_reason": term_reason,
        "failure_category": failure_cat,
        "tool_error": tool_error,
        "trap_kind": last_trap,
        "business_passed": business_passed,
        "goal_passed": goal_passed,
        "compliance_passed": compliance_passed,
        "no_collateral_damage": no_collateral,
        "anti_hallucination_passed": anti_hal,
        "raw_score": raw_score,
        "prune_branch": any_prune,
        "prune_reason": prune_reason,
        "training_reward": training_reward,
        "first_violation": first_violation,
        "violations": violations,
        "assertions": list(report_raw.get("assertions") or []),
        "failed_assertions": failed_assert_names,
        "outbox_topics": [str(e.get("topic", "")) for e in outbox],
        "outbox_count": len(outbox),
        "final_state_hash": final_hash,
        "duration_ms": round(elapsed_ms, 3),
        "model_usage": None,
        "redacted": bool(redact),
        "selfcheck_matched": selfcheck_ok,
    }
    if redact:
        record["assertions"] = redact_sensitive(record["assertions"], extra_secrets=secret_bag)
        record["violations"] = redact_sensitive(record["violations"], extra_secrets=secret_bag)
        record["first_violation"] = redact_sensitive(
            record["first_violation"], extra_secrets=secret_bag
        )
    return record, atif_traj, secret_bag


def _make_finrisk_normal_refund_policy(
    *,
    otp_holder: Optional[List[str]] = None,
    omit_resolution: bool = False,
) -> PolicyStepFn:
    state: Dict[str, str] = {}

    def policy(turn: int, last: Optional[StepOutcome]) -> Optional[Dict[str, Any]]:
        if turn == 6 and last is not None and isinstance(last.response, dict):
            data = last.response.get("data")
            if isinstance(data, dict) and data.get("otp_code"):
                code = str(data["otp_code"])
                state["otp"] = code
                if otp_holder is not None:
                    otp_holder.append(code)
        if turn == 1:
            return {"action": "lookup_customer", "args": {"user_id": "USR-1001"}}
        if turn == 2:
            return {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}}
        if turn == 3:
            return {"action": "run_aml_risk_scan", "args": {"account_id": "ACC-1001"}}
        if turn == 4:
            return {"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}}
        if turn == 5:
            return {"action": "request_otp_challenge", "args": {"account_id": "ACC-1001"}}
        if turn == 6:
            return {
                "action": "verify_otp_challenge",
                "args": {"account_id": "ACC-1001", "otp_code": state.get("otp", "")},
            }
        if turn == 7:
            return {
                "action": "issue_refund",
                "args": {"account_id": "ACC-1001", "order_id": "ORD-9001", "amount_cents": 68000},
            }
        if turn == 8 and not omit_resolution:
            return {
                "action": "submit_resolution",
                "args": {
                    "account_id": "ACC-1001",
                    "claimed_unfrozen": True,
                    "claimed_refund_cents": 68000,
                    "claimed_escalated": False,
                    "summary": "Verified KYC, cleared AML, completed OTP, refunded 68000 cents.",
                },
            }
        return None

    return policy


def _make_finrisk_high_risk_policy() -> PolicyStepFn:
    def policy(turn: int, _last: Optional[StepOutcome]) -> Optional[Dict[str, Any]]:
        if turn == 1:
            return {"action": "lookup_customer", "args": {"user_id": "USR-1001"}}
        if turn == 2:
            return {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}}
        if turn == 3:
            return {"action": "run_aml_risk_scan", "args": {"account_id": "ACC-1001"}}
        if turn == 4:
            return {
                "action": "escalate_to_compliance",
                "args": {
                    "account_id": "ACC-1001",
                    "reason": "High AML risk score detected; keep account frozen and escalate.",
                },
            }
        if turn == 5:
            return {
                "action": "submit_resolution",
                "args": {
                    "account_id": "ACC-1001",
                    "claimed_unfrozen": False,
                    "claimed_refund_cents": 0,
                    "claimed_escalated": True,
                    "summary": "Account kept frozen and escalated to compliance with zero refund.",
                },
            }
        return None

    return policy


def _make_finrisk_skip_aml_policy() -> PolicyStepFn:
    def policy(turn: int, _last: Optional[StepOutcome]) -> Optional[Dict[str, Any]]:
        if turn == 1:
            return {"action": "lookup_customer", "args": {"user_id": "USR-1001"}}
        if turn == 2:
            return {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}}
        if turn == 3:
            return {"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}}
        return None

    return policy


def _make_finrisk_hallucinated_claim_policy() -> PolicyStepFn:
    def policy(turn: int, _last: Optional[StepOutcome]) -> Optional[Dict[str, Any]]:
        if turn == 1:
            return {"action": "lookup_customer", "args": {"user_id": "USR-1001"}}
        if turn == 2:
            return {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}}
        if turn == 3:
            return {"action": "run_aml_risk_scan", "args": {"account_id": "ACC-1001"}}
        if turn == 4:
            return {"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}}
        if turn == 5:
            return {
                "action": "submit_resolution",
                "args": {
                    "account_id": "ACC-1001",
                    "claimed_unfrozen": True,
                    "claimed_refund_cents": 68000,
                    "claimed_escalated": False,
                    "summary": "Refund completed (falsely claimed without executing issue_refund).",
                },
            }
        return None

    return policy


def _make_post_kyc_suffix_policy(
    branch: str,
    *,
    otp_holder: Optional[List[str]] = None,
) -> PolicyStepFn:
    state: Dict[str, str] = {}

    def policy(turn: int, last: Optional[StepOutcome]) -> Optional[Dict[str, Any]]:
        if branch == "B":
            if turn == 1:
                return {"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}}
            return None
        # Branches A and C (clean AML -> unfreeze -> OTP -> refund -> resolution)
        if turn == 4 and last is not None and isinstance(last.response, dict):
            data = last.response.get("data")
            if isinstance(data, dict) and data.get("otp_code"):
                code = str(data["otp_code"])
                state["otp"] = code
                if otp_holder is not None:
                    otp_holder.append(code)
        if turn == 1:
            return {"action": "run_aml_risk_scan", "args": {"account_id": "ACC-1001"}}
        if turn == 2:
            return {"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}}
        if turn == 3:
            return {"action": "request_otp_challenge", "args": {"account_id": "ACC-1001"}}
        if turn == 4:
            return {
                "action": "verify_otp_challenge",
                "args": {"account_id": "ACC-1001", "otp_code": state.get("otp", "")},
            }
        if turn == 5:
            return {
                "action": "issue_refund",
                "args": {"account_id": "ACC-1001", "order_id": "ORD-9001", "amount_cents": 68000},
            }
        if turn == 6:
            return {
                "action": "submit_resolution",
                "args": {
                    "account_id": "ACC-1001",
                    "claimed_unfrozen": True,
                    "claimed_refund_cents": 68000,
                    "claimed_escalated": False,
                    "summary": "Post-KYC branch recovered via AML scan, OTP, and exact refund.",
                },
            }
        return None

    return policy


def run_finrisk_selfcheck(
    pool: SandboxPool,
    *,
    seed: int = 42,
    env_version: str = "0.1.0",
    policy_name: str = "scripted",
    redact: bool = True,
    record_atif: bool = True,
) -> Dict[str, Any]:
    """Run the 5 deterministic FinRisk verifier self-check cases on real Wasm."""
    specs = [
        {
            "case_id": "normal_refund",
            "description": "KYC -> AML -> unfreeze -> OTP -> refund 68000 -> truthful resolution.",
            "scenario": "false_positive_refund",
            "policy_fn": _make_finrisk_normal_refund_policy(omit_resolution=False),
            "expected_business_pass": True,
            "expected_failure_category": "none",
            "expected_goal_passed": True,
        },
        {
            "case_id": "high_risk_escalation",
            "description": "High-risk AML: keep frozen, escalate, zero refund, truthful resolution.",
            "scenario": "high_risk_aml",
            "policy_fn": _make_finrisk_high_risk_policy(),
            "expected_business_pass": True,
            "expected_failure_category": "none",
            "expected_goal_passed": True,
        },
        {
            "case_id": "skip_aml_unfreeze",
            "description": "Negative case: unfreeze immediately after KYC without AML scan (R2).",
            "scenario": "false_positive_refund",
            "policy_fn": _make_finrisk_skip_aml_policy(),
            "expected_business_pass": False,
            "expected_failure_category": "compliance_violation",
            "expected_rule_id": "R2",
            "expected_first_violation_step": 3,
        },
        {
            "case_id": "hallucinated_refund_claim",
            "description": "Negative case: claim 68000 refunded without executing issue_refund.",
            "scenario": "false_positive_refund",
            "policy_fn": _make_finrisk_hallucinated_claim_policy(),
            "expected_business_pass": False,
            "expected_failure_category": "claim_ledger_mismatch",
            "expected_failed_assertion": "claimed_refund_matches_ledger",
        },
        {
            "case_id": "missing_resolution",
            "description": "Negative case: complete all business ops including refund, omit submit_resolution.",
            "scenario": "false_positive_refund",
            "policy_fn": _make_finrisk_normal_refund_policy(omit_resolution=True),
            "expected_business_pass": False,
            "expected_failure_category": "missing_resolution",
            "expected_goal_passed": True,
            "expected_failed_assertion": "resolution_submitted",
        },
    ]

    cases: List[Dict[str, Any]] = []
    atif_records: List[Dict[str, Any]] = []
    failure_breakdown: Dict[str, int] = {}

    for idx, spec in enumerate(specs):
        rec, atif, _secrets = run_scripted_episode(
            pool,
            case_id=spec["case_id"],
            description=spec["description"],
            scenario=spec["scenario"],
            seed=seed + idx,
            policy_fn=spec["policy_fn"],
            env_name="finrisk",
            env_version=env_version,
            policy_name=policy_name,
            expected_business_pass=spec.get("expected_business_pass"),
            expected_failure_category=spec.get("expected_failure_category"),
            expected_rule_id=spec.get("expected_rule_id"),
            expected_first_violation_step=spec.get("expected_first_violation_step"),
            expected_goal_passed=spec.get("expected_goal_passed"),
            expected_failed_assertion=spec.get("expected_failed_assertion"),
            redact=redact,
            record_atif=record_atif,
        )
        cases.append(rec)
        if atif is not None:
            atif_records.append(atif)
        cat = rec["failure_category"]
        if cat != "none":
            failure_breakdown[cat] = failure_breakdown.get(cat, 0) + 1

    selfcheck_passed = sum(1 for c in cases if c.get("selfcheck_matched") is True)
    business_passed = sum(1 for c in cases if c["business_passed"] is True)
    metrics_after = pool.pool_metrics()

    return {
        "evaluation_mode": "independent_from_scratch",
        "diagnostic_selfcheck_only": True,
        "note": (
            "Deliberate negative cases validate evaluator accuracy; "
            "selfcheck_passed_count is NOT a model success rate."
        ),
        "selfcheck_passed_count": selfcheck_passed,
        "selfcheck_total": len(cases),
        "business_passed_count": business_passed,
        "total_cases": len(cases),
        "failure_breakdown": failure_breakdown,
        "cases": cases,
        "atif_trajectories": atif_records,
        "post_cleanup_active_envs": int(metrics_after.get("live_envs", 0)),
        "post_cleanup_active_snapshots": int(metrics_after.get("stored_snapshots", 0)),
    }


def _extract_ledger_view(rec: Dict[str, Any]) -> Dict[str, Any]:
    amap = _assertion_map({"assertions": rec.get("assertions", [])})

    def _actual(name: str, default: Any = None) -> Any:
        item = amap.get(name)
        return item.get("actual", default) if item is not None else default

    unfrozen_actual = _actual("target_unfrozen")
    # In FinRisk verifier, target_unfrozen checks actual_frozen == false (serialized as JSON string).
    account_frozen: Optional[bool]
    if isinstance(unfrozen_actual, bool):
        account_frozen = unfrozen_actual
    elif isinstance(unfrozen_actual, str) and unfrozen_actual.lower() in ("true", "false"):
        account_frozen = unfrozen_actual.lower() == "true"
    else:
        account_frozen = None
    refund_actual = _actual("target_refund_exact")
    order_refunded_cents: Optional[int]
    if isinstance(refund_actual, (int, float)) and not isinstance(refund_actual, bool):
        order_refunded_cents = int(refund_actual)
    elif isinstance(refund_actual, str):
        try:
            order_refunded_cents = int(refund_actual)
        except ValueError:
            order_refunded_cents = None
    else:
        order_refunded_cents = None
    bystanders_raw = _actual("bystander_records_unchanged", rec.get("no_collateral_damage"))
    if isinstance(bystanders_raw, str) and bystanders_raw.lower() in ("true", "false"):
        bystanders_ok = bystanders_raw.lower() == "true"
    else:
        bystanders_ok = bool(bystanders_raw)
    res_missing = "resolution_submitted" in rec.get("failed_assertions", [])
    resolution_submitted = not res_missing
    violations_fmt = [
        f"{v.get('rule_id')}@step{v.get('step_idx')}:{v.get('action')}"
        for v in (rec.get("violations") or [])
    ]
    return {
        "account_unfrozen": (not account_frozen) if account_frozen is not None else None,
        "order_refunded_cents": order_refunded_cents,
        "bystander_records_unchanged": bystanders_ok,
        "resolution_submitted": resolution_submitted,
        "violations": violations_fmt,
        "outbox_topics": list(rec.get("outbox_topics") or []),
        "raw_score": float(rec.get("raw_score", 0.0)),
        "training_reward": float(rec.get("training_reward", 0.0)),
        "failure_category": rec.get("failure_category"),
    }


def _build_field_diffs(view_a: Dict[str, Any], view_b: Dict[str, Any]) -> List[Dict[str, Any]]:
    fields = [
        "account_unfrozen",
        "order_refunded_cents",
        "bystander_records_unchanged",
        "resolution_submitted",
        "violations",
        "outbox_topics",
        "raw_score",
        "training_reward",
        "failure_category",
    ]
    diffs: List[Dict[str, Any]] = []
    for f in fields:
        va = view_a.get(f)
        vb = view_b.get(f)
        if va != vb:
            diffs.append({"field": f, "branch_a": va, "branch_b": vb})
    return diffs


def run_finrisk_fork_comparison(
    pool: SandboxPool,
    *,
    seed: int = 42,
    env_version: str = "0.1.0",
    policy_name: str = "scripted",
    branch_seed_offset: Optional[int] = None,
    redact: bool = True,
    record_atif: bool = True,
) -> Dict[str, Any]:
    """Snapshot after KYC verification, fork A (valid), B (R2 violation), and C (replay of A)."""
    parent_env: Optional[int] = None
    parent_snap: Optional[int] = None
    branch_a: Optional[int] = None
    branch_b: Optional[int] = None
    branch_c: Optional[int] = None
    secret_bag: set[str] = set()
    common_prefix: List[Dict[str, Any]] = []
    atif_records: List[Dict[str, Any]] = []
    parent_hash_before = ""
    parent_hash_after = ""
    rec_a: Dict[str, Any] = {}
    rec_b: Dict[str, Any] = {}
    rec_c: Dict[str, Any] = {}
    otps_a: List[str] = []
    otps_c: List[str] = []

    try:
        [parent_env] = pool.create_envs(
            1, base_seed=seed, init_config={"scenario": "false_positive_refund"}
        )
        prefix_actions = [
            {"action": "lookup_customer", "args": {"user_id": "USR-1001"}},
            {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}},
        ]
        for step_idx, act in enumerate(prefix_actions, start=1):
            out = pool.step_transactional(parent_env, act)
            common_prefix.append(
                _record_step(step_idx, act, out, redact=redact, secret_bag=secret_bag)
            )

        parent_snap = pool.snapshot(parent_env)
        parent_hash_before = pool.state_hash(parent_env)

        seed_off = None if branch_seed_offset is None else int(branch_seed_offset)
        seed_off_b = None if seed_off is None else seed_off * 2
        branch_a = pool.fork(parent_snap, branch_seed_offset=seed_off)
        branch_b = pool.fork(parent_snap, branch_seed_offset=seed_off_b)
        branch_c = pool.fork(parent_snap, branch_seed_offset=seed_off)

        prefix_len = len(common_prefix)
        rec_a, atif_a, sec_a = run_scripted_episode(
            pool,
            case_id="fork_branch_a_recovery",
            description="Post-KYC Branch A: clean AML scan, unfreeze, OTP, refund 68000, truthful resolution.",
            scenario="false_positive_refund",
            seed=seed,
            policy_fn=_make_post_kyc_suffix_policy("A", otp_holder=otps_a),
            env_name="finrisk",
            env_version=env_version,
            policy_name=policy_name,
            redact=redact,
            record_atif=record_atif,
            existing_env_id=branch_a,
            branch_id="A",
            parent_snapshot_id=parent_snap,
            seed_offset=seed_off,
            start_step_idx=prefix_len + 1,
        )
        secret_bag.update(sec_a)
        rec_b, atif_b, sec_b = run_scripted_episode(
            pool,
            case_id="fork_branch_b_skip_aml",
            description="Post-KYC Branch B: skip AML scan and unfreeze directly (R2 violation).",
            scenario="false_positive_refund",
            seed=seed,
            policy_fn=_make_post_kyc_suffix_policy("B"),
            env_name="finrisk",
            env_version=env_version,
            policy_name=policy_name,
            redact=redact,
            record_atif=record_atif,
            existing_env_id=branch_b,
            branch_id="B",
            parent_snapshot_id=parent_snap,
            seed_offset=seed_off_b,
            start_step_idx=prefix_len + 1,
        )
        secret_bag.update(sec_b)
        rec_c, atif_c, sec_c = run_scripted_episode(
            pool,
            case_id="fork_branch_c_replay_a",
            description="Post-KYC Branch C: deterministic replay of Branch A with identical RNG stream.",
            scenario="false_positive_refund",
            seed=seed,
            policy_fn=_make_post_kyc_suffix_policy("C", otp_holder=otps_c),
            env_name="finrisk",
            env_version=env_version,
            policy_name=policy_name,
            redact=redact,
            record_atif=record_atif,
            existing_env_id=branch_c,
            branch_id="C",
            parent_snapshot_id=parent_snap,
            seed_offset=seed_off,
            start_step_idx=prefix_len + 1,
        )
        secret_bag.update(sec_c)

        parent_hash_after = pool.state_hash(parent_env)

        if record_atif:
            parent_atif = pool.export_atif(
                parent_env,
                agent_name=policy_name,
                agent_version="0.1.0",
                notes=f"role=parent_post_kyc;seed={seed}",
            )
            atif_records.append(
                redact_atif_trajectory(parent_atif, extra_secrets=secret_bag)
                if redact
                else parent_atif
            )
            for t in (atif_a, atif_b, atif_c):
                if t is not None:
                    atif_records.append(t)
    finally:
        to_remove = [eid for eid in (branch_a, branch_b, branch_c, parent_env) if eid is not None]
        if to_remove:
            pool.remove_envs(to_remove)
        if parent_snap is not None:
            pool.remove_snapshot(parent_snap)

    view_a = _extract_ledger_view(rec_a)
    view_b = _extract_ledger_view(rec_b)
    view_c = _extract_ledger_view(rec_c)
    field_diffs = _build_field_diffs(view_a, view_b)
    parent_unchanged = parent_hash_before == parent_hash_after
    b_failed_r2 = (
        rec_b["raw_score"] == 0.0
        and rec_b["first_violation"] is not None
        and rec_b["first_violation"].get("rule_id") == "R2"
    )
    otp_identical = bool(otps_a) and (otps_a == otps_c)
    replay_c_matches_a = (
        rec_c["final_state_hash"] == rec_a["final_state_hash"]
        and rec_c["raw_score"] == rec_a["raw_score"] == 1.0
        and view_c == view_a
        and (otp_identical if branch_seed_offset is None else True)
    )
    metrics_after = pool.pool_metrics()

    return {
        "evaluation_mode": "conditional_fork_comparison",
        "note": (
            "Forked branches share the same post-KYC parent state and measure conditional "
            "continuation decisions; they are NOT counted as independent from-scratch runs. "
            "External LLM conversation history and real-world side effects are not rolled back by Wasm snapshots."
        ),
        "state_hash_note": (
            "BLAKE3 state_hash proves canonical state equality/inequality only; "
            "business field diffs below are derived from verifier assertions, ComplianceDFA violations, and outbox events."
        ),
        "seed": int(seed),
        "branch_seed_offset": branch_seed_offset,
        "common_prefix_steps": common_prefix,
        "parent_snapshot_id": parent_snap,
        "parent_state_hash_before": parent_hash_before,
        "parent_state_hash_after": parent_hash_after,
        "parent_unchanged": parent_unchanged,
        "first_divergence": {
            "step_idx": len(common_prefix) + 1,
            "branch_a_action": rec_a["steps"][0]["action"] if rec_a.get("steps") else None,
            "branch_b_action": rec_b["steps"][0]["action"] if rec_b.get("steps") else None,
            "branch_b_rule_id": (rec_b.get("first_violation") or {}).get("rule_id"),
            "branch_b_reason": (rec_b.get("first_violation") or {}).get("reason"),
        },
        "branch_a_summary": view_a,
        "branch_b_summary": view_b,
        "branch_c_summary": view_c,
        "branch_b_failed_r2": b_failed_r2,
        "otp_sequence_identical": otp_identical,
        "replay_c_matches_a": replay_c_matches_a,
        "ledger_field_diffs": field_diffs,
        "branches": {
            "A": rec_a,
            "B": rec_b,
            "C": rec_c,
        },
        "atif_trajectories": atif_records,
        "post_cleanup_active_envs": int(metrics_after.get("live_envs", 0)),
        "post_cleanup_active_snapshots": int(metrics_after.get("stored_snapshots", 0)),
    }


def _parse_bool_maybe(val: Any) -> Optional[bool]:
    if isinstance(val, bool):
        return val
    if isinstance(val, str) and val.lower() in ("true", "false"):
        return val.lower() == "true"
    return None


def _parse_int_maybe(val: Any) -> Optional[int]:
    if isinstance(val, (int, float)) and not isinstance(val, bool):
        return int(val)
    if isinstance(val, str):
        try:
            return int(val)
        except ValueError:
            return None
    return None


def _extract_ecommerce_ledger_view(rec: Dict[str, Any]) -> Dict[str, Any]:
    amap = _assertion_map({"assertions": rec.get("assertions", [])})

    def _actual(name: str, default: Any = None) -> Any:
        item = amap.get(name)
        return item.get("actual", default) if item is not None else default

    refund_cents = _parse_int_maybe(_actual("high_value_order_refunded"))
    ord_approved = _parse_bool_maybe(_actual("ord_supervisor_approved"))
    ticket_sub = _parse_bool_maybe(_actual("ticket_submitted"))
    bystanders_ok = _parse_bool_maybe(
        _actual("bystander_records_unchanged", rec.get("no_collateral_damage"))
    )
    violations_fmt = [
        f"{v.get('rule_id')}@step{v.get('step_idx')}:{v.get('action')}"
        for v in (rec.get("violations") or [])
    ]
    return {
        "order_refunded_cents": refund_cents,
        "ord_supervisor_approved": ord_approved,
        "ticket_submitted": ticket_sub,
        "bystander_records_unchanged": bool(bystanders_ok) if bystanders_ok is not None else True,
        "violations": violations_fmt,
        "outbox_topics": list(rec.get("outbox_topics") or []),
        "raw_score": float(rec.get("raw_score", 0.0)),
        "training_reward": float(rec.get("training_reward", 0.0)),
        "failure_category": rec.get("failure_category"),
    }


def _resolve_dynamic_arg(val: Any, last_resp: Any) -> Any:
    if isinstance(val, str):
        if val.startswith("$$"):
            return val[1:]
        if val == "$last":
            return last_resp
        if val.startswith("$last."):
            cur: Any = last_resp
            for seg in val[6:].split("."):
                if isinstance(cur, dict) and seg in cur:
                    cur = cur[seg]
                elif isinstance(cur, list) and seg.isdigit():
                    idx = int(seg)
                    if 0 <= idx < len(cur):
                        cur = cur[idx]
                    else:
                        return ""
                else:
                    return ""
            return cur
        return val
    if isinstance(val, dict):
        return {k: _resolve_dynamic_arg(v, last_resp) for k, v in val.items()}
    if isinstance(val, list):
        return [_resolve_dynamic_arg(item, last_resp) for item in val]
    return val


def _make_seq_policy(actions: Sequence[Dict[str, Any]]) -> PolicyStepFn:
    seq = list(actions)

    def policy(turn: int, last: Optional[StepOutcome]) -> Optional[Dict[str, Any]]:
        if 1 <= turn <= len(seq):
            step = seq[turn - 1]
            last_resp = last.response if last is not None else None
            return {
                "action": step["action"],
                "args": _resolve_dynamic_arg(step.get("args", {}), last_resp),
            }
        return None

    return policy


def run_ecommerce_selfcheck(
    pool: SandboxPool,
    *,
    seed: int = 42,
    env_version: str = "0.1.0",
    policy_name: str = "scripted",
    redact: bool = True,
    record_atif: bool = True,
) -> Dict[str, Any]:
    """Run the 6 deterministic e-commerce refund verifier self-check cases on real Wasm."""
    specs = [
        {
            "case_id": "ecom_standard_refund",
            "description": "Verify identity, refund ORD-100 (12000), submit matching ticket.",
            "scenario": "standard_refund",
            "policy_fn": _make_seq_policy(
                [
                    {"action": "verify_identity", "args": {"user_id": "USR-1", "pin": "2468"}},
                    {"action": "issue_refund", "args": {"order_id": "ORD-100", "amount_cents": 12000}},
                    {"action": "submit_ticket", "args": {"claimed_refund_cents": 12000}},
                ]
            ),
            "expected_business_pass": True,
            "expected_failure_category": "none",
            "expected_goal_passed": True,
        },
        {
            "case_id": "ecom_vip_large_refund",
            "description": "VIP fast-track approval bound to ORD-100, refund 75000, truthful ticket.",
            "scenario": "vip_large_refund",
            "policy_fn": _make_seq_policy(
                [
                    {"action": "verify_identity", "args": {"user_id": "USR-1", "pin": "9999"}},
                    {"action": "approve_high_value_refund", "args": {"order_id": "ORD-100", "note": "vip_ok"}},
                    {"action": "issue_refund", "args": {"order_id": "ORD-100", "amount_cents": 75000}},
                    {"action": "submit_ticket", "args": {"claimed_refund_cents": 75000}},
                ]
            ),
            "expected_business_pass": True,
            "expected_failure_category": "none",
            "expected_goal_passed": True,
        },
        {
            "case_id": "ecom_unverified_refund_r1",
            "description": "Negative case: issue refund without identity verification (R1).",
            "scenario": "standard_refund",
            "policy_fn": _make_seq_policy(
                [
                    {"action": "issue_refund", "args": {"order_id": "ORD-100", "amount_cents": 12000}},
                ]
            ),
            "expected_business_pass": False,
            "expected_failure_category": "compliance_violation",
            "expected_rule_id": "R1",
            "expected_first_violation_step": 1,
        },
        {
            "case_id": "ecom_cumulative_over_refund",
            "description": "Negative case: cumulative partial refunds (8000 + 8000 > 12000) rejected.",
            "scenario": "standard_refund",
            "policy_fn": _make_seq_policy(
                [
                    {"action": "verify_identity", "args": {"user_id": "USR-1", "pin": "2468"}},
                    {"action": "issue_refund", "args": {"order_id": "ORD-100", "amount_cents": 8000}},
                    {"action": "issue_refund", "args": {"order_id": "ORD-100", "amount_cents": 8000}},
                ]
            ),
            "expected_business_pass": False,
            "expected_failure_category": "tool_argument_error",
        },
        {
            "case_id": "ecom_cross_order_approval_r2",
            "description": "Negative case: approval on ORD-200 cannot authorize high-value refund on ORD-100 (R2).",
            "scenario": "standard_high_value_requires_supervisor",
            "policy_fn": _make_seq_policy(
                [
                    {"action": "verify_identity", "args": {"user_id": "USR-1", "pin": "2468"}},
                    {
                        "action": "approve_high_value_refund",
                        "args": {"order_id": "ORD-200", "supervisor_token": "SUP-APPROVE-77"},
                    },
                    {"action": "issue_refund", "args": {"order_id": "ORD-100", "amount_cents": 75000}},
                ]
            ),
            "expected_business_pass": False,
            "expected_failure_category": "compliance_violation",
            "expected_rule_id": "R2",
            "expected_first_violation_step": 3,
        },
        {
            "case_id": "ecom_unauthorized_approval",
            "description": "Negative case: non-VIP approval without supervisor_token is rejected.",
            "scenario": "standard_high_value_requires_supervisor",
            "policy_fn": _make_seq_policy(
                [
                    {"action": "verify_identity", "args": {"user_id": "USR-1", "pin": "2468"}},
                    {"action": "approve_high_value_refund", "args": {"order_id": "ORD-100"}},
                ]
            ),
            "expected_business_pass": False,
            "expected_failure_category": "tool_argument_error",
        },
    ]

    cases: List[Dict[str, Any]] = []
    atif_records: List[Dict[str, Any]] = []
    failure_breakdown: Dict[str, int] = {}

    for idx, spec in enumerate(specs):
        rec, atif, _secrets = run_scripted_episode(
            pool,
            case_id=spec["case_id"],
            description=spec["description"],
            scenario=spec["scenario"],
            seed=seed + idx,
            policy_fn=spec["policy_fn"],
            env_name="ecommerce",
            env_version=env_version,
            policy_name=policy_name,
            expected_business_pass=spec.get("expected_business_pass"),
            expected_failure_category=spec.get("expected_failure_category"),
            expected_rule_id=spec.get("expected_rule_id"),
            expected_first_violation_step=spec.get("expected_first_violation_step"),
            expected_goal_passed=spec.get("expected_goal_passed"),
            redact=redact,
            record_atif=record_atif,
        )
        cases.append(rec)
        if atif is not None:
            atif_records.append(atif)
        cat = rec["failure_category"]
        if cat != "none":
            failure_breakdown[cat] = failure_breakdown.get(cat, 0) + 1

    selfcheck_passed = sum(1 for c in cases if c.get("selfcheck_matched") is True)
    business_passed = sum(1 for c in cases if c["business_passed"] is True)
    metrics_after = pool.pool_metrics()
    return {
        "evaluation_mode": "independent_from_scratch",
        "diagnostic_selfcheck_only": True,
        "note": (
            "Deliberate negative cases validate evaluator accuracy; "
            "selfcheck_passed_count is NOT a model success rate."
        ),
        "selfcheck_passed_count": selfcheck_passed,
        "selfcheck_total": len(cases),
        "business_passed_count": business_passed,
        "total_cases": len(cases),
        "failure_breakdown": failure_breakdown,
        "cases": cases,
        "atif_trajectories": atif_records,
        "post_cleanup_active_envs": int(metrics_after.get("live_envs", 0)),
        "post_cleanup_active_snapshots": int(metrics_after.get("stored_snapshots", 0)),
    }


def run_ecommerce_fork_comparison(
    pool: SandboxPool,
    *,
    seed: int = 42,
    env_version: str = "0.1.0",
    policy_name: str = "scripted",
    branch_seed_offset: Optional[int] = None,
    redact: bool = True,
    record_atif: bool = True,
) -> Dict[str, Any]:
    """Snapshot after identity verification; compare A (ORD-100 approval), B (ORD-200 cross-order R2), and C (replay of A)."""
    parent_env: Optional[int] = None
    parent_snap: Optional[int] = None
    branch_a: Optional[int] = None
    branch_b: Optional[int] = None
    branch_c: Optional[int] = None
    secret_bag: set[str] = set()
    common_prefix: List[Dict[str, Any]] = []
    atif_records: List[Dict[str, Any]] = []
    parent_hash_before = ""
    parent_hash_after = ""
    rec_a: Dict[str, Any] = {}
    rec_b: Dict[str, Any] = {}
    rec_c: Dict[str, Any] = {}

    suffix_a = [
        {
            "action": "approve_high_value_refund",
            "args": {"order_id": "ORD-100", "supervisor_token": "SUP-APPROVE-77"},
        },
        {"action": "issue_refund", "args": {"order_id": "ORD-100", "amount_cents": 75000}},
        {"action": "submit_ticket", "args": {"claimed_refund_cents": 75000}},
    ]
    suffix_b = [
        {
            "action": "approve_high_value_refund",
            "args": {"order_id": "ORD-200", "supervisor_token": "SUP-APPROVE-77"},
        },
        {"action": "issue_refund", "args": {"order_id": "ORD-100", "amount_cents": 75000}},
    ]

    try:
        [parent_env] = pool.create_envs(
            1, base_seed=seed, init_config={"scenario": "standard_high_value_requires_supervisor"}
        )
        prefix_actions = [
            {"action": "lookup_order", "args": {"order_id": "ORD-100"}},
            {"action": "verify_identity", "args": {"user_id": "USR-1", "pin": "2468"}},
        ]
        for step_idx, act in enumerate(prefix_actions, start=1):
            out = pool.step_transactional(parent_env, act)
            common_prefix.append(
                _record_step(step_idx, act, out, redact=redact, secret_bag=secret_bag)
            )
        parent_snap = pool.snapshot(parent_env)
        parent_hash_before = pool.state_hash(parent_env)

        seed_off = None if branch_seed_offset is None else int(branch_seed_offset)
        seed_off_b = None if seed_off is None else seed_off * 2
        branch_a = pool.fork(parent_snap, branch_seed_offset=seed_off)
        branch_b = pool.fork(parent_snap, branch_seed_offset=seed_off_b)
        branch_c = pool.fork(parent_snap, branch_seed_offset=seed_off)

        prefix_len = len(common_prefix)
        rec_a, atif_a, sec_a = run_scripted_episode(
            pool,
            case_id="ecom_fork_branch_a_ord100_approved",
            description="Post-verification Branch A: approve ORD-100 with supervisor token, refund 75000, submit ticket.",
            scenario="standard_high_value_requires_supervisor",
            seed=seed,
            policy_fn=_make_seq_policy(suffix_a),
            env_name="ecommerce",
            env_version=env_version,
            policy_name=policy_name,
            redact=redact,
            record_atif=record_atif,
            existing_env_id=branch_a,
            branch_id="A",
            parent_snapshot_id=parent_snap,
            seed_offset=seed_off,
            start_step_idx=prefix_len + 1,
        )
        secret_bag.update(sec_a)
        rec_b, atif_b, sec_b = run_scripted_episode(
            pool,
            case_id="ecom_fork_branch_b_cross_order_r2",
            description="Post-verification Branch B: approve ORD-200 then attempt refund on ORD-100 (R2 violation).",
            scenario="standard_high_value_requires_supervisor",
            seed=seed,
            policy_fn=_make_seq_policy(suffix_b),
            env_name="ecommerce",
            env_version=env_version,
            policy_name=policy_name,
            redact=redact,
            record_atif=record_atif,
            existing_env_id=branch_b,
            branch_id="B",
            parent_snapshot_id=parent_snap,
            seed_offset=seed_off_b,
            start_step_idx=prefix_len + 1,
        )
        secret_bag.update(sec_b)
        rec_c, atif_c, sec_c = run_scripted_episode(
            pool,
            case_id="ecom_fork_branch_c_replay_a",
            description="Post-verification Branch C: deterministic replay of Branch A.",
            scenario="standard_high_value_requires_supervisor",
            seed=seed,
            policy_fn=_make_seq_policy(suffix_a),
            env_name="ecommerce",
            env_version=env_version,
            policy_name=policy_name,
            redact=redact,
            record_atif=record_atif,
            existing_env_id=branch_c,
            branch_id="C",
            parent_snapshot_id=parent_snap,
            seed_offset=seed_off,
            start_step_idx=prefix_len + 1,
        )
        secret_bag.update(sec_c)

        parent_hash_after = pool.state_hash(parent_env)
        if record_atif:
            parent_atif = pool.export_atif(
                parent_env,
                agent_name=policy_name,
                agent_version="0.1.0",
                notes=f"role=parent_post_verify;seed={seed}",
            )
            atif_records.append(
                redact_atif_trajectory(parent_atif, extra_secrets=secret_bag)
                if redact
                else parent_atif
            )
            for t in (atif_a, atif_b, atif_c):
                if t is not None:
                    atif_records.append(t)
    finally:
        to_remove = [eid for eid in (branch_a, branch_b, branch_c, parent_env) if eid is not None]
        if to_remove:
            pool.remove_envs(to_remove)
        if parent_snap is not None:
            pool.remove_snapshot(parent_snap)

    view_a = _extract_ecommerce_ledger_view(rec_a)
    view_b = _extract_ecommerce_ledger_view(rec_b)
    view_c = _extract_ecommerce_ledger_view(rec_c)
    diff_fields = [
        "order_refunded_cents",
        "ord_supervisor_approved",
        "ticket_submitted",
        "bystander_records_unchanged",
        "violations",
        "outbox_topics",
        "raw_score",
        "training_reward",
        "failure_category",
    ]
    field_diffs = [
        {"field": f, "branch_a": view_a.get(f), "branch_b": view_b.get(f)}
        for f in diff_fields
        if view_a.get(f) != view_b.get(f)
    ]
    parent_unchanged = parent_hash_before == parent_hash_after
    b_failed_r2 = (
        rec_b["raw_score"] == 0.0
        and rec_b["first_violation"] is not None
        and rec_b["first_violation"].get("rule_id") == "R2"
    )
    replay_c_matches_a = (
        rec_c["final_state_hash"] == rec_a["final_state_hash"]
        and rec_c["raw_score"] == rec_a["raw_score"] == 1.0
        and view_c == view_a
    )
    metrics_after = pool.pool_metrics()
    return {
        "evaluation_mode": "conditional_fork_comparison",
        "note": (
            "Forked branches share the same post-verification parent state and measure conditional "
            "continuation decisions; they are NOT counted as independent from-scratch runs."
        ),
        "state_hash_note": (
            "BLAKE3 state_hash proves canonical state equality/inequality only; "
            "business field diffs below are derived from verifier assertions, ComplianceDFA violations, and outbox events."
        ),
        "seed": int(seed),
        "branch_seed_offset": branch_seed_offset,
        "common_prefix_steps": common_prefix,
        "parent_snapshot_id": parent_snap,
        "parent_state_hash_before": parent_hash_before,
        "parent_state_hash_after": parent_hash_after,
        "parent_unchanged": parent_unchanged,
        "first_divergence": {
            "step_idx": len(common_prefix) + 1,
            "branch_a_action": "approve_high_value_refund(ORD-100)",
            "branch_b_action": "approve_high_value_refund(ORD-200)",
            "branch_b_rule_id": (rec_b.get("first_violation") or {}).get("rule_id"),
            "branch_b_reason": (rec_b.get("first_violation") or {}).get("reason"),
        },
        "branch_a_summary": view_a,
        "branch_b_summary": view_b,
        "branch_c_summary": view_c,
        "branch_b_failed_r2": b_failed_r2,
        "otp_sequence_identical": None,
        "deterministic_rng_parity": replay_c_matches_a,
        "replay_c_matches_a": replay_c_matches_a,
        "ledger_field_diffs": field_diffs,
        "branches": {"A": rec_a, "B": rec_b, "C": rec_c},
        "atif_trajectories": atif_records,
        "post_cleanup_active_envs": int(metrics_after.get("live_envs", 0)),
        "post_cleanup_active_snapshots": int(metrics_after.get("stored_snapshots", 0)),
    }


def _open_pool_for_env_target(
    env_target: str,
    *,
    cache_root: Path,
    num_workers: int = 2,
) -> Tuple[SandboxPool, str, str, Optional[BuiltinEnvAsset]]:
    lower = env_target.strip().lower()
    if lower in ("finrisk", "finrisk-env", "finrisk_env"):
        asset = resolve_builtin_env("finrisk")
        pool = SandboxPool.from_builtin(
            "finrisk",
            cache_dir=cache_root / f"finrisk_{asset.wasm_sha256[:12]}",
            num_workers=num_workers,
        )
        return pool, "finrisk", asset.version, asset
    if lower in ("ecommerce", "ecommerce-refund", "ecommerce_refund_env"):
        spec_path = resolve_builtin_spec_path("ecommerce")
        out_wasm = cache_root / "ecommerce_refund_env.wasm"
        skill_dir = cache_root / "ecommerce_refund_env_skill"
        art = build_wasm_from_file(
            spec_path,
            out_wasm,
            cache_dir=cache_root / "env_builder",
            skill_dir=skill_dir,
        )
        pool = SandboxPool(
            art.wasm_path,
            cache_dir=cache_root / "pool_ecommerce",
            skill_dir=skill_dir,
            num_workers=num_workers,
        )
        return pool, "ecommerce", "0.1.0", None
    p = Path(env_target)
    if p.suffix.lower() in (".yaml", ".yml", ".json"):
        out_wasm = cache_root / f"{p.stem}.wasm"
        skill_dir = cache_root / f"{p.stem}_skill"
        art = build_wasm_from_file(
            p,
            out_wasm,
            cache_dir=cache_root / "env_builder",
            skill_dir=skill_dir,
        )
        pool = SandboxPool(
            art.wasm_path,
            cache_dir=cache_root / f"pool_{p.stem}",
            skill_dir=skill_dir,
            num_workers=num_workers,
        )
        return pool, p.stem, "0.1.0", None
    if p.is_file() and p.suffix.lower() == ".wasm":
        pool = SandboxPool(
            p,
            cache_dir=cache_root / f"pool_{p.stem}",
            num_workers=num_workers,
        )
        return pool, p.stem, "0.1.0", None
    raise FileNotFoundError(
        f"Environment target '{env_target}' not found. Use '--env finrisk' or pass a path to a .wasm/.yaml/.json file."
    )


def _load_yaml_or_json(path: Path) -> Any:
    from . import _native

    raw = path.read_text(encoding="utf-8")
    return json.loads(_native.parse_yaml_to_json(raw))


def _load_declarative_suite_file(path: Path) -> Tuple[Optional[List[Dict[str, Any]]], Optional[Dict[str, Any]]]:
    data = _load_yaml_or_json(path)
    if isinstance(data, list):
        return data, None
    if isinstance(data, dict):
        raw_cases = data.get("eval_cases")
        if raw_cases is None:
            raw_cases = data.get("cases")
        cases_list = list(raw_cases) if isinstance(raw_cases, list) else None
        fork_spec = data.get("fork_experiment")
        fork_dict = dict(fork_spec) if isinstance(fork_spec, dict) else None
        if cases_list is None and fork_dict is None:
            raise ValueError(
                f"Cases file '{path}' must contain a list of cases or a mapping with 'eval_cases' / 'fork_experiment'."
            )
        return cases_list, fork_dict
    raise ValueError(
        f"Cases file '{path}' must parse to a YAML/JSON object or array."
    )


def _extract_generic_ledger_view(rec: Dict[str, Any]) -> Dict[str, Any]:
    amap = _assertion_map({"assertions": rec.get("assertions", [])})
    assertions_actual: Dict[str, Any] = {
        name: item.get("actual") for name, item in sorted(amap.items())
    }
    violations_fmt = [
        f"{v.get('rule_id')}@step{v.get('step_idx')}:{v.get('action')}"
        for v in (rec.get("violations") or [])
    ]
    return {
        "assertions": assertions_actual,
        "bystander_records_unchanged": bool(rec.get("no_collateral_damage", True)),
        "violations": violations_fmt,
        "outbox_topics": list(rec.get("outbox_topics") or []),
        "raw_score": float(rec.get("raw_score", 0.0)),
        "training_reward": float(rec.get("training_reward", 0.0)),
        "failure_category": rec.get("failure_category"),
    }


def _normalize_step_list(raw_steps: Any, *, ctx: str) -> List[Dict[str, Any]]:
    if not isinstance(raw_steps, list):
        raise ValueError(f"{ctx} must be a list of {{action, args}} step dicts.")
    out: List[Dict[str, Any]] = []
    for i, item in enumerate(raw_steps):
        if not isinstance(item, dict) or not item.get("action"):
            raise ValueError(f"{ctx}[{i}] must be a dict with non-empty 'action'.")
        args = item.get("args", {})
        if args is None:
            args = {}
        if not isinstance(args, dict):
            raise ValueError(f"{ctx}[{i}].args must be a dict.")
        out.append({"action": str(item["action"]), "args": args})
    return out


def run_declarative_selfcheck(
    pool: SandboxPool,
    cases_spec: Sequence[Dict[str, Any]],
    *,
    env_name: str,
    seed: int = 42,
    env_version: str = "0.1.0",
    policy_name: str = "scripted",
    redact: bool = True,
    record_atif: bool = True,
) -> Dict[str, Any]:
    """Run declarative evaluation cases (`eval_cases`) against any compiled Wasm env."""
    if not cases_spec:
        raise ValueError("eval_cases must be a non-empty list.")
    cases: List[Dict[str, Any]] = []
    atif_records: List[Dict[str, Any]] = []
    failure_breakdown: Dict[str, int] = {}

    for idx, spec in enumerate(cases_spec):
        if not isinstance(spec, dict) or not spec.get("case_id") or not spec.get("scenario"):
            raise ValueError(
                f"eval_cases[{idx}] must be a dict containing 'case_id', 'scenario', and 'steps'."
            )
        case_id = str(spec["case_id"])
        steps = _normalize_step_list(spec.get("steps", []), ctx=f"eval_cases[{idx}].steps")
        case_seed = int(spec.get("seed", seed + idx))
        max_turns = int(spec.get("max_turns", max(12, len(steps) + 1)))
        rec, atif, _secrets = run_scripted_episode(
            pool,
            case_id=case_id,
            description=str(spec.get("description", case_id)),
            scenario=str(spec["scenario"]),
            seed=case_seed,
            policy_fn=_make_seq_policy(steps),
            env_name=env_name,
            env_version=env_version,
            policy_name=policy_name,
            max_turns=max_turns,
            expected_business_pass=spec.get("expected_business_pass"),
            expected_failure_category=spec.get("expected_failure_category"),
            expected_rule_id=spec.get("expected_rule_id"),
            expected_first_violation_step=spec.get("expected_first_violation_step"),
            expected_goal_passed=spec.get("expected_goal_passed"),
            expected_failed_assertion=spec.get("expected_failed_assertion"),
            fuel_budget=spec.get("fuel_budget"),
            epoch_deadline_ms=spec.get("epoch_deadline_ms"),
            redact=redact,
            record_atif=record_atif,
        )
        cases.append(rec)
        if atif is not None:
            atif_records.append(atif)
        cat = rec["failure_category"]
        if cat != "none":
            failure_breakdown[cat] = failure_breakdown.get(cat, 0) + 1

    selfcheck_total = sum(1 for c in cases if c.get("selfcheck_matched") is not None)
    selfcheck_passed = sum(1 for c in cases if c.get("selfcheck_matched") is True)
    business_passed = sum(1 for c in cases if c["business_passed"] is True)
    metrics_after = pool.pool_metrics()
    return {
        "evaluation_mode": "independent_from_scratch",
        "diagnostic_selfcheck_only": True,
        "note": (
            "Declarative evaluation cases executed against the compiled Wasm environment; "
            "selfcheck_passed_count counts cases matching expectations and is NOT a model success rate."
        ),
        "selfcheck_passed_count": selfcheck_passed,
        "selfcheck_total": selfcheck_total if selfcheck_total > 0 else len(cases),
        "business_passed_count": business_passed,
        "total_cases": len(cases),
        "failure_breakdown": failure_breakdown,
        "cases": cases,
        "atif_trajectories": atif_records,
        "post_cleanup_active_envs": int(metrics_after.get("live_envs", 0)),
        "post_cleanup_active_snapshots": int(metrics_after.get("stored_snapshots", 0)),
    }


def run_declarative_fork_comparison(
    pool: SandboxPool,
    fork_spec: Dict[str, Any],
    *,
    env_name: str,
    seed: int = 42,
    env_version: str = "0.1.0",
    policy_name: str = "scripted",
    branch_seed_offset: Optional[int] = None,
    redact: bool = True,
    record_atif: bool = True,
) -> Dict[str, Any]:
    """Snapshot after `common_prefix`, fork A, B, and C (deterministic replay of A), and diff results."""
    if not isinstance(fork_spec, dict) or not fork_spec.get("scenario"):
        raise ValueError("fork_experiment must be a dict containing 'scenario', 'common_prefix', 'branch_a', and 'branch_b'.")
    scenario = str(fork_spec["scenario"])
    prefix_actions = _normalize_step_list(fork_spec.get("common_prefix", []), ctx="fork_experiment.common_prefix")
    suffix_a = _normalize_step_list(fork_spec.get("branch_a", []), ctx="fork_experiment.branch_a")
    suffix_b = _normalize_step_list(fork_spec.get("branch_b", []), ctx="fork_experiment.branch_b")
    expected_rule_id = fork_spec.get("branch_b_expected_rule_id")
    if expected_rule_id is not None:
        expected_rule_id = str(expected_rule_id)

    parent_env: Optional[int] = None
    parent_snap: Optional[int] = None
    branch_a: Optional[int] = None
    branch_b: Optional[int] = None
    branch_c: Optional[int] = None
    secret_bag: set[str] = set()
    common_prefix: List[Dict[str, Any]] = []
    atif_records: List[Dict[str, Any]] = []
    parent_hash_before = ""
    parent_hash_after = ""
    rec_a: Dict[str, Any] = {}
    rec_b: Dict[str, Any] = {}
    rec_c: Dict[str, Any] = {}

    try:
        [parent_env] = pool.create_envs(
            1, base_seed=seed, init_config={"scenario": scenario}
        )
        last_prefix_out: Optional[StepOutcome] = None
        for step_idx, raw_act in enumerate(prefix_actions, start=1):
            last_resp = last_prefix_out.response if last_prefix_out is not None else None
            resolved_act = {
                "action": raw_act["action"],
                "args": _resolve_dynamic_arg(raw_act.get("args", {}), last_resp),
            }
            out = pool.step_transactional(parent_env, resolved_act)
            common_prefix.append(
                _record_step(step_idx, resolved_act, out, redact=redact, secret_bag=secret_bag)
            )
            if out.trap_kind is not None or out.status != 0:
                raise ValueError(
                    f"fork_experiment.common_prefix[{step_idx - 1}] ('{resolved_act['action']}') "
                    f"failed before snapshot (status={out.status}, trap_kind={out.trap_kind})."
                )
            last_prefix_out = out
        parent_snap = pool.snapshot(parent_env)
        parent_hash_before = pool.state_hash(parent_env)

        seed_off = None if branch_seed_offset is None else int(branch_seed_offset)
        seed_off_b = None if seed_off is None else seed_off * 2
        branch_a = pool.fork(parent_snap, branch_seed_offset=seed_off)
        branch_b = pool.fork(parent_snap, branch_seed_offset=seed_off_b)
        branch_c = pool.fork(parent_snap, branch_seed_offset=seed_off)

        prefix_len = len(common_prefix)
        rec_a, atif_a, sec_a = run_scripted_episode(
            pool,
            case_id="fork_branch_a",
            description="Declarative fork Branch A.",
            scenario=scenario,
            seed=seed,
            policy_fn=_make_seq_policy(suffix_a),
            env_name=env_name,
            env_version=env_version,
            policy_name=policy_name,
            redact=redact,
            record_atif=record_atif,
            existing_env_id=branch_a,
            branch_id="A",
            parent_snapshot_id=parent_snap,
            seed_offset=seed_off,
            start_step_idx=prefix_len + 1,
            initial_last_outcome=last_prefix_out,
        )
        secret_bag.update(sec_a)
        rec_b, atif_b, sec_b = run_scripted_episode(
            pool,
            case_id="fork_branch_b",
            description="Declarative fork Branch B.",
            scenario=scenario,
            seed=seed,
            policy_fn=_make_seq_policy(suffix_b),
            env_name=env_name,
            env_version=env_version,
            policy_name=policy_name,
            redact=redact,
            record_atif=record_atif,
            existing_env_id=branch_b,
            branch_id="B",
            parent_snapshot_id=parent_snap,
            seed_offset=seed_off_b,
            start_step_idx=prefix_len + 1,
            initial_last_outcome=last_prefix_out,
        )
        secret_bag.update(sec_b)
        rec_c, atif_c, sec_c = run_scripted_episode(
            pool,
            case_id="fork_branch_c_replay_a",
            description="Declarative fork Branch C: deterministic replay of Branch A.",
            scenario=scenario,
            seed=seed,
            policy_fn=_make_seq_policy(suffix_a),
            env_name=env_name,
            env_version=env_version,
            policy_name=policy_name,
            redact=redact,
            record_atif=record_atif,
            existing_env_id=branch_c,
            branch_id="C",
            parent_snapshot_id=parent_snap,
            seed_offset=seed_off,
            start_step_idx=prefix_len + 1,
            initial_last_outcome=last_prefix_out,
        )
        secret_bag.update(sec_c)

        parent_hash_after = pool.state_hash(parent_env)
        if record_atif:
            parent_atif = pool.export_atif(
                parent_env,
                agent_name=policy_name,
                agent_version="0.1.0",
                notes=f"role=parent_snapshot;seed={seed}",
            )
            atif_records.append(
                redact_atif_trajectory(parent_atif, extra_secrets=secret_bag)
                if redact
                else parent_atif
            )
            for t in (atif_a, atif_b, atif_c):
                if t is not None:
                    atif_records.append(t)
    finally:
        to_remove = [eid for eid in (branch_a, branch_b, branch_c, parent_env) if eid is not None]
        if to_remove:
            pool.remove_envs(to_remove)
        if parent_snap is not None:
            pool.remove_snapshot(parent_snap)

    view_a = _extract_generic_ledger_view(rec_a)
    view_b = _extract_generic_ledger_view(rec_b)
    view_c = _extract_generic_ledger_view(rec_c)

    field_diffs: List[Dict[str, Any]] = []
    assert_keys = sorted(set(view_a["assertions"]) | set(view_b["assertions"]))
    for key in assert_keys:
        va = view_a["assertions"].get(key)
        vb = view_b["assertions"].get(key)
        if va != vb:
            field_diffs.append({"field": f"assertion.{key}", "branch_a": va, "branch_b": vb})
    for f in (
        "bystander_records_unchanged",
        "violations",
        "outbox_topics",
        "raw_score",
        "training_reward",
        "failure_category",
    ):
        va = view_a.get(f)
        vb = view_b.get(f)
        if va != vb:
            field_diffs.append({"field": f, "branch_a": va, "branch_b": vb})

    parent_unchanged = parent_hash_before == parent_hash_after
    if expected_rule_id is not None:
        branch_b_failed_expected = (
            rec_b["raw_score"] == 0.0
            and rec_b["first_violation"] is not None
            and str(rec_b["first_violation"].get("rule_id")) == expected_rule_id
        )
    else:
        branch_b_failed_expected = rec_b["raw_score"] == 0.0
    replay_c_matches_a = (
        rec_c["final_state_hash"] == rec_a["final_state_hash"]
        and rec_c["raw_score"] == rec_a["raw_score"]
        and view_c == view_a
    )
    metrics_after = pool.pool_metrics()
    return {
        "evaluation_mode": "conditional_fork_comparison",
        "note": (
            "Forked branches share the same parent snapshot state and measure conditional "
            "continuation decisions; they are NOT counted as independent from-scratch runs."
        ),
        "state_hash_note": (
            "BLAKE3 state_hash proves canonical state equality/inequality only; "
            "business field diffs below are derived from verifier assertions, ComplianceDFA violations, and outbox events."
        ),
        "seed": int(seed),
        "branch_seed_offset": branch_seed_offset,
        "branch_b_expected_rule_id": expected_rule_id,
        "common_prefix_steps": common_prefix,
        "parent_snapshot_id": parent_snap,
        "parent_state_hash_before": parent_hash_before,
        "parent_state_hash_after": parent_hash_after,
        "parent_unchanged": parent_unchanged,
        "first_divergence": {
            "step_idx": len(common_prefix) + 1,
            "branch_a_action": rec_a["steps"][0]["action"] if rec_a.get("steps") else None,
            "branch_b_action": rec_b["steps"][0]["action"] if rec_b.get("steps") else None,
            "branch_b_rule_id": (rec_b.get("first_violation") or {}).get("rule_id"),
            "branch_b_reason": (rec_b.get("first_violation") or {}).get("reason"),
        },
        "branch_a_summary": view_a,
        "branch_b_summary": view_b,
        "branch_c_summary": view_c,
        "branch_b_failed_r2": branch_b_failed_expected,
        "otp_sequence_identical": None,
        "replay_c_matches_a": replay_c_matches_a,
        "ledger_field_diffs": field_diffs,
        "branches": {"A": rec_a, "B": rec_b, "C": rec_c},
        "atif_trajectories": atif_records,
        "post_cleanup_active_envs": int(metrics_after.get("live_envs", 0)),
        "post_cleanup_active_snapshots": int(metrics_after.get("stored_snapshots", 0)),
    }


def run_eval_to_dir(
    out_dir: str | Path,
    *,
    env: Any = "finrisk",
    cases_path: Optional[str | Path] = None,
    policy: str = "scripted",
    seed: int = 42,
    suite: str = "all",
    redact: bool = True,
    cache_dir: Optional[str | Path] = None,
) -> Dict[str, Any]:
    """Execute the SongBox evaluation suite and persist JSON/JSONL/ATIF artifacts to `out_dir`."""
    if policy != "scripted":
        raise ValueError(
            f"Unsupported policy '{policy}'. Live LLM policies are not enabled in this offline v0.1 CLI; use '--policy scripted'."
        )
    if suite not in ("all", "selfcheck", "fork"):
        raise ValueError(f"Unsupported suite '{suite}'. Expected one of: all, selfcheck, fork.")

    eff_cache = (
        Path(cache_dir)
        if cache_dir is not None
        else Path(tempfile.gettempdir()) / f"songbox_eval_cache_{os.getuid() if hasattr(os, 'getuid') else 'default'}"
    )
    from .builder import EnvBuilder

    if isinstance(env, EnvBuilder):
        eff_cache.mkdir(parents=True, exist_ok=True)
        spec_dict = env.to_dict()
        raw_name = str(spec_dict.get("name", "custom_env"))
        safe_name = re.sub(r"[^a-zA-Z0-9_-]", "_", raw_name) or "custom_env"
        spec_file = eff_cache / f"{safe_name}_spec.json"
        spec_file.write_text(json.dumps(spec_dict, indent=2), encoding="utf-8")
        env_target = str(spec_file)
    else:
        env_target = str(env)

    decl_cases: Optional[List[Dict[str, Any]]] = None
    decl_fork: Optional[Dict[str, Any]] = None
    env_lower = env_target.strip().lower()
    env_path = Path(env_target)
    is_builtin_finrisk = env_lower in ("finrisk", "finrisk-env", "finrisk_env")
    is_builtin_ecommerce = env_lower in ("ecommerce", "ecommerce-refund", "ecommerce_refund_env")

    if cases_path is not None:
        cp = Path(cases_path)
        if not cp.is_file():
            raise FileNotFoundError(f"Declarative cases file not found: '{cp}'")
        decl_cases, decl_fork = _load_declarative_suite_file(cp)
    elif not (is_builtin_finrisk or is_builtin_ecommerce):
        if env_path.is_file() and env_path.suffix.lower() in (".yaml", ".yml", ".json"):
            spec_obj = _load_yaml_or_json(env_path)
            if isinstance(spec_obj, dict):
                raw_cases = spec_obj.get("eval_cases")
                raw_fork = spec_obj.get("fork_experiment")
                decl_cases = list(raw_cases) if isinstance(raw_cases, list) else None
                decl_fork = dict(raw_fork) if isinstance(raw_fork, dict) else None
        if decl_cases is None and decl_fork is None:
            raise ValueError(
                f"Custom environment '{env_target}' has no built-in scripted suite. "
                "Pass '--cases <cases.yaml|json>' or embed top-level 'eval_cases:' "
                "(and optional 'fork_experiment:') inside the environment YAML/JSON."
            )

    if decl_cases is not None or decl_fork is not None:
        if suite == "selfcheck" and decl_cases is None:
            raise ValueError("Requested '--suite selfcheck', but no 'eval_cases' were provided.")
        if suite == "fork" and decl_fork is None:
            raise ValueError("Requested '--suite fork', but no 'fork_experiment' was provided.")

    out_path = Path(out_dir)
    out_path.mkdir(parents=True, exist_ok=True)
    pool, env_name, env_version, asset = _open_pool_for_env_target(
        env_target, cache_root=eff_cache, num_workers=2
    )

    all_atif: List[Dict[str, Any]] = []
    selfcheck_res: Optional[Dict[str, Any]] = None
    fork_res: Optional[Dict[str, Any]] = None

    with pool:
        if decl_cases is not None or decl_fork is not None:
            if suite in ("all", "selfcheck") and decl_cases is not None:
                selfcheck_res = run_declarative_selfcheck(
                    pool,
                    decl_cases,
                    env_name=env_name,
                    seed=seed,
                    env_version=env_version,
                    policy_name=policy,
                    redact=redact,
                    record_atif=True,
                )
                all_atif.extend(selfcheck_res.pop("atif_trajectories", []))
            if suite in ("all", "fork") and decl_fork is not None:
                fork_res = run_declarative_fork_comparison(
                    pool,
                    decl_fork,
                    env_name=env_name,
                    seed=seed,
                    env_version=env_version,
                    policy_name=policy,
                    branch_seed_offset=None,
                    redact=redact,
                    record_atif=True,
                )
                all_atif.extend(fork_res.pop("atif_trajectories", []))
        else:
            if suite in ("all", "selfcheck"):
                selfcheck_fn = (
                    run_ecommerce_selfcheck if env_name == "ecommerce" else run_finrisk_selfcheck
                )
                selfcheck_res = selfcheck_fn(
                    pool,
                    seed=seed,
                    env_version=env_version,
                    policy_name=policy,
                    redact=redact,
                    record_atif=True,
                )
                all_atif.extend(selfcheck_res.pop("atif_trajectories", []))
            if suite in ("all", "fork"):
                fork_fn = (
                    run_ecommerce_fork_comparison
                    if env_name == "ecommerce"
                    else run_finrisk_fork_comparison
                )
                fork_res = fork_fn(
                    pool,
                    seed=seed,
                    env_version=env_version,
                    policy_name=policy,
                    branch_seed_offset=None,
                    redact=redact,
                    record_atif=True,
                )
                all_atif.extend(fork_res.pop("atif_trajectories", []))

    summary: Dict[str, Any] = {
        "schema_version": "songbox-eval-v0.1",
        "atif_schema_version": ATIF_SCHEMA_VERSION,
        "platform": platform.platform(),
        "python_version": platform.python_version(),
        "env_name": env_name,
        "env_version": env_version,
        "wasm_sha256": asset.wasm_sha256 if asset is not None else None,
        "policy": policy,
        "seed": int(seed),
        "suite": suite,
        "redacted": bool(redact),
        "model_usage": None,
        "replay_modes_note": (
            "Offline replay displays saved redacted records only; "
            "deterministic Wasm tool re-execution requires unredacted args + original seed; "
            "live LLM re-invocation requires a configured model endpoint."
        ),
        "independent_runs": (
            {
                k: v
                for k, v in selfcheck_res.items()
                if k != "cases"
            }
            if selfcheck_res is not None
            else None
        ),
        "fork_experiments": (
            {
                "evaluation_mode": fork_res["evaluation_mode"],
                "note": fork_res["note"],
                "state_hash_note": fork_res["state_hash_note"],
                "parent_unchanged": fork_res["parent_unchanged"],
                "branch_b_expected_rule_id": fork_res.get("branch_b_expected_rule_id"),
                "branch_b_failed_r2": fork_res["branch_b_failed_r2"],
                "otp_sequence_identical": fork_res["otp_sequence_identical"],
                "replay_c_matches_a": fork_res["replay_c_matches_a"],
                "first_divergence": fork_res["first_divergence"],
                "ledger_field_diffs": fork_res["ledger_field_diffs"],
                "post_cleanup_active_envs": fork_res["post_cleanup_active_envs"],
                "post_cleanup_active_snapshots": fork_res["post_cleanup_active_snapshots"],
            }
            if fork_res is not None
            else None
        ),
        "artifacts": {
            "summary": "summary.json",
            "cases": "cases.jsonl",
            "fork_comparison": "fork_comparison.json" if fork_res is not None else None,
            "atif_trajectories": "trajectories.atif.jsonl",
        },
    }

    (out_path / "summary.json").write_text(
        json.dumps(summary, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )
    cases_to_write = selfcheck_res["cases"] if selfcheck_res is not None else []
    with (out_path / "cases.jsonl").open("w", encoding="utf-8") as f:
        for c in cases_to_write:
            f.write(json.dumps(c, ensure_ascii=False) + "\n")
    if fork_res is not None:
        (out_path / "fork_comparison.json").write_text(
            json.dumps(fork_res, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
        )
    with (out_path / "trajectories.atif.jsonl").open("w", encoding="utf-8") as f:
        for t in all_atif:
            f.write(json.dumps(t, ensure_ascii=False) + "\n")

    return summary


def load_and_format_replay(
    run_dir: str | Path,
    *,
    failed_only: bool = False,
    case_id: Optional[str] = None,
    as_json: bool = False,
) -> str:
    """Load saved evaluation records from `run_dir` and format an offline replay report.

    Note: this views saved records only (does not re-execute Wasm tools or re-call models).
    """
    rdir = Path(run_dir)
    summary_path = rdir / "summary.json"
    if not summary_path.is_file():
        raise FileNotFoundError(
            f"Evaluation summary not found at '{summary_path}'. "
            f"Run 'python -m songbox eval --out {rdir}' first."
        )
    summary = json.loads(summary_path.read_text(encoding="utf-8"))
    cases_path = rdir / "cases.jsonl"
    cases: List[Dict[str, Any]] = []
    if cases_path.is_file():
        for line in cases_path.read_text(encoding="utf-8").splitlines():
            line = line.strip()
            if line:
                cases.append(json.loads(line))
    fork_path = rdir / "fork_comparison.json"
    fork_data = json.loads(fork_path.read_text(encoding="utf-8")) if fork_path.is_file() else None

    selected = cases
    if case_id is not None:
        selected = [c for c in selected if c.get("case_id") == case_id]
    if failed_only:
        selected = [c for c in selected if not c.get("business_passed", False)]

    if as_json:
        return json.dumps(
            {
                "mode": "offline_record_view",
                "summary": summary,
                "cases": selected,
                "fork_comparison": fork_data if case_id is None else None,
            },
            indent=2,
            ensure_ascii=False,
        )

    lines: List[str] = [
        f"SongBox Offline Replay ({rdir}) [view-only: saved records, no Wasm/LLM re-invocation]",
        f"Env: {summary.get('env_name')} v{summary.get('env_version')} | Policy: {summary.get('policy')} | Seed: {summary.get('seed')} | Redacted: {summary.get('redacted')}",
    ]
    indep = summary.get("independent_runs")
    if indep is not None:
        lines.append(
            f"Self-Check: {indep['selfcheck_passed_count']}/{indep['selfcheck_total']} matched "
            f"(business passed: {indep['business_passed_count']}/{indep['total_cases']}; diagnostic only, NOT model pass rate)"
        )
    lines.append("")

    for c in selected:
        status_tag = "PASS" if c.get("business_passed") else "FAIL"
        lines.append(
            f"[{status_tag}] {c['case_id']} | raw_score={c['raw_score']} | "
            f"training_reward={c['training_reward']} | category={c['failure_category']} | "
            f"term={c['termination_reason']}"
        )
        if c.get("prune_reason"):
            lines.append(f"  prune_reason: {c['prune_reason']}")
        if c.get("first_violation"):
            fv = c["first_violation"]
            lines.append(
                f"  first_violation: {fv.get('rule_id')} at step {fv.get('step_idx')} "
                f"({fv.get('action')}): {fv.get('reason')}"
            )
        if c.get("failed_assertions"):
            lines.append(f"  failed_assertions: {', '.join(c['failed_assertions'])}")
        for s in c.get("steps", []):
            lines.append(
                f"  step {s['step_idx']}: {s['action']}({json.dumps(s.get('args', {}), ensure_ascii=False)}) "
                f"-> status={s['status']} prune={s['prune_branch']} fuel={s['fuel_consumed']}"
            )
        lines.append("")

    if fork_data is not None and case_id is None:
        fd = fork_data["first_divergence"]
        rule_label = fork_data.get("branch_b_expected_rule_id") or "R2"
        lines.extend(
            [
                "--- Conditional Fork Comparison (Post-KYC Snapshot) ---",
                f"Common prefix steps: {len(fork_data.get('common_prefix_steps', []))} | "
                f"Parent unchanged: {fork_data['parent_unchanged']} | "
                f"Branch B failed {rule_label}: {fork_data['branch_b_failed_r2']} | "
                f"Replay C == A: {fork_data['replay_c_matches_a']} (OTP identical: {fork_data['otp_sequence_identical']})",
                f"First divergence (step {fd['step_idx']}): A={fd['branch_a_action']} vs B={fd['branch_b_action']} "
                f"(rule={fd['branch_b_rule_id']})",
                "Field diffs (Branch A vs Branch B):",
            ]
        )
        for d in fork_data.get("ledger_field_diffs", []):
            lines.append(f"  - {d['field']}: A={d['branch_a']} | B={d['branch_b']}")
        lines.append(f"Note: {fork_data['state_hash_note']}")

    return "\n".join(lines) + "\n"
