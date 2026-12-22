# SongBox Benchmark Report

- **Timestamp**: `2026-12-22T08:19:00Z`
- **Host**: `Linux-5.14.0-704.el9.x86_64-x86_64-with-glibc2.34` (2 vCPU, Python `3.12.16`)
- **Guest Artifact**: `finrisk_env.wasm` (**96.29 KB**) -> AOT `.cwasm` (**519.55 KB**), `8` exported mutable globals captured in every `TripletSnapshot`

![SongBox Comparison Overview](comparison_overview.svg)

## 1. Core Metrics Summary

| Metric | SongBox (Measured) | Python MP + Pickle (Measured, 16 spawned procs) | Docker Container (Ref) |
| --- | ---: | ---: | ---: |
| **10,000 Concurrent Envs Memory** | **156.5 MB (0.153 GB)** | 203.2 GB (projected) | 390.6 GB |
| **Memory per Env** | **16.03 KB (active) / 0.23 KB (idle)** | 20.81 MB | 40.0 MB |
| **Estimated Max Envs (16 GB Node)** | **1,046,744** | 787 | 409 |
| **Rollout Throughput (hot-pinned)** | **37,733.5 steps/s** | 11,008.1 steps/s | 350.0 steps/s |
| **Rollout Throughput (10k rotating swap)** | **51,960.6 steps/s** | OOM on 16 GB node | OOM on 16 GB node |
| **Snapshot + Fork Latency (p50 / p99)** | **0.67 / 1.26 us** | 110.9 / 593.6 us | 150,000 / 350,000 us |
| **GRPO Batch Fork (8,000 branches)** | **6.76 ms (0.846 us/branch)** | N/A | N/A |
| **Verifier Latency (hot / cold p50)** | **40.00 / 41.00 us** | 70.52 us (IPC p50) | 1,200 us |

## 2. MCTS / GRPO State Deduplication & ComplianceDFA Pruning

- **10,000-Env Spawn Time** (`.cwasm` mmap + CoW `Arc` template fork): **5.05 ms**
- **5-Turn Vectorized Rollout** (`50,000` stateful tool transitions): **0.962 s** (`p50 = 28.0 us`, `p99 = 77.0 us`)
- **O(1) BLAKE3 `state_hash()` Throughput**: **1,112,872 hashes/s** (Turn-4 post-unfreeze dedup hit rate **`99.98%`** across 10,000 identical business states)
- **ComplianceDFA Early Branch Pruning**: Pruned **300/800** non-compliant branches at Turn 1, saving **31.25%** of wasted environment transitions.

## 3. Methodology & Reproducibility

Re-run locally:

```bash
python benchmarks/run_benchmark.py
```

- Python baseline runs **first** in clean `spawn`ed worker processes (before SongBox allocates 10k envs) communicating JSON + per-step `pickle` checkpoint over `multiprocessing.Pipe`; physical `VmRSS` is read directly from `/proc/<pid>/status`.
- SongBox pool runs in-process with `max_memory_bytes = 2 MiB`, `linear_memory_keep_resident = 256 KiB`, `num_workers = 2`, and zero-`madvise` userspace dirty-watermark reset. Both hot-pinned throughput (matching Python's hot worker count) and full 10,000-env rotating swap throughput are reported transparently.
- Docker numbers are standard reference figures for one-container-per-env deployments (~40 MB RSS/container, ~150 ms CRIU checkpoint/restore).
