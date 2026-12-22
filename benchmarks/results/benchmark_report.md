# SongBox Benchmark Report

- **Timestamp**: `2026-12-22T12:25:14Z`
- **Host**: `Linux-5.14.0-704.el9.x86_64-x86_64-with-glibc2.34` (2 vCPU, Python `3.12.16`)
- **Guest Artifact**: `finrisk_env.wasm` (**96.41 KB**) -> AOT `.cwasm` (**523.98 KB**), `8` exported mutable globals captured in every `TripletSnapshot`

![SongBox Comparison Overview](comparison_overview.svg)

## 1. Core Metrics Summary

| Metric | SongBox (Measured) | Python MP + Pickle (Measured, 16 spawned procs) | Docker Container (Ref) |
| --- | ---: | ---: | ---: |
| **10,000 Concurrent Envs Memory** | **157.8 MB (0.154 GB)** | 201.6 GB (projected) | 390.6 GB |
| **Memory per Env** | **16.16 KB (active) / 0.82 KB (idle)** | 20.64 MB | 40.0 MB |
| **Estimated Max Envs (16 GB Node)** | **1,038,296** | 793 | 409 |
| **Rollout Throughput (hot-pinned)** | **46,522.3 steps/s** | 14,919.5 steps/s | 350.0 steps/s |
| **Rollout Throughput (10k rotating swap)** | **51,699.4 steps/s** | OOM on 16 GB node | OOM on 16 GB node |
| **Snapshot + Fork Latency (p50 / p99)** | **0.74 / 1.37 us** | 97.1 / 570.4 us | 150,000 / 350,000 us |
| **GRPO Batch Fork (8,000 branches)** | **6.86 ms (0.857 us/branch)** | N/A | N/A |
| **Verifier Latency (hot / cold p50)** | **57.00 / 39.00 us** | 81.07 us (IPC p50) | 1,200 us |
| **Code Mode JIT Cached Exec (p50 / p99)** | **9.0 / 18.0 us** (cold `146.2 ms`) | N/A | N/A |

## 2. MCTS / GRPO State Deduplication & ComplianceDFA Pruning

- **10,000-Env Spawn Time** (`.cwasm` mmap + CoW `Arc` template fork): **9.51 ms**
- **5-Turn Vectorized Rollout** (`50,000` stateful tool transitions): **0.967 s** (`p50 = 33.0 us`, `p99 = 118.0 us`)
- **O(1) BLAKE3 `state_hash()` Throughput**: **1,063,745 hashes/s** cached / **206,051 hashes/s** cold binary batch (Turn-4 post-unfreeze dedup hit rate **`99.98%`** across 10,000 identical business states)
- **ComplianceDFA Early Branch Pruning**: Pruned **300/800** non-compliant branches at Turn 1, saving **31.25%** of wasted environment transitions.

## 3. Methodology & Reproducibility

Re-run locally:

```bash
python benchmarks/run_benchmark.py
```

- Python baseline runs **first** in clean `spawn`ed worker processes (before SongBox allocates 10k envs) communicating JSON + per-step `pickle` checkpoint over `multiprocessing.Pipe`; physical `VmRSS` is read directly from `/proc/<pid>/status`.
- SongBox pool runs in-process with `max_memory_bytes = 2 MiB`, `linear_memory_keep_resident = 256 KiB`, `num_workers = 2`, and zero-`madvise` userspace dirty-watermark reset. Both hot-pinned throughput (matching Python's hot worker count) and full 10,000-env rotating swap throughput are reported transparently.
- Docker numbers are standard reference figures for one-container-per-env deployments (~40 MB RSS/container, ~150 ms CRIU checkpoint/restore).
