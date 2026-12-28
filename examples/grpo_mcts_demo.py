#!/usr/bin/env python3
"""Standalone SongBox demo: GRPO group rollout + ComplianceDFA pruning + Code Mode self-healing."""

from __future__ import annotations

import os
import shutil
import tempfile
from pathlib import Path

from songbox import CodeModeEngine, GRPOGroupRunner, SandboxPool, VectorSandboxEnv

ROOT = Path(__file__).resolve().parents[1]
_BUILT_WASM = ROOT / "moonbit/guest-sdk/target/wasm/release/build/finrisk_env/finrisk_env.wasm"
WASM_PATH = _BUILT_WASM if _BUILT_WASM.exists() else ROOT / "artifacts/finrisk_env.wasm"
CODEMODE_WS = ROOT / "moonbit/codemode-workspace"
_LOCAL_MOON_BIN = ROOT / ".toolchains/moon/bin/moon"
_LOCAL_MOON_HOME = ROOT / ".toolchains/moon"
MOON_BIN = (
    str(_LOCAL_MOON_BIN)
    if _LOCAL_MOON_BIN.exists()
    else shutil.which("moon")
)
MOON_HOME = (
    str(_LOCAL_MOON_HOME)
    if _LOCAL_MOON_HOME.exists()
    else os.environ.get("MOON_HOME")
)


def main() -> None:
    with tempfile.TemporaryDirectory(prefix="songbox-demo-") as tmp:
        cache_dir = Path(tmp) / "cache"
        pool = SandboxPool(WASM_PATH, cache_dir=cache_dir, num_workers=4)
        pool.register_http_stub(
            "/risk/detail",
            {"tier": "gold", "account_id": "ACC-1001"},
            {"risk_tier": "low", "note": "false_positive"},
        )

        # 1. Establish a shared decision point after KYC verification.
        [root_env] = pool.create_envs(1, base_seed=42)
        pool.step_transactional(
            root_env,
            {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}},
        )

        # 2. Fork an 8-branch GRPO group directly from the root TripletSnapshot.
        runner = GRPOGroupRunner(pool, pruned_reward=-1.0)
        otp_by_branch: dict[int, str] = {}

        def policy_fn(branch_idx: int, turn: int, last_out):
            if branch_idx < 3:
                seq = [
                    {"action": "run_aml_risk_scan", "args": {"account_id": "ACC-1001"}},
                    {"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}},
                    {"action": "request_otp_challenge", "args": {"account_id": "ACC-1001"}},
                ]
                if turn < 3:
                    return seq[turn]
                if turn == 3:
                    otp_by_branch[branch_idx] = last_out.response["data"]["otp_code"]
                    return {
                        "action": "verify_otp_challenge",
                        "args": {"account_id": "ACC-1001", "otp_code": otp_by_branch[branch_idx]},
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
                            "summary": "false_positive_cleared",
                        },
                    }
                return None
            if branch_idx < 7:
                # Violates R2: skips AML risk scan before unfreeze -> immediate DFA prune.
                return {"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}}
            # Runaway branch: stopped by Fuel cap and atomically rolled back.
            return {"action": "__test_infinite_loop", "args": {}}

        group = runner.rollout_group(
            root_env,
            group_size=8,
            policy_fn=policy_fn,
            max_turns=6,
            branch_seed_offset=None,  # zero-copy identical seed for max state dedup
            fuel_budget=250_000,
            cleanup_branches=True,  # flat O(1) memory across multi-epoch RL loops
        )
        m_after = pool.pool_metrics()
        print("[1/3] GRPO Group Rollout Complete (with flat-memory cleanup)")
        print(f"      parent_snapshot={group.parent_snapshot_id}, branches={len(group.branch_ids)}")
        print(f"      rewards={group.rewards}")
        print(f"      advantages={[round(a, 3) for a in group.advantages]}")
        print(
            f"      pruned={sum(group.pruned_mask)}/{len(group.branch_ids)}, "
            f"steps_executed={group.steps_executed}, steps_saved={group.steps_saved_by_pruning}, "
            f"unique_terminal_states={group.unique_terminal_states}, "
            f"live_envs_after_cleanup={m_after['live_envs']}, stored_snapshots={m_after['stored_snapshots']}"
        )

        # 2b. Distributed sparse SBSN v1 snapshot export/import
        demo_snap = pool.snapshot(root_env)
        blob = pool.export_snapshot(demo_snap)
        reimported = pool.import_snapshot(blob)
        pool.remove_snapshot(demo_snap)
        pool.remove_snapshot(reimported)
        print(f"      sparse_snapshot_bytes={len(blob)} (vs 131072 logical bytes)")

        # 2c. VectorSandboxEnv (Gymnasium / veRL-style vectorized adapter)
        vec = VectorSandboxEnv(pool, num_envs=2, base_seed=500, max_turns=4)
        _obs, _info = vec.reset()
        _, vec_rewards, vec_term, vec_trunc, _ = vec.step(
            [
                {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}},
                {"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}},
            ]
        )
        reclaimed = vec.close()
        print("[2/3] VectorSandboxEnv Step & Close Complete")
        print(
            f"      rewards={vec_rewards}, terminated={vec_term}, truncated={vec_trunc}, "
            f"reclaimed_envs={reclaimed}"
        )

        # 3. Code Mode 4-step static self-healing + pooled `.cwasm` JIT skill promotion.
        if MOON_BIN is not None:
            cm = CodeModeEngine(
                CODEMODE_WS,
                cache_dir=Path(tmp) / "cm_cache",
                moon_bin=MOON_BIN,
                moon_home=MOON_HOME,
            )
            buggy = """///|
#export_name("skill_run")
pub fn skill_run(seed : Int32) -> Int32 {
  match @tools.get_account("ACC-1001") {
    Some(acc) => acc.balnce_cents.to_int() + seed
    None => -1
  }
}
"""
            fixed = buggy.replace("balnce_cents", "balance_cents")
            exec1, history = cm.self_heal_loop(
                buggy,
                lambda _src, _diag: fixed,
                param=42,
            )
            exec2 = cm.run_script_jit(fixed, param=99)
            print("[3/3] Code Mode Self-Healing & JIT Promotion Complete")
            print(f"      check_rounds={len(history)}, distilled_prompt={history[0].compact_prompt}")
            print(
                f"      cold_compile={exec1.compile_ms:.1f}ms (ret={exec1.return_value}), "
                f"cached_jit={exec2.exec_us}us (cache_hit={exec2.cache_hit}, ret={exec2.return_value})"
            )
        else:
            print("[3/3] Skipping Code Mode JIT demo (local moon binary not found)")


if __name__ == "__main__":
    main()
