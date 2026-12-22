# SongBox Benchmark Report

- **Timestamp**: `2026-12-22T12:40:16Z`
- **Host**: `Linux-5.14.0-704.el9.x86_64-x86_64-with-glibc2.34` (2 vCPU, Python `3.12.16`)
- **Guest Artifact**: `finrisk_env.wasm` (**96.41 KB**) -> AOT `.cwasm` (**523.98 KB**), `8` exported mutable globals captured in every `TripletSnapshot`

![SongBox Comparison Overview](comparison_overview.svg)

## 1. Core Metrics Summary

| Metric | SongBox (Measured) | Python MP + Pickle (Measured, 16 spawned procs) | Docker Container (Ref) |
| --- | ---: | ---: | ---: |
| **10,000 Concurrent Envs Memory** | **151.4 MB (0.148 GB)** | 204.3 GB (projected) | 390.6 GB |
| **Memory per Env** | **15.51 KB (active) / 0.83 KB (idle)** | 20.92 MB | 40.0 MB |
| **Estimated Max Envs (16 GB Node)** | **1,081,982** | 783 | 409 |
| **Rollout Throughput (hot-pinned)** | **30,222.8 steps/s** | 11,171.2 steps/s | 350.0 steps/s |
| **Rollout Throughput (10k rotating swap)** | **52,793.0 steps/s** | OOM on 16 GB node | OOM on 16 GB node |
| **Snapshot + Fork Latency (p50 / p99)** | **1.05 / 1.65 us** | 106.5 / 154.1 us | 150,000 / 350,000 us |
| **GRPO Batch Fork (8,000 branches)** | **9.72 ms (1.215 us/branch)** | N/A | N/A |
| **Sparse Snapshot Wire (`SBSN` v1)** | **40.31 KB** (export `14.3 us` / import `16.3 us`) | N/A | N/A |
| **Verifier Latency (hot / cold p50)** | **44.00 / 62.00 us** | 88.24 us (IPC p50) | 1,200 us |
| **Code Mode JIT Cached Exec (p50 / p99)** | **6.0 / 22.0 us** (cold `153.4 ms`) | N/A | N/A |

## 2. MCTS / GRPO State Deduplication & ComplianceDFA Pruning

- **10,000-Env Spawn Time** (`.cwasm` mmap + CoW `Arc` template fork): **8.53 ms**
- **5-Turn Vectorized Rollout** (`50,000` stateful tool transitions): **0.947 s** (`p50 = 32.0 us`, `p99 = 166.0 us`)
- **O(1) BLAKE3 `state_hash()` Throughput**: **708,153 hashes/s** cached / **157,128 hashes/s** cold binary batch (Turn-4 post-unfreeze dedup hit rate **`99.98%`** across 10,000 identical business states)
- **ComplianceDFA Early Branch Pruning**: Pruned **300/800** non-compliant branches at Turn 1, saving **31.25%** of wasted environment transitions.

## 3. Methodology & Reproducibility

Re-run locally:

```bash
python benchmarks/run_benchmark.py
```

- Python baseline runs **first** in clean `spawn`ed worker processes (before SongBox allocates 10k envs) communicating JSON + per-step `pickle` checkpoint over `multiprocessing.Pipe`; physical `VmRSS` is read directly from `/proc/<pid>/status`.
- SongBox pool runs in-process with `max_memory_bytes = 2 MiB`, `linear_memory_keep_resident = 256 KiB`, `num_workers = 8`, and zero-`madvise` userspace dirty-watermark reset. Both hot-pinned throughput (matching Python's hot worker count) and full 10,000-env rotating swap throughput are reported transparently.
- Docker numbers are standard reference figures for one-container-per-env deployments (~40 MB RSS/container, ~150 ms CRIU checkpoint/restore).
