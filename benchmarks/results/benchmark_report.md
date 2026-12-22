# SongBox Benchmark Report

- **Timestamp**: `2026-12-22T10:16:26Z`
- **Host**: `Linux-5.14.0-704.el9.x86_64-x86_64-with-glibc2.34` (2 vCPU, Python `3.12.16`)
- **Guest Artifact**: `finrisk_env.wasm` (**96.29 KB**) -> AOT `.cwasm` (**519.55 KB**), `8` exported mutable globals captured in every `TripletSnapshot`

![SongBox Comparison Overview](comparison_overview.svg)

## 1. Core Metrics Summary

| Metric | SongBox (Measured) | Python MP + Pickle (Measured, 16 spawned procs) | Docker Container (Ref) |
| --- | ---: | ---: | ---: |
| **10,000 Concurrent Envs Memory** | **153.9 MB (0.150 GB)** | 201.6 GB (projected) | 390.6 GB |
| **Memory per Env** | **15.76 KB (active) / 0.81 KB (idle)** | 20.65 MB | 40.0 MB |
| **Estimated Max Envs (16 GB Node)** | **1,064,760** | 793 | 409 |
| **Rollout Throughput (hot-pinned)** | **54,589.3 steps/s** | 10,778.1 steps/s | 350.0 steps/s |
| **Rollout Throughput (10k rotating swap)** | **57,959.8 steps/s** | OOM on 16 GB node | OOM on 16 GB node |
| **Snapshot + Fork Latency (p50 / p99)** | **0.68 / 1.28 us** | 116.1 / 263.3 us | 150,000 / 350,000 us |
| **GRPO Batch Fork (8,000 branches)** | **6.41 ms (0.802 us/branch)** | N/A | N/A |
| **Verifier Latency (hot / cold p50)** | **39.00 / 41.00 us** | 72.68 us (IPC p50) | 1,200 us |
| **Code Mode JIT Cached Exec (p50 / p99)** | **6.0 / 11.0 us** (cold `160.6 ms`) | N/A | N/A |

## 2. MCTS / GRPO State Deduplication & ComplianceDFA Pruning

- **10,000-Env Spawn Time** (`.cwasm` mmap + CoW `Arc` template fork): **7.84 ms**
- **5-Turn Vectorized Rollout** (`50,000` stateful tool transitions): **0.863 s** (`p50 = 26.0 us`, `p99 = 83.0 us`)
- **O(1) BLAKE3 `state_hash()` Throughput**: **1,095,610 hashes/s** (Turn-4 post-unfreeze dedup hit rate **`99.98%`** across 10,000 identical business states)
- **ComplianceDFA Early Branch Pruning**: Pruned **300/800** non-compliant branches at Turn 1, saving **31.25%** of wasted environment transitions.

## 3. Methodology & Reproducibility

Re-run locally:

```bash
python benchmarks/run_benchmark.py
```

- Python baseline runs **first** in clean `spawn`ed worker processes (before SongBox allocates 10k envs) communicating JSON + per-step `pickle` checkpoint over `multiprocessing.Pipe`; physical `VmRSS` is read directly from `/proc/<pid>/status`.
- SongBox pool runs in-process with `max_memory_bytes = 2 MiB`, `linear_memory_keep_resident = 256 KiB`, `num_workers = 2`, and zero-`madvise` userspace dirty-watermark reset. Both hot-pinned throughput (matching Python's hot worker count) and full 10,000-env rotating swap throughput are reported transparently.
- Docker numbers are standard reference figures for one-container-per-env deployments (~40 MB RSS/container, ~150 ms CRIU checkpoint/restore).
