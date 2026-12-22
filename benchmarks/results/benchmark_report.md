# SongBox Benchmark Report

- **Timestamp**: `2026-12-22T14:22:18Z`
- **Host**: `Linux-5.14.0-704.el9.x86_64-x86_64-with-glibc2.34` (2 vCPU, Python `3.12.16`)
- **Guest Artifact**: `finrisk_env.wasm` (**105.65 KB**) -> AOT `.cwasm` (**600.43 KB**), `8` exported mutable globals captured in every `TripletSnapshot`

![SongBox Comparison Overview](comparison_overview.svg)

## 1. Core Metrics Summary

| Metric | SongBox (Measured) | Python MP + Pickle (Measured, 16 spawned procs) | Docker Container (Ref) |
| --- | ---: | ---: | ---: |
| **10,000 Concurrent Envs Memory** | **150.3 MB (0.147 GB)** | 205.6 GB (projected) | 390.6 GB |
| **Memory per Env** | **15.39 KB (active) / 0.12 KB (idle)** | 21.05 MB | 40.0 MB |
| **Estimated Max Envs (16 GB Node)** | **1,090,307** | 778 | 409 |
| **Rollout Throughput (hot-pinned)** | **75,818.0 steps/s** | 11,506.5 steps/s | 350.0 steps/s |
| **Rollout Throughput (10k rotating swap)** | **103,768.5 steps/s** | OOM on 16 GB node | OOM on 16 GB node |
| **Snapshot + Fork Latency (p50 / p99)** | **0.77 / 1.35 us** | 118.0 / 185.2 us | 150,000 / 350,000 us |
| **GRPO Batch Fork (8,000 branches)** | **6.97 ms (0.871 us/branch)** | N/A | N/A |
| **Sparse Snapshot Wire (`SBSN` v1)** | **44.31 KB** (export `13.1 us` / import `14.0 us`) | N/A | N/A |
| **Verifier Latency (hot / cold p50)** | **7.00 / 7.00 us** | 88.01 us (IPC p50) | 1,200 us |
| **Code Mode JIT Cached Exec (p50 / p99)** | **1.0 / 2.0 us** (cold `0.3 ms`) | N/A | N/A |

## 2. MCTS / GRPO State Deduplication & ComplianceDFA Pruning

- **10,000-Env Spawn Time** (`.cwasm` mmap + CoW `Arc` template fork): **4.26 ms**
- **5-Turn Vectorized Rollout** (`50,000` stateful tool transitions): **0.482 s** (`p50 = 14.0 us`, `p99 = 98.0 us`)
- **O(1) BLAKE3 `state_hash()` Throughput**: **1,523,748 hashes/s** single / **2,320,979 hashes/s** cached batch / **182,388 hashes/s** cold binary batch (Turn-4 post-unfreeze dedup hit rate **`99.98%`** across 10,000 identical business states)
- **Hot-Worker Slot Affinity & Guest Fuel Efficiency**: **99.80%** hot slot hit rate across `8` slots; avg **`8,583`** Wasm instructions/step, **`3,673`** Wasm instructions/verify
- **ComplianceDFA Early Branch Pruning**: Pruned **300/800** non-compliant branches at Turn 1, saving **31.25%** of wasted environment transitions.

## 3. Methodology & Reproducibility

Re-run locally:

```bash
python benchmarks/run_benchmark.py
```

- Python baseline runs **first** in clean `spawn`ed worker processes (before SongBox allocates 10k envs) communicating JSON + per-step `pickle` checkpoint over `multiprocessing.Pipe`; physical `VmRSS` is read directly from `/proc/<pid>/status`.
- SongBox pool runs in-process with `max_memory_bytes = 2 MiB`, `linear_memory_keep_resident = 256 KiB`, `num_workers = 8`, and zero-`madvise` userspace dirty-watermark reset. Both hot-pinned throughput (matching Python's hot worker count) and full 10,000-env rotating swap throughput are reported transparently.
- Docker numbers are standard reference figures for one-container-per-env deployments (~40 MB RSS/container, ~150 ms CRIU checkpoint/restore).
