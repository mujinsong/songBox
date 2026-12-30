#!/usr/bin/env python3
"""Pure-Python SVG chart and Markdown report generator for SongBox benchmarks."""

from __future__ import annotations

import html
import json
import math
from pathlib import Path
from typing import Any, Dict


def _svg_bar_panel(
    x0: float,
    y0: float,
    width: float,
    height: float,
    title: str,
    subtitle: str,
    items: list[tuple[str, float, str, str]],
    *,
    log_scale: bool = False,
) -> str:
    """Render one crisp SVG bar chart panel with inline numeric annotations."""
    pad_l, pad_r, pad_t, pad_b = 20, 20, 56, 56
    plot_w = width - pad_l - pad_r
    plot_h = height - pad_t - pad_b
    vals = [max(v, 1e-6) for _, v, _, _ in items]
    if log_scale:
        logs = [math.log10(v) for v in vals]
        min_l = min(0.0, math.floor(min(logs)))
        max_l = max(logs) + 0.5
        def norm(v: float) -> float:
            return (math.log10(max(v, 1e-6)) - min_l) / max(max_l - min_l, 1e-6)
    else:
        max_v = max(vals) * 1.22
        def norm(v: float) -> float:
            return v / max(max_v, 1e-6)

    parts = [
        f'<rect x="{x0}" y="{y0}" width="{width}" height="{height}" rx="12" fill="#131926" stroke="#263248" stroke-width="1"/>',
        f'<text x="{x0 + 18}" y="{y0 + 26}" fill="#f1f5f9" font-size="14" font-weight="700" font-family="ui-sans-serif, system-ui, sans-serif">{html.escape(title)}</text>',
        f'<text x="{x0 + 18}" y="{y0 + 44}" fill="#94a3b8" font-size="11" font-family="ui-sans-serif, system-ui, sans-serif">{html.escape(subtitle)}</text>',
        f'<line x1="{x0 + pad_l}" y1="{y0 + pad_t + plot_h}" x2="{x0 + pad_l + plot_w}" y2="{y0 + pad_t + plot_h}" stroke="#334155" stroke-width="1"/>',
    ]

    n = len(items)
    slot = plot_w / max(n, 1)
    bar_w = min(68.0, slot * 0.58)
    for idx, (label, val, txt, color) in enumerate(items):
        frac = max(0.03, min(1.0, norm(val)))
        bh = frac * plot_h
        bx = x0 + pad_l + idx * slot + (slot - bar_w) / 2.0
        by = y0 + pad_t + plot_h - bh
        parts.append(
            f'<rect x="{bx:.1f}" y="{by:.1f}" width="{bar_w:.1f}" height="{bh:.1f}" rx="5" fill="{color}"/>'
        )
        parts.append(
            f'<text x="{bx + bar_w / 2.0:.1f}" y="{by - 7:.1f}" text-anchor="middle" fill="#e2e8f0" font-size="11" font-weight="600" font-family="ui-monospace, monospace">{html.escape(txt)}</text>'
        )
        lines = label.split("\n")
        for li, line in enumerate(lines):
            parts.append(
                f'<text x="{bx + bar_w / 2.0:.1f}" y="{y0 + pad_t + plot_h + 18 + li * 13:.1f}" text-anchor="middle" fill="#cbd5e1" font-size="10.5" font-family="ui-sans-serif, system-ui, sans-serif">{html.escape(line)}</text>'
            )
    return "\n".join(parts)


def generate_outputs(metrics: Dict[str, Any], out_dir: Path) -> None:
    out_dir.mkdir(parents=True, exist_ok=True)
    sb = metrics["songbox"]
    py = metrics["python_mp_baseline"]
    dk = metrics["docker_reference"]
    host = metrics["host"]

    p1 = _svg_bar_panel(
        24, 96, 368, 320,
        "1. 10,000 Concurrent Env Memory",
        "Lower is better (GB, log10 scale)",
        [
            ("SongBox\n(Measured)", sb["projected_10k_memory_gb"], f'{sb["active_rss_10k_mb"]:.0f} MB', "#10b981"),
            ("Python MP\n(Spawn proj)", py["projected_10k_memory_gb"], f'{py["projected_10k_memory_gb"]:.0f} GB', "#f59e0b"),
            ("Docker\n(Ref 40MB)", dk["projected_10k_memory_gb"], f'{dk["projected_10k_memory_gb"]:.0f} GB', "#ef4444"),
        ],
        log_scale=True,
    )
    p2 = _svg_bar_panel(
        416, 96, 368, 320,
        "2. Rollout Throughput (steps/s)",
        "Higher is better (log10 scale, tx steps)",
        [
            ("SongBox\n(Hot pinned)", sb["hot_steps_per_sec"], f'{sb["hot_steps_per_sec"]:,.0f}/s', "#06b6d4"),
            ("SongBox\n(10k swap)", sb["steps_per_sec"], f'{sb["steps_per_sec"]:,.0f}/s', "#10b981"),
            ("Python MP\n(IPC Pipe)", py["ipc_steps_per_sec"], f'{py["ipc_steps_per_sec"]:,.0f}/s', "#f59e0b"),
            ("Docker\n(Ref RPC)", dk["rpc_steps_per_sec"], f'{dk["rpc_steps_per_sec"]:,.0f}/s', "#ef4444"),
        ],
        log_scale=True,
    )
    p3 = _svg_bar_panel(
        808, 96, 368, 320,
        "3. Fork from Existing Snapshot (p50 us)",
        "Lower is better (microseconds, log10 scale)",
        [
            ("SongBox\n(GRPO avg)", max(sb["grpo_fork_avg_us"], 0.1), f'{sb["grpo_fork_avg_us"]:.1f} us', "#06b6d4"),
            ("SongBox\n(Fork p50)", max(sb["fork_single_p50_us"], 0.1), f'{sb["fork_single_p50_us"]:.1f} us', "#10b981"),
            ("Python MP\n(Pickle IPC)", py["pickle_ipc_fork_p50_us"], f'{py["pickle_ipc_fork_p50_us"]:.0f} us', "#f59e0b"),
            ("Docker\n(CRIU Ref)", dk["fork_criu_p50_us"], "150 ms", "#ef4444"),
        ],
        log_scale=True,
    )

    banner = (
        f'ComplianceDFA Pruning: {sb["compliance_steps_saved_pct"]:.1f}% saved '
        f'({sb["compliance_pruned_branches"]}/{sb["compliance_candidate_branches"]} pruned T1)  |  '
        f'Verify hot/cold p50: {sb["verify_hot_p50_us"]:.1f}/{sb["verify_cold_p50_us"]:.1f} us  |  '
        f'CodeMode JIT p50: {sb.get("codemode_jit_p50_us", 0.0):.1f} us  |  '
        f'.wasm: {sb["wasm_size_kb"]:.1f} KB'
    )

    svg = f"""<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1200 480" width="1200" height="480">
  <rect x="0" y="0" width="1200" height="480" fill="#0b0f19"/>
  <text x="28" y="42" fill="#f8fafc" font-size="22" font-weight="800" font-family="ui-sans-serif, system-ui, sans-serif">SongBox Benchmark: MoonBit + Rust Wasm Agent Sandbox (10,000 Concurrent Envs)</text>
  <text x="28" y="68" fill="#94a3b8" font-size="12.5" font-family="ui-sans-serif, system-ui, sans-serif">Host: {host["cpu_count"]} vCPU  |  Python {html.escape(str(host["python"]))}  |  Env: finrisk_env (tau-bench style)  |  Zero-madvise userspace hot reset</text>
  {p1}
  {p2}
  {p3}
  <rect x="24" y="432" width="1152" height="34" rx="8" fill="#172033" stroke="#263248" stroke-width="1"/>
  <text x="600" y="454" text-anchor="middle" fill="#a7f3d0" font-size="12" font-weight="600" font-family="ui-monospace, monospace">{html.escape(banner)}</text>
</svg>
"""
    (out_dir / "comparison_overview.svg").write_text(svg, encoding="utf-8")

    md = f"""# SongBox Benchmark Report

- **Timestamp**: `{metrics["timestamp"]}`
- **Host**: `{host["platform"]}` ({host["cpu_count"]} vCPU, Python `{host["python"]}`)
- **Guest Artifact**: `finrisk_env.wasm` (**{sb["wasm_size_kb"]:.2f} KB**) -> AOT `.cwasm` (**{sb["cwasm_size_kb"]:.2f} KB**), `{sb["exported_mut_globals"]}` exported mutable globals captured in every `TripletSnapshot`

![SongBox Comparison Overview](comparison_overview.svg)

## 1. Core Metrics Summary

| Metric | SongBox (Measured / `实测`) | Python MP + Pickle (16 procs; mem projected / `16进程实测·内存外推`) | Docker Container (Reference / `行业参考值`) |
| --- | ---: | ---: | ---: |
| **10,000 Concurrent Envs Memory** | **{sb["active_rss_10k_mb"]:.1f} MB ({sb["projected_10k_memory_gb"]:.3f} GB)** | {py["projected_10k_memory_gb"]:.1f} GB (projected from 16 procs) | {dk["projected_10k_memory_gb"]:.1f} GB (ref) |
| **Memory per Env** | **{sb["active_kb_per_env"]:.2f} KB (active) / {sb["idle_kb_per_env"]:.2f} KB (idle)** | {py["rss_per_process_mb"]:.2f} MB (measured) | {dk["rss_per_container_mb"]:.1f} MB (ref) |
| **Estimated Max Envs (16 GB Node)** | **{sb["max_envs_on_16gb_node"]:,}** (projected) | {py["max_envs_on_16gb_node"]:,} (projected) | {dk["max_envs_on_16gb_node"]:,} (ref) |
| **Rollout Throughput (hot-pinned)** | **{sb["hot_steps_per_sec"]:,.1f} steps/s** (measured) | {py["ipc_steps_per_sec"]:,.1f} steps/s (measured) | {dk["rpc_steps_per_sec"]:,.1f} steps/s (ref) |
| **Rollout Throughput (10k rotating swap)** | **{sb["steps_per_sec"]:,.1f} steps/s** (measured) | OOM on 16 GB node (projected) | OOM on 16 GB node (ref) |
| **Fork from Existing Snapshot (p50 / p99)** | **{sb["fork_single_p50_us"]:.2f} / {sb["fork_single_p99_us"]:.2f} us** (parent snapshot created prior to timer) | {py["pickle_ipc_fork_p50_us"]:.1f} / {py["pickle_ipc_fork_p99_us"]:.1f} us (pickle+IPC) | 150,000 / 350,000 us (CRIU ref) |
| **GRPO Batch Fork (8,000 branches)** | **{sb["grpo_fork_8000_ms"]:.2f} ms ({sb["grpo_fork_avg_us"]:.3f} us/branch)** | N/A | N/A |
| **Sparse Snapshot Wire (`SBSN` v1)** | **{sb.get("snapshot_export_kb", 0.0):.2f} KB** (export `{sb.get("snapshot_export_p50_us", 0.0):.1f} us` / import `{sb.get("snapshot_import_p50_us", 0.0):.1f} us`) | N/A | N/A |
| **Verifier Latency (hot / cold p50)** | **{sb["verify_hot_p50_us"]:.2f} / {sb["verify_cold_p50_us"]:.2f} us** | {py["external_verify_p50_us"]:.2f} us (IPC p50) | 1,200 us |
| **Code Mode JIT Cached Exec (p50 / p99)** | **{sb.get("codemode_jit_p50_us", 0.0):.1f} / {sb.get("codemode_jit_p99_us", 0.0):.1f} us** (cold `{sb.get("codemode_cold_compile_ms", 0.0):.1f} ms`) | N/A | N/A |

## 2. MCTS / GRPO State Deduplication & ComplianceDFA Pruning

- **10,000-Env Spawn Time** (`.cwasm` mmap + CoW `Arc` template fork): **{sb["create_10k_ms"]:.2f} ms**
- **5-Turn Vectorized Rollout** (`{sb["rollout_total_steps"]:,}` stateful tool transitions): **{sb["rollout_wall_sec"]:.3f} s** (`p50 = {sb["step_p50_us"]:.1f} us`, `p99 = {sb["step_p99_us"]:.1f} us`)
- **O(1) BLAKE3 `state_hash()` Throughput**: **{sb["state_hash_per_sec"]:,.0f} hashes/s** single / **{sb.get("state_hash_batch_cached_per_sec", 0.0):,.0f} hashes/s** cached batch / **{sb.get("state_hash_cold_batch_per_sec", 0.0):,.0f} hashes/s** cold binary batch (Turn-4 post-unfreeze dedup hit rate **`{sb["state_hash_dedup_hit_rate"]*100:.2f}%`** across 10,000 identical business states)
- **Hot-Worker Slot Affinity & Guest Fuel Efficiency**: **{sb.get("hot_worker_hit_rate", 0.0)*100:.2f}%** hot slot hit rate across `{sb["num_workers"]}` slots; avg **`{sb.get("step_fuel_avg", 0.0):,.0f}`** Wasm instructions/step, **`{sb.get("verify_fuel_avg", 0.0):,.0f}`** Wasm instructions/verify
- **ComplianceDFA Early Branch Pruning**: Pruned **{sb["compliance_pruned_branches"]}/{sb["compliance_candidate_branches"]}** non-compliant branches at Turn 1, saving **{sb["compliance_steps_saved_pct"]:.2f}%** of wasted environment transitions.

## 3. Methodology & Reproducibility

Re-run locally:

```bash
python benchmarks/run_benchmark.py
```

- Python baseline runs **first** in clean `spawn`ed worker processes (before SongBox allocates 10k envs) communicating JSON + per-step `pickle` checkpoint over `multiprocessing.Pipe`; physical `VmRSS` is read directly from `/proc/<pid>/status`. Its 10,000-env total memory is linearly **projected** from the 16 measured processes.
- SongBox pool runs in-process with `max_memory_bytes = 2 MiB`, `linear_memory_keep_resident = 256 KiB`, `num_workers = {sb["num_workers"]}`, and zero-`madvise` userspace dirty-watermark reset. Both hot-pinned throughput (matching Python's hot worker count) and full 10,000-env rotating swap throughput are **measured**.
- In `benchmarks/run_benchmark.py`, `snap_parent = pool.snapshot(env_ids[0])` is captured **before** the `single_fork_us` loop; therefore `{sb["fork_single_p50_us"]:.2f} us` is strictly the median **fork latency from an existing snapshot**, not end-to-end snapshot+fork+first-write+verify+cleanup latency.
- Docker numbers are standard **reference** figures for one-container-per-env deployments (~40 MB RSS/container, ~150 ms CRIU checkpoint/restore).
"""
    (out_dir / "benchmark_report.md").write_text(md, encoding="utf-8")


if __name__ == "__main__":
    p = Path(__file__).resolve().parent / "results/metrics.json"
    data = json.loads(p.read_text(encoding="utf-8"))
    generate_outputs(data, p.parent)
