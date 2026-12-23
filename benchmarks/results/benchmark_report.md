# SongBox Benchmark Report

- **Timestamp**: `2026-12-23T09:13:05Z`
- **Host**: `Linux-5.14.0-704.el9.x86_64-x86_64-with-glibc2.34` (2 vCPU, Python `3.12.16`)
- **Guest Artifact**: `finrisk_env.wasm` (**112.27 KB**) -> AOT `.cwasm` (**638.36 KB**), `11` exported mutable globals captured in every `TripletSnapshot`

![SongBox Comparison Overview](comparison_overview.svg)

## 1. Core Metrics Summary

| Metric | SongBox (Measured) | Python MP + Pickle (Measured, 16 spawned procs) | Docker Container (Ref) |
| --- | ---: | ---: | ---: |
| **10,000 Concurrent Envs Memory** | **155.7 MB (0.152 GB)** | 207.5 GB (projected) | 390.6 GB |
| **Memory per Env** | **15.94 KB (active) / 0.22 KB (idle)** | 21.25 MB | 40.0 MB |
| **Estimated Max Envs (16 GB Node)** | **1,052,232** | 770 | 409 |
| **Rollout Throughput (hot-pinned)** | **168,427.3 steps/s** | 11,132.1 steps/s | 350.0 steps/s |
| **Rollout Throughput (10k rotating swap)** | **160,069.5 steps/s** | OOM on 16 GB node | OOM on 16 GB node |
| **Snapshot + Fork Latency (p50 / p99)** | **1.07 / 1.53 us** | 94.8 / 244.1 us | 150,000 / 350,000 us |
| **GRPO Batch Fork (8,000 branches)** | **8.60 ms (1.074 us/branch)** | N/A | N/A |
| **Sparse Snapshot Wire (`SBSN` v1)** | **44.33 KB** (export `16.3 us` / import `18.9 us`) | N/A | N/A |
| **Verifier Latency (hot / cold p50)** | **4.00 / 8.00 us** | 43.13 us (IPC p50) | 1,200 us |
| **Code Mode JIT Cached Exec (p50 / p99)** | **1.0 / 1.0 us** (cold `202.4 ms`) | N/A | N/A |

## 2. MCTS / GRPO State Deduplication & ComplianceDFA Pruning

- **10,000-Env Spawn Time** (`.cwasm` mmap + CoW `Arc` template fork): **7.11 ms**
- **5-Turn Vectorized Rollout** (`50,000` stateful tool transitions): **0.312 s** (`p50 = 10.0 us`, `p99 = 36.0 us`)
- **O(1) BLAKE3 `state_hash()` Throughput**: **1,065,040 hashes/s** single / **1,905,988 hashes/s** cached batch / **241,577 hashes/s** cold binary batch (Turn-4 post-unfreeze dedup hit rate **`99.98%`** across 10,000 identical business states)
- **Hot-Worker Slot Affinity & Guest Fuel Efficiency**: **99.80%** hot slot hit rate across `8` slots; avg **`6,662`** Wasm instructions/step, **`3,673`** Wasm instructions/verify
- **ComplianceDFA Early Branch Pruning**: Pruned **300/800** non-compliant branches at Turn 1, saving **31.25%** of wasted environment transitions.

## 3. Methodology & Reproducibility

Re-run locally:

```bash
python benchmarks/run_benchmark.py
```

- Python baseline runs **first** in clean `spawn`ed worker processes (before SongBox allocates 10k envs) communicating JSON + per-step `pickle` checkpoint over `multiprocessing.Pipe`; physical `VmRSS` is read directly from `/proc/<pid>/status`.
- SongBox pool runs in-process with `max_memory_bytes = 2 MiB`, `linear_memory_keep_resident = 256 KiB`, `num_workers = 8`, and zero-`madvise` userspace dirty-watermark reset. Both hot-pinned throughput (matching Python's hot worker count) and full 10,000-env rotating swap throughput are reported transparently.
- Docker numbers are standard reference figures for one-container-per-env deployments (~40 MB RSS/container, ~150 ms CRIU checkpoint/restore).
