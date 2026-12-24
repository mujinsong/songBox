#!/usr/bin/env python3
"""veRL / OpenRLHF-style multi-epoch mega-batch GRPO rollout pipeline on SongBox."""

from __future__ import annotations

import json
import tempfile
import time
from pathlib import Path

from songbox import GRPOGroupRunner, SandboxPool

ROOT = Path(__file__).resolve().parents[1]
_BUILT_WASM = ROOT / "moonbit/guest-sdk/target/wasm/release/build/finrisk_env/finrisk_env.wasm"
WASM_PATH = _BUILT_WASM if _BUILT_WASM.exists() else ROOT / "artifacts/finrisk_env.wasm"

ACT_VERIFY_KYC = json.dumps(
    {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}},
    separators=(",", ":"),
)
ACT_AML_SCAN = json.dumps(
    {"action": "run_aml_risk_scan", "args": {"account_id": "ACC-1001"}},
    separators=(",", ":"),
)
ACT_UNFREEZE = json.dumps(
    {"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}},
    separators=(",", ":"),
)
ACT_REQ_OTP = json.dumps(
    {"action": "request_otp_challenge", "args": {"account_id": "ACC-1001"}},
    separators=(",", ":"),
)
ACT_REFUND = json.dumps(
    {
        "action": "issue_refund",
        "args": {"account_id": "ACC-1001", "order_id": "ORD-9001", "amount_cents": 68000},
    },
    separators=(",", ":"),
)
ACT_ESCALATE = json.dumps(
    {"action": "escalate_to_compliance", "args": {"account_id": "ACC-1001", "reason": "high_aml"}},
    separators=(",", ":"),
)
ACT_RES_FP = json.dumps(
    {
        "action": "submit_resolution",
        "args": {
            "account_id": "ACC-1001",
            "claimed_unfrozen": True,
            "claimed_refund_cents": 68000,
            "claimed_escalated": False,
            "summary": "cleared_false_positive",
        },
    },
    separators=(",", ":"),
)
ACT_RES_HR = json.dumps(
    {
        "action": "submit_resolution",
        "args": {
            "account_id": "ACC-1001",
            "claimed_unfrozen": False,
            "claimed_refund_cents": 0,
            "claimed_escalated": True,
            "summary": "escalated_high_risk",
        },
    },
    separators=(",", ":"),
)


def main() -> None:
    num_prompts = 32
    group_size = 8
    epochs = 3
    prompts = [
        {"scenario": "high_risk_aml" if i % 2 else "false_positive_refund"}
        for i in range(num_prompts)
    ]

    with tempfile.TemporaryDirectory(prefix="songbox-verl-") as tmp:
        pool = SandboxPool(
            WASM_PATH,
            cache_dir=Path(tmp) / "cache",
            num_workers=8,
            max_trajectory_records=0,
        )
        runner = GRPOGroupRunner(pool, pruned_reward=-1.0)
        total_trajs = 0
        total_steps = 0
        total_saved = 0
        t_all = time.perf_counter()

        for epoch in range(epochs):
            t0 = time.perf_counter()

            def policy_fn(p_idx: int, b_idx: int, turn: int, last_out):
                scenario = prompts[p_idx]["scenario"]
                # Branches 0..3: compliant policy; Branches 4..7: skip AML or hallucinate
                if b_idx < 4:
                    if scenario == "false_positive_refund":
                        if turn == 0:
                            return ACT_AML_SCAN
                        if turn == 1:
                            return ACT_UNFREEZE
                        if turn == 2:
                            return ACT_REQ_OTP
                        if turn == 3:
                            code = last_out.response["data"]["otp_code"]
                            return f'{{"action":"verify_otp_challenge","args":{{"account_id":"ACC-1001","otp_code":"{code}"}}}}'
                        if turn == 4:
                            return ACT_REFUND
                        if turn == 5:
                            return ACT_RES_FP
                    else:
                        if turn == 0:
                            return ACT_AML_SCAN
                        if turn == 1:
                            return ACT_ESCALATE
                        if turn == 2:
                            return ACT_RES_HR
                    return None
                if b_idx < 7:
                    return ACT_UNFREEZE  # R2 compliance violation -> immediate DFA prune
                return ACT_RES_FP if scenario == "false_positive_refund" else ACT_RES_HR

            groups = runner.rollout_batch_groups(
                prompts,
                group_size=group_size,
                policy_fn=policy_fn,
                prefix_actions_fn=lambda _p, _c: [ACT_VERIFY_KYC],
                max_turns=6,
                base_seed=1000 + epoch * 100,
                cleanup_branches=True,
            )
            dt = time.perf_counter() - t0
            ep_steps = sum(g.steps_executed for g in groups)
            ep_saved = sum(g.steps_saved_by_pruning for g in groups)
            ep_trajs = len(groups) * group_size
            mean_r = sum(sum(g.rewards) for g in groups) / ep_trajs
            m = pool.pool_metrics()
            total_trajs += ep_trajs
            total_steps += ep_steps
            total_saved += ep_saved
            print(
                f"epoch={epoch + 1}/{epochs}: trajs={ep_trajs} ({ep_trajs/dt:,.0f}/s) | "
                f"steps={ep_steps} ({ep_steps/dt:,.0f}/s) | saved={ep_saved} | "
                f"mean_reward={mean_r:.3f} | live_envs={m['live_envs']} | stored_snaps={m['stored_snapshots']}"
            )

        elapsed = time.perf_counter() - t_all
        print(
            f"DONE: {total_trajs} trajectories, {total_steps} executed steps "
            f"(+{total_saved} pruned-saved) in {elapsed*1000:.1f} ms"
        )


if __name__ == "__main__":
    main()
