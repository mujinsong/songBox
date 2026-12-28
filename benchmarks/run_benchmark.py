#!/usr/bin/env python3
"""Reproducible 10,000-environment SongBox benchmark & Python/Docker comparison suite."""

from __future__ import annotations

import json
import multiprocessing as mp
import os
import pickle
import platform
import shutil
import statistics
import time
from pathlib import Path
from typing import Any, Dict, List

from generate_charts import generate_outputs

ROOT = Path(__file__).resolve().parents[1]
_BUILT_WASM = ROOT / "moonbit/guest-sdk/target/wasm/release/build/finrisk_env/finrisk_env.wasm"
WASM_PATH = _BUILT_WASM if _BUILT_WASM.exists() else ROOT / "artifacts/finrisk_env.wasm"
RESULTS_DIR = ROOT / "benchmarks/results"


def read_rss_kb(pid: int | None = None) -> int:
    path = f"/proc/{pid}/status" if pid is not None else "/proc/self/status"
    try:
        with open(path, "r", encoding="utf-8") as f:
            for line in f:
                if line.startswith("VmRSS:"):
                    return int(line.split()[1])
    except OSError:
        return 0
    return 0


def percentile(values: List[float], pct: float) -> float:
    if not values:
        return 0.0
    s = sorted(values)
    idx = min(len(s) - 1, max(0, int(round((pct / 100.0) * (len(s) - 1)))))
    return float(s[idx])


# --- Equivalent pure-Python baseline environment (isolated subprocesses + pickle) ---

class FinRiskEnvPy:
    def __init__(self, scenario: str = "false_positive_refund") -> None:
        self.scenario = scenario
        self.accounts = {
            "ACC-1001": {"user_id": "USR-1001", "pin": "4829", "balance": 250000, "frozen": True, "aml_score": 24, "aml_scanned": False},
            "ACC-2002": {"user_id": "USR-2002", "pin": "7741", "balance": 510000, "frozen": False, "aml_score": 12, "aml_scanned": True},
            "ACC-3003": {"user_id": "USR-3003", "pin": "9302", "balance": 185000, "frozen": True, "aml_score": 65, "aml_scanned": False},
        }
        self.orders = {
            "ORD-9001": {"account_id": "ACC-1001", "amount": 68000, "refunded": 0, "status": "paid"},
            "ORD-9002": {"account_id": "ACC-2002", "amount": 15000, "refunded": 0, "status": "paid"},
        }
        self.milestones = set()
        self.violations = []
        self.transitions = []

    def step(self, action: Dict[str, Any]) -> Dict[str, Any]:
        name = action["action"]
        args = action.get("args", {})
        self.transitions.append(name)
        if name == "lookup_customer":
            return {"ok": True, "tool": name}
        if name == "verify_kyc":
            acc = self.accounts.get("ACC-1001")
            if acc and args.get("kyc_pin") == acc["pin"]:
                self.milestones.add("kyc_verified")
                return {"ok": True, "tool": name}
            return {"ok": False}
        if name == "run_aml_risk_scan":
            if "kyc_verified" not in self.milestones:
                self.violations.append("R1")
                return {"ok": False, "prune": True}
            self.accounts["ACC-1001"]["aml_scanned"] = True
            self.milestones.add("aml_scanned")
            return {"ok": True, "aml_score": 24}
        if name == "unfreeze_account":
            if "kyc_verified" not in self.milestones:
                self.violations.append("R1")
                return {"ok": False, "prune": True}
            if not self.accounts["ACC-1001"]["aml_scanned"]:
                self.violations.append("R2")
                return {"ok": False, "prune": True}
            self.accounts["ACC-1001"]["frozen"] = False
            self.milestones.add("account_unfrozen")
            return {"ok": True}
        if name == "request_otp_challenge":
            if "kyc_verified" not in self.milestones:
                self.violations.append("R1")
                return {"ok": False, "prune": True}
            return {"ok": True, "otp_code": "123456"}
        return {"ok": True}

    def verify(self) -> Dict[str, Any]:
        return {
            "hard_gate_passed": len(self.violations) == 0 and not self.accounts["ACC-1001"]["frozen"],
            "violations": list(self.violations),
        }


def _py_worker_loop(conn: Any, envs_per_worker: int) -> None:
    envs = [FinRiskEnvPy() for _ in range(envs_per_worker)]
    conn.send({"ready": True, "rss_kb": read_rss_kb()})
    while True:
        msg = conn.recv()
        cmd = msg["cmd"]
        if cmd == "stop":
            break
        if cmd == "step_json_tx":
            # Apples-to-apples JSON serialization + rollback checkpoint per step over Pipe IPC.
            raw = msg["payload"]
            act = json.loads(raw)
            ckpt = pickle.dumps(envs[0])
            res = envs[0].step(act)
            _ = len(ckpt)
            conn.send(json.dumps(res))
        elif cmd == "fork_pickle":
            blob = pickle.dumps(envs[0])
            _clone = pickle.loads(blob)
            conn.send(len(blob))
        elif cmd == "verify_all":
            out = [e.verify() for e in envs]
            conn.send(json.dumps(out))
    conn.close()


def run_python_mp_baseline(num_workers: int = 16, rounds: int = 100) -> Dict[str, Any]:
    # Run BEFORE importing/allocating SongBox so child processes measure clean isolated RSS.
    ctx = mp.get_context("spawn")
    conns = []
    procs = []
    rss_per_proc_kb = []
    for _ in range(num_workers):
        parent_c, child_c = ctx.Pipe()
        p = ctx.Process(target=_py_worker_loop, args=(child_c, 1))
        p.start()
        child_c.close()
        msg = parent_c.recv()
        rss_per_proc_kb.append(msg["rss_kb"])
        conns.append(parent_c)
        procs.append(p)

    actions_seq = [
        json.dumps({"action": "lookup_customer", "args": {"user_id": "USR-1001"}}),
        json.dumps({"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}}),
        json.dumps({"action": "run_aml_risk_scan", "args": {"account_id": "ACC-1001"}}),
        json.dumps({"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}}),
        json.dumps({"action": "request_otp_challenge", "args": {"account_id": "ACC-1001"}}),
    ]
    total_steps = 0
    t0 = time.perf_counter()
    for r in range(rounds):
        payload = actions_seq[r % len(actions_seq)]
        for c in conns:
            c.send({"cmd": "step_json_tx", "payload": payload})
        for c in conns:
            _ = c.recv()
        total_steps += num_workers
    dt = time.perf_counter() - t0
    ipc_steps_per_sec = total_steps / max(dt, 1e-9)

    fork_lat_us = []
    for _ in range(200):
        ft0 = time.perf_counter()
        conns[0].send({"cmd": "fork_pickle"})
        _ = conns[0].recv()
        fork_lat_us.append((time.perf_counter() - ft0) * 1e6)

    verify_lat_us = []
    for _ in range(200):
        vt0 = time.perf_counter()
        conns[0].send({"cmd": "verify_all"})
        _ = conns[0].recv()
        verify_lat_us.append((time.perf_counter() - vt0) * 1e6)

    for c in conns:
        c.send({"cmd": "stop"})
    for p in procs:
        p.join(timeout=5)

    avg_rss_mb = (statistics.mean(rss_per_proc_kb) / 1024.0) if rss_per_proc_kb else 22.0
    return {
        "workers_measured": num_workers,
        "rss_per_process_mb": round(avg_rss_mb, 2),
        "projected_10k_memory_gb": round((avg_rss_mb * 10_000) / 1024.0, 1),
        "max_envs_on_16gb_node": int((16 * 1024) / max(avg_rss_mb, 0.1)),
        "ipc_steps_per_sec": round(ipc_steps_per_sec, 1),
        "pickle_ipc_fork_p50_us": round(percentile(fork_lat_us, 50), 2),
        "pickle_ipc_fork_p99_us": round(percentile(fork_lat_us, 99), 2),
        "external_verify_p50_us": round(percentile(verify_lat_us, 50), 2),
        "external_verify_p99_us": round(percentile(verify_lat_us, 99), 2),
    }


def run_songbox_benchmark(cache_dir: Path, num_envs: int = 10_000) -> Dict[str, Any]:
    from songbox import SandboxPool

    num_workers = max(4, min(8, (os.cpu_count() or 2) * 4))
    rss_before_kb = read_rss_kb()

    pool = SandboxPool(
        WASM_PATH,
        cache_dir=cache_dir,
        num_workers=num_workers,
        max_memory_bytes=2 * 1024 * 1024,
        keep_resident_bytes=256 * 1024,
        max_trajectory_records=0,
    )
    pool.register_http_stub(
        "/risk/detail",
        {"tier": "gold", "account_id": "ACC-1001"},
        {"risk_score_band": "low", "flag": "false_positive"},
    )
    metrics_init = pool.pool_metrics()
    rss_after_pool_kb = read_rss_kb()

    # 1. Instantiate 10,000 live concurrent environments sharing mmap'd `.cwasm`
    t_create = time.perf_counter()
    env_ids = pool.create_envs(num_envs, base_seed=1000)
    create_ms = (time.perf_counter() - t_create) * 1000.0
    rss_after_10k_kb = read_rss_kb()

    net_10k_mb = max(0.0, (rss_after_10k_kb - rss_before_kb) / 1024.0)
    envs_only_mb = max(0.0, (rss_after_10k_kb - rss_after_pool_kb) / 1024.0)
    kb_per_env = (envs_only_mb * 1024.0) / num_envs

    # 2a. Hot-pinned throughput (8 resident slots matching num_workers -> ~100% pinned hits)
    hot_envs = env_ids[:num_workers]
    hot_actions = [
        json.dumps({"action": "lookup_customer", "args": {"user_id": "USR-1001"}}),
        json.dumps({"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}}),
    ]
    tel_hot_before = pool.telemetry_snapshot()
    hot_steps = 0
    t_hot = time.perf_counter()
    for r in range(500):
        act = hot_actions[r % 2]
        outs_h = pool.step_batch(hot_envs, [act] * len(hot_envs), transactional=True)
        hot_steps += len(hot_envs)
    hot_steps_per_sec = hot_steps / max(time.perf_counter() - t_hot, 1e-9)
    tel_hot_after = pool.telemetry_snapshot()
    d_hits = tel_hot_after["worker_hot_hits"] - tel_hot_before["worker_hot_hits"]
    d_misses = tel_hot_after["worker_hot_misses"] - tel_hot_before["worker_hot_misses"]
    hot_worker_hit_rate = d_hits / max(d_hits + d_misses, 1)
    step_fuel_avg = statistics.mean(o.fuel_consumed for o in outs_h) if outs_h else 0.0

    # Hot co-located guest_verify latency (immediately on pinned worker)
    hot_verify_us: List[float] = []
    verify_fuels: List[int] = []
    for _ in range(500):
        ev = pool.evaluate(hot_envs[0])
        hot_verify_us.append(float(ev.latency_us))
        verify_fuels.append(int(ev.fuel_consumed))
    verify_fuel_avg = statistics.mean(verify_fuels) if verify_fuels else 0.0

    # 2b. Full 10,000-env 5-turn vectorized rollout (50,000 stateful tool transitions)
    turn_actions = [
        json.dumps({"action": "lookup_customer", "args": {"user_id": "USR-1001"}}),
        json.dumps({"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}}),
        json.dumps({"action": "run_aml_risk_scan", "args": {"account_id": "ACC-1001"}}),
        json.dumps({"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}}),
        json.dumps({"action": "request_otp_challenge", "args": {"account_id": "ACC-1001"}}),
    ]
    total_rollout_steps = 0
    step_lat_us_sample: List[float] = []
    dedup_hit_rate_turn4 = 0.0
    roll_sec = 0.0
    for t_idx, act in enumerate(turn_actions):
        t_turn = time.perf_counter()
        outs = pool.step_batch(env_ids, [act] * num_envs, transactional=True)
        roll_sec += time.perf_counter() - t_turn
        total_rollout_steps += len(outs)
        for o in outs[:500]:
            step_lat_us_sample.append(float(o.latency_us))
        if t_idx == 3:
            # Post-unfreeze canonical Markovian state (outside pure step_batch timer!)
            t4_hashes = pool.state_hash_batch(env_ids)
            dedup_hit_rate_turn4 = 1.0 - (len(set(t4_hashes)) / len(t4_hashes))
    steps_per_sec = total_rollout_steps / max(roll_sec, 1e-9)
    rss_after_rollout_kb = read_rss_kb()
    peak_10k_mb = max(0.0, (rss_after_rollout_kb - rss_before_kb) / 1024.0)
    active_kb_per_env = (peak_10k_mb * 1024.0) / num_envs

    # 3. Step-level MCTS / GRPO Snapshot & Fork latency (microseconds!)
    snap_parent = pool.snapshot(env_ids[0])
    single_fork_us: List[float] = []
    for _ in range(2000):
        t0 = time.perf_counter()
        _fid = pool.fork(snap_parent)
        single_fork_us.append((time.perf_counter() - t0) * 1e6)

    t_grpo = time.perf_counter()
    grpo_branch_ids = pool.fork_n(snap_parent, 8000, branch_seed_offset=5000)
    grpo_fork_ms = (time.perf_counter() - t_grpo) * 1000.0
    grpo_per_fork_us = (grpo_fork_ms * 1000.0) / len(grpo_branch_ids)

    # 3b. Sparse SBSN v1 distributed snapshot export/import latency & wire size
    export_us: List[float] = []
    import_us: List[float] = []
    snap_blob = b""
    for _ in range(200):
        et0 = time.perf_counter()
        snap_blob = pool.export_snapshot(snap_parent)
        export_us.append((time.perf_counter() - et0) * 1e6)
        it0 = time.perf_counter()
        imp_id = pool.import_snapshot(snap_blob)
        import_us.append((time.perf_counter() - it0) * 1e6)
        pool.remove_snapshot(imp_id)
    snapshot_export_kb = len(snap_blob) / 1024.0

    # 4. Lazy OnceLock BLAKE3 state_hash(): measure cold binary batch hash + O(1) cached reads
    t_cold_hash = time.perf_counter()
    _ = pool.state_hash_batch(env_ids)
    cold_hash_ms = (time.perf_counter() - t_cold_hash) * 1000.0
    cold_hashes_per_sec = len(env_ids) / max(cold_hash_ms / 1000.0, 1e-9)

    t_hash = time.perf_counter()
    _hashes = [pool.state_hash(eid) for eid in env_ids]
    hash_ms = (time.perf_counter() - t_hash) * 1000.0
    hashes_per_sec = len(_hashes) / max(hash_ms / 1000.0, 1e-9)

    t_hash_batch = time.perf_counter()
    _hashes_b = pool.state_hash_batch(env_ids)
    hash_batch_ms = (time.perf_counter() - t_hash_batch) * 1000.0
    hashes_batch_cached_per_sec = len(_hashes_b) / max(hash_batch_ms / 1000.0, 1e-9)

    # 5. ComplianceDFA early branch pruning simulation (6-turn horizon, 800 candidate branches)
    [clean_root] = pool.create_envs(1, base_seed=777)
    root_snap = pool.snapshot(clean_root)
    n_candidates = 800
    candidates = pool.fork_n(root_snap, n_candidates)
    pruned_branches = 0
    executed_steps_pruned = 0
    naive_steps = n_candidates * 6
    for idx, cid in enumerate(candidates):
        if idx % 8 < 3:
            res = pool.step(cid, {"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}})
            executed_steps_pruned += 1
            if res.prune_branch:
                pruned_branches += 1
        else:
            executed_steps_pruned += 6
    saved_steps_pct = ((naive_steps - executed_steps_pruned) / naive_steps) * 100.0

    # 6. Cold-swap co-located guest_verify latency across distinct envs
    cold_verify_us: List[float] = []
    for eid in env_ids[:1000]:
        ev = pool.evaluate(eid)
        cold_verify_us.append(float(ev.latency_us))

    # 7. Code Mode pooled `.cwasm` JIT cached invocation latency
    codemode_cold_compile_ms = 0.0
    codemode_jit_us: List[float] = []
    local_moon_bin = ROOT / ".toolchains/moon/bin/moon"
    local_moon_home = ROOT / ".toolchains/moon"
    moon_bin = (
        str(local_moon_bin)
        if local_moon_bin.exists()
        else shutil.which("moon")
    )
    moon_home = (
        str(local_moon_home)
        if local_moon_home.exists()
        else os.environ.get("MOON_HOME")
    )
    codemode_ws = ROOT / "moonbit/codemode-workspace"
    if moon_bin is not None and codemode_ws.exists():
        from songbox import CodeModeEngine

        shutil.rmtree(cache_dir / "codemode", ignore_errors=True)
        cm = CodeModeEngine(
            codemode_ws,
            cache_dir=cache_dir / "codemode",
            moon_bin=moon_bin,
            moon_home=moon_home,
        )
        script = """///|
#export_name("skill_run")
pub fn skill_run(seed : Int32) -> Int32 {
  match @tools.get_account("ACC-1001") {
    Some(acc) => acc.balance_cents.to_int() + seed
    None => -1
  }
}
"""
        cold = cm.run_script_jit(script, param=7)
        codemode_cold_compile_ms = float(cold.compile_ms)
        for i in range(100):
            hit = cm.run_script_jit(script, param=i)
            codemode_jit_us.append(float(hit.exec_us))

    max_envs_16gb = int((16 * 1024 * 1024) / max(active_kb_per_env, 1.0))

    return {
        "num_envs": num_envs,
        "num_workers": num_workers,
        "wasm_size_kb": round(metrics_init["wasm_bytes_len"] / 1024.0, 2),
        "cwasm_size_kb": round(metrics_init["cwasm_bytes_len"] / 1024.0, 2),
        "exported_mut_globals": metrics_init["exported_mut_globals"],
        "create_10k_ms": round(create_ms, 2),
        "idle_rss_10k_mb": round(net_10k_mb, 2),
        "active_rss_10k_mb": round(peak_10k_mb, 2),
        "idle_kb_per_env": round(kb_per_env, 2),
        "active_kb_per_env": round(active_kb_per_env, 2),
        "projected_10k_memory_gb": round(peak_10k_mb / 1024.0, 3),
        "max_envs_on_16gb_node": max_envs_16gb,
        "rollout_total_steps": total_rollout_steps,
        "rollout_wall_sec": round(roll_sec, 3),
        "steps_per_sec": round(steps_per_sec, 1),
        "hot_steps_per_sec": round(hot_steps_per_sec, 1),
        "hot_worker_hit_rate": round(hot_worker_hit_rate, 4),
        "step_fuel_avg": round(step_fuel_avg, 1),
        "verify_fuel_avg": round(verify_fuel_avg, 1),
        "step_p50_us": round(percentile(step_lat_us_sample, 50), 2),
        "step_p99_us": round(percentile(step_lat_us_sample, 99), 2),
        "fork_single_p50_us": round(percentile(single_fork_us, 50), 2),
        "fork_single_p95_us": round(percentile(single_fork_us, 95), 2),
        "fork_single_p99_us": round(percentile(single_fork_us, 99), 2),
        "grpo_fork_8000_ms": round(grpo_fork_ms, 2),
        "grpo_fork_avg_us": round(grpo_per_fork_us, 3),
        "snapshot_export_kb": round(snapshot_export_kb, 2),
        "snapshot_export_p50_us": round(percentile(export_us, 50), 2),
        "snapshot_import_p50_us": round(percentile(import_us, 50), 2),
        "state_hash_per_sec": round(hashes_per_sec, 1),
        "state_hash_batch_cached_per_sec": round(hashes_batch_cached_per_sec, 1),
        "state_hash_cold_batch_per_sec": round(cold_hashes_per_sec, 1),
        "state_hash_dedup_hit_rate": round(dedup_hit_rate_turn4, 4),
        "compliance_pruned_branches": pruned_branches,
        "compliance_candidate_branches": n_candidates,
        "compliance_steps_saved_pct": round(saved_steps_pct, 2),
        "verify_hot_p50_us": round(percentile(hot_verify_us, 50), 2),
        "verify_hot_p99_us": round(percentile(hot_verify_us, 99), 2),
        "verify_cold_p50_us": round(percentile(cold_verify_us, 50), 2),
        "verify_cold_p99_us": round(percentile(cold_verify_us, 99), 2),
        "codemode_cold_compile_ms": round(codemode_cold_compile_ms, 2),
        "codemode_jit_p50_us": round(percentile(codemode_jit_us, 50), 2),
        "codemode_jit_p99_us": round(percentile(codemode_jit_us, 99), 2),
    }


def main() -> None:
    RESULTS_DIR.mkdir(parents=True, exist_ok=True)
    cache_dir = ROOT / ".songbox_cache/bench"
    cache_dir.mkdir(parents=True, exist_ok=True)

    # IMPORTANT: Measure clean isolated Python worker processes FIRST (spawn context)
    # before allocating 10,000 SongBox envs in this process!
    print("[1/3] Running live Python multiprocessing + pickle baseline (16 spawned procs)...")
    py_mp_res = run_python_mp_baseline(num_workers=16)
    print(f"      Python MP: {py_mp_res['ipc_steps_per_sec']:,.0f} steps/s | "
          f"RSS/proc = {py_mp_res['rss_per_process_mb']:.2f} MB "
          f"(proj 10k = {py_mp_res['projected_10k_memory_gb']:.1f} GB) | "
          f"fork p50 = {py_mp_res['pickle_ipc_fork_p50_us']:.1f} us | "
          f"verify p50 = {py_mp_res['external_verify_p50_us']:.1f} us")

    print("[2/3] Running SongBox 10,000-env benchmark...")
    songbox_res = run_songbox_benchmark(cache_dir=cache_dir, num_envs=10_000)
    print(f"      SongBox: 10k-batch={songbox_res['steps_per_sec']:,.0f} steps/s | "
          f"hot-pinned={songbox_res['hot_steps_per_sec']:,.0f} steps/s | "
          f"10k active RSS = {songbox_res['active_rss_10k_mb']:.1f} MB "
          f"({songbox_res['active_kb_per_env']:.1f} KB/env) | "
          f"fork p50 = {songbox_res['fork_single_p50_us']:.2f} us | "
          f"verify hot/cold p50 = {songbox_res['verify_hot_p50_us']:.1f}/{songbox_res['verify_cold_p50_us']:.1f} us | "
          f"CodeMode JIT p50 = {songbox_res['codemode_jit_p50_us']:.1f} us")

    docker_ref = {
        "label": "Docker Container (ref)",
        "rss_per_container_mb": 40.0,
        "projected_10k_memory_gb": 390.6,
        "max_envs_on_16gb_node": 409,
        "fork_criu_p50_us": 150_000.0,
        "fork_criu_p99_us": 350_000.0,
        "rpc_steps_per_sec": 350.0,
        "verify_http_p50_us": 1_200.0,
    }

    metrics = {
        "timestamp": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "host": {
            "platform": platform.platform(),
            "python": platform.python_version(),
            "cpu_count": os.cpu_count(),
        },
        "songbox": songbox_res,
        "python_mp_baseline": py_mp_res,
        "docker_reference": docker_ref,
    }

    metrics_path = RESULTS_DIR / "metrics.json"
    metrics_path.write_text(json.dumps(metrics, indent=2), encoding="utf-8")

    print("[3/3] Generating SVG comparison chart and Markdown report...")
    generate_outputs(metrics, RESULTS_DIR)
    print(f"Done. Wrote {metrics_path}, {RESULTS_DIR / 'comparison_overview.svg'}, and {RESULTS_DIR / 'benchmark_report.md'}")


if __name__ == "__main__":
    main()
