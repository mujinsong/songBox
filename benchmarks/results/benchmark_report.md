# SongBox Benchmark Report

- **Timestamp**: `2026-12-22T07:30:46Z`
- **Host**: `Linux-5.14.0-704.el9.x86_64-x86_64-with-glibc2.34` (2 vCPU, Python `3.12.15`)
- **Guest Artifact**: `finrisk_env.wasm` (**120.73 KB**) -> AOT `.cwasm` (**644.51 KB**), `8` exported mutable globals captured in every `TripletSnapshot`

![SongBox Comparison Overview](comparison_overview.svg)

## 1. Core Metrics Summary

| Metric | SongBox (Measured) | Python MP + Pickle (Measured, 16 spawned procs) | Docker Container (Ref) |
| --- | ---: | ---: | ---: |
| **10,000 Concurrent Envs Memory** | **1316.2 MB (1.285 GB)** | 203.7 GB (projected) | 390.6 GB |
| **Memory per Env** | **134.78 KB (active) / 0.82 KB (idle)** | 20.86 MB | 40.0 MB |
| **Estimated Max Envs (16 GB Node)** | **124,476** | 785 | 409 |
| **Rollout Throughput (hot-pinned)** | **6,260.9 steps/s** | 11,633.8 steps/s | 350.0 steps/s |
| **Rollout Throughput (10k rotating swap)** | **5,723.6 steps/s** | OOM on 16 GB node | OOM on 16 GB node |
| **Snapshot + Fork Latency (p50 / p99)** | **0.66 / 1.39 us** | 100.4 / 672.6 us | 150,000 / 350,000 us |
| **GRPO Batch Fork (8,000 branches)** | **5.36 ms (0.670 us/branch)** | N/A | N/A |
| **Verifier Latency (hot / cold p50)** | **144.00 / 167.00 us** | 61.10 us (IPC p50) | 1,200 us |

## 2. MCTS / GRPO State Deduplication & ComplianceDFA Pruning

- **10,000-Env Spawn Time** (`.cwasm` mmap + CoW `Arc` template fork): **8.25 ms**
- **5-Turn Vectorized Rollout** (`50,000` stateful tool transitions): **8.736 s** (`p50 = 294.0 us`, `p99 = 545.0 us`)
- **O(1) BLAKE3 `state_hash()` Throughput**: **1,322,249 hashes/s** (Turn-4 post-unfreeze dedup hit rate **`99.98%`** across 10,000 identical business states)
- **ComplianceDFA Early Branch Pruning**: Pruned **300/800** non-compliant branches at Turn 1, saving **31.25%** of wasted environment transitions.

## 3. Methodology & Reproducibility

Re-run locally:

```bash
python benchmarks/run_benchmark.py
```

- Python baseline runs **first** in clean `spawn`ed worker processes (before SongBox allocates 10k envs) communicating JSON + per-step `pickle` checkpoint over `multiprocessing.Pipe`; physical `VmRSS` is read directly from `/proc/<pid>/status`.
- SongBox pool runs in-process with `max_memory_bytes = 2 MiB`, `linear_memory_keep_resident = 256 KiB`, `num_workers = 2`, and zero-`madvise` userspace dirty-watermark reset. Both hot-pinned throughput (matching Python's hot worker count) and full 10,000-env rotating swap throughput are reported transparently.
- Docker numbers are standard reference figures for one-container-per-env deployments (~40 MB RSS/container, ~150 ms CRIU checkpoint/restore).
