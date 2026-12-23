# SongBox Benchmark Report

- **Timestamp**: `2026-12-23T08:25:24Z`
- **Host**: `Linux-5.14.0-704.el9.x86_64-x86_64-with-glibc2.34` (2 vCPU, Python `3.12.16`)
- **Guest Artifact**: `finrisk_env.wasm` (**111.83 KB**) -> AOT `.cwasm` (**638.07 KB**), `11` exported mutable globals captured in every `TripletSnapshot`

![SongBox Comparison Overview](comparison_overview.svg)

## 1. Core Metrics Summary

| Metric | SongBox (Measured) | Python MP + Pickle (Measured, 16 spawned procs) | Docker Container (Ref) |
| --- | ---: | ---: | ---: |
| **10,000 Concurrent Envs Memory** | **155.5 MB (0.152 GB)** | 207.6 GB (projected) | 390.6 GB |
| **Memory per Env** | **15.92 KB (active) / 0.20 KB (idle)** | 21.26 MB | 40.0 MB |
| **Estimated Max Envs (16 GB Node)** | **1,053,845** | 770 | 409 |
| **Rollout Throughput (hot-pinned)** | **172,556.7 steps/s** | 14,246.5 steps/s | 350.0 steps/s |
| **Rollout Throughput (10k rotating swap)** | **123,133.4 steps/s** | OOM on 16 GB node | OOM on 16 GB node |
| **Snapshot + Fork Latency (p50 / p99)** | **0.69 / 1.30 us** | 126.7 / 205.6 us | 150,000 / 350,000 us |
| **GRPO Batch Fork (8,000 branches)** | **8.29 ms (1.036 us/branch)** | N/A | N/A |
| **Sparse Snapshot Wire (`SBSN` v1)** | **44.33 KB** (export `13.1 us` / import `14.6 us`) | N/A | N/A |
| **Verifier Latency (hot / cold p50)** | **4.00 / 7.00 us** | 71.14 us (IPC p50) | 1,200 us |
| **Code Mode JIT Cached Exec (p50 / p99)** | **1.0 / 2.0 us** (cold `16.4 ms`) | N/A | N/A |

## 2. MCTS / GRPO State Deduplication & ComplianceDFA Pruning

- **10,000-Env Spawn Time** (`.cwasm` mmap + CoW `Arc` template fork): **7.04 ms**
- **5-Turn Vectorized Rollout** (`50,000` stateful tool transitions): **0.406 s** (`p50 = 13.0 us`, `p99 = 50.0 us`)
- **O(1) BLAKE3 `state_hash()` Throughput**: **1,491,247 hashes/s** single / **2,182,923 hashes/s** cached batch / **220,580 hashes/s** cold binary batch (Turn-4 post-unfreeze dedup hit rate **`99.98%`** across 10,000 identical business states)
- **Hot-Worker Slot Affinity & Guest Fuel Efficiency**: **99.80%** hot slot hit rate across `8` slots; avg **`6,568`** Wasm instructions/step, **`3,673`** Wasm instructions/verify
- **ComplianceDFA Early Branch Pruning**: Pruned **300/800** non-compliant branches at Turn 1, saving **31.25%** of wasted environment transitions.

## 3. Methodology & Reproducibility

Re-run locally:

```bash
python benchmarks/run_benchmark.py
```

- Python baseline runs **first** in clean `spawn`ed worker processes (before SongBox allocates 10k envs) communicating JSON + per-step `pickle` checkpoint over `multiprocessing.Pipe`; physical `VmRSS` is read directly from `/proc/<pid>/status`.
- SongBox pool runs in-process with `max_memory_bytes = 2 MiB`, `linear_memory_keep_resident = 256 KiB`, `num_workers = 8`, and zero-`madvise` userspace dirty-watermark reset. Both hot-pinned throughput (matching Python's hot worker count) and full 10,000-env rotating swap throughput are reported transparently.
- Docker numbers are standard reference figures for one-container-per-env deployments (~40 MB RSS/container, ~150 ms CRIU checkpoint/restore).
