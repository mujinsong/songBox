# SongBox

**High-density, strongly typed AI Agent Wasm sandbox execution and RLVR evaluation harness built with MoonBit (`--target wasm` linear memory) + Rust / Wasmtime 29 (PyO3 & C-ABI).**

**English** | [简体中文](./README_zh-CN.md)

[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](./LICENSE)
[![CI](https://github.com/mujinsong/songBox/actions/workflows/ci.yml/badge.svg)](https://github.com/mujinsong/songBox/actions/workflows/ci.yml)
[![Guest](https://img.shields.io/badge/Guest-MoonBit%20Core%20Wasm-8b5cf6.svg)](./moonbit/guest-sdk)
[![Host](https://img.shields.io/badge/Host-Rust%20%2B%20Wasmtime%2029-f97316.svg)](./crates/songbox-core)
[![SDK](https://img.shields.io/badge/SDK-Python%20%7C%20Go-10b981.svg)](./sdk)

![SongBox 10,000 Concurrent Benchmark](./benchmarks/results/comparison_overview.svg)

---

## Why SongBox & Ecosystem Positioning

- **One-line definition**: An in-process pooled Wasm control plane, microsecond state-forking engine, and co-located verifier built for multi-turn tool RL (RLVR / GRPO / MCTS / TreeRL), self-healing Code Mode execution, and multi-tenant MCP plugin hosting.
- **Complements MoonBit's official CLI**: Official MoonBit tooling covers single-file `.mbtx` scripts, `mooncakes.io/skills`, and `moonx`. SongBox fills the production server & RL cluster layer—resident pooling, CoW state branching, deterministic virtual buses, and in-memory grading.
- **Clear boundary vs Docker / Firecracker**: SongBox intentionally does not target workloads needing a full Linux kernel, `fork()`, or heavy C/C++ toolchains (e.g., SWE-bench, OSWorld). It owns the high-density business-state simulation vacuum where containers are too heavy and dynamic Python is too fragile.
- **Drop-in SDK integration**: RL and platform teams keep their existing Python (veRL, OpenRLHF, Gymnasium) or Go stack and drive precompiled `.wasm` environments directly (ships with [artifacts/finrisk_env.wasm](./artifacts/finrisk_env.wasm), **111.84 KB** after `wasm-opt -O3`).

## 4-Layer Architecture

```mermaid
flowchart TB
    subgraph L1["Layer 1: Host SDKs & Protocol Bridges (Python / Go)"]
        PY["Python SDK (PEP 561 Typed)<br/>SandboxPool · GRPOGroupRunner · VectorSandboxEnv · CodeMode · MCP"]
        GO["Go SDK (CGO, Full Parity)<br/>Pool · ForkN · EvaluateBatch · RegisterHTTPStub · Export/ImportSnapshot"]
    end

    subgraph L2["Layer 2: Runtime Control Kernel (crates/songbox-core)"]
        AOT["AotCacheManager<br/>Auto-Export Mutable Globals + .cwasm mmap"]
        POOL["Lock-Free HotWorker Pool<br/>64-Shard Table · 3-Tier Slot Affinity · 1-Call MMIO · Readonly Repin"]
        SNAP["TripletSnapshot Engine<br/>Option&lt;Arc&gt; Zero-Atomic CoW · SBSN v1 Sparse Wire · Binary BLAKE3"]
        BUS["Deterministic Virtual Host Bus<br/>Logical Clock · ChaCha8Rng · CoWMemFS · Semantic HTTP Stubs · Outbox"]
        GUARD["Fuses & Observability<br/>Fuel · 1ms Epoch · StoreLimits · VecDeque Ring / OpenTelemetry"]
        CM["CodeMode / MCP Bridge<br/>SKILL.md→Policy/.mbti · Distiller · Persistent Disk JIT Cache"]
    end

    subgraph L3["Layer 3: Cross-Language ABI Layer"]
        FFI["crates/songbox-ffi (C-ABI / songbox.h)<br/>crates/songbox-py (PyO3 abi3-py39, GIL-free)"]
        MMIO["Core Wasm 64 KiB MMIO Protocol<br/>guest_alloc / init / step / verify / canonical_state"]
    end

    subgraph L4["Layer 4: MoonBit Guest SDK & Environments (moonbit/)"]
        SDK["src/sdk & src/host_bus<br/>Direct UTF-8 Writers · ComplianceDFA · Two-Layer Verifier"]
        ENV["src/finrisk_core & src/finrisk_env<br/>tau-bench-style FinRisk Env · Flat ASCII Parser · SBFK v1 Binary State"]
        WS["codemode-workspace<br/>Warm Incremental Check & JIT Promotion Workspace"]
    end

    PY --> FFI
    GO --> FFI
    FFI --> AOT & POOL & SNAP & BUS & GUARD & CM
    POOL --> MMIO
    MMIO --> SDK & ENV
    CM --> WS
```

Deep dive, MMIO register layout, and invariants: **[docs/ARCHITECTURE.md](./docs/ARCHITECTURE.md)**.

## Five Core Technical Breakthroughs

1. **High-Density Execution Kernel**: Compiles environments to `.cwasm` (`635.25 KB`, mmap-shared read-only code pages) and converges Wasmtime's default 4 GiB 64-bit virtual memory reservation to `2 MiB`. Combines a **64-shard** `envs` table, **16-shard** `snapshots` table, **3-tier deterministic slot affinity** (**99.80%** hit rate across 8 slots), zero-copy `Cow<'_, [u8]>` JSON ABI encoding, **1-call static MMIO fast-path** (skipping `guest_alloc`/`guest_free`), PyO3 `PyString::to_cow()` pointer deduplication, and MoonBit **4-byte `mem_load32`/`mem_store32` MMIO** + **direct UTF-8 streaming / flat ASCII action parsing** (cutting `guest_verify` Fuel by **4.1×** to `51,271` instructions and `guest_step` by **47%** to `52,862`).
2. **Microsecond Zero-Atomic CoW & Sparse Portable Snapshots**: Locks MoonBit `--target wasm` (compile-time Perceus RC, linear memory, zero background GC pauses). Captures `(Linear Memory, Mutable Globals, HostCtx)` atomically; stores all-zero 4 KiB / 64 KiB blocks as `None` (eliminating cross-core atomic refcount contention). `guest_canonical_state()` emits zero-AST binary `SBFK` v1 bytes (`OnceLock` cached **1.39M hashes/s** single / **2.19M hashes/s** batch). Exports/imports BLAKE3-verified sparse **`SBSN` v1** blobs (`44.33 KB`, `13.21 µs` export / `14.29 µs` import) including exact `ChaCha8Rng` `(seed, stream, word_pos)` continuation across machines.
3. **Deterministic Virtual Bus & Repinned Co-located Verifier**: Zero ambient guest authority—logical clock, `ChaCha8Rng`, `CoWMemFS` ($O(1)$ quota tracking), semantic HTTP stubs (dropping ephemeral keys like `request_id`/`trace_id`/`nonce`), and transactional Outbox (truncated on non-zero status). `ComplianceDFA` lives in the same linear memory so forks clone compliance state and short-circuit violations immediately. `evaluate()` and `state_hash()` use `repin_after_readonly()` to preserve hot worker pinning (**`11.0 µs` hot / `14.0 µs` cold `p50`**).
4. **Code Mode Self-Healing & Cross-Process Persistent JIT Cache**: Converts JSON Schema or `SKILL.md` directly to compact `.mbti` contracts; runs warm `moon check --target wasm --output-json` with Levenshtein symbol repair, type-mismatch, non-exhaustive `match`, and checked-error hints; snapshots before execution for atomic rollback; and persists verified `<cache_dir>/skills/<hash>.wasm` artifacts so new processes mmap `.cwasm` in microseconds **without invoking or installing the `moon` CLI**.
5. **Least-Privilege `SKILL.md` Enforcement, Full MCP 2024-11-05 & RL Adapters**: Fuel + 1 ms Epoch + `StoreLimits` hard fuses; `VecDeque` $O(1)$ trajectory ring + OpenTelemetry; `SandboxPool(..., skill_dir=...)` auto-enforces `SKILL.md` declared capabilities (`clock`, `rng`, `memfs`, `http_stub`, `outbox`); cached `Arc<SkillPackage>` handles `initialize`, `ping`, `notifications/*`, `tools/list`, `tools/call`, and JSON-RPC batch arrays; Python ships `GRPOGroupRunner` (`rollout_batch_groups` + `cleanup_branches=True`) and Gymnasium-compatible `VectorSandboxEnv` (`autoreset=True`).

## 10,000-Environment Benchmark (2 vCPU)

Full report & raw JSON: [benchmarks/results/benchmark_report.md](./benchmarks/results/benchmark_report.md) · [benchmarks/results/metrics.json](./benchmarks/results/metrics.json) (`.wasm` **111.84 KB** / `.cwasm` **635.25 KB**, `12` auto-exported mutable globals).

| Metric | SongBox (Measured, 2 vCPU, 8 slots) | Python MP + Pickle (16 `spawn` procs) | Docker Container (Ref) |
| --- | ---: | ---: | ---: |
| **10,000 Concurrent Envs Memory** | **155.0 MB (0.151 GB)** | 204.9 GB (projected) | 390.6 GB |
| **Memory per Env** | **15.87 KB (active) / 0.14 KB (idle)** | 20.99 MB / proc | 40.0 MB / container |
| **Est. Max Envs (16 GB Node)** | **1,057,218** | 780 | 409 |
| **10,000-Env Spawn Time** | **5.49 ms** | N/A | N/A |
| **5-Turn 50,000-Step Rollout** | **0.847 s (59,009.3 steps/s, p50 27 µs)** | OOM | OOM |
| **Hot-Pinned Throughput** | **47,708.3 steps/s (99.80% hit rate)** | 12,502.4 steps/s | 350 steps/s |
| **Single Snapshot + Fork (p50 / p99)** | **0.67 µs / 1.18 µs** | 116.39 µs / 151.07 µs | 150,000 / 350,000 µs |
| **GRPO Batch Fork (8,000 branches)** | **8.88 ms (1.11 µs/branch)** | N/A | N/A |
| **Sparse `SBSN` v1 Export / Import** | **44.33 KB (13.21 µs / 14.29 µs p50)** | N/A | N/A |
| **BLAKE3 `state_hash()` Throughput** | **1.39M/s single · 2.19M/s batch · 126.7k/s cold** | N/A | N/A |
| **ComplianceDFA Early Pruning** | **31.25% steps saved (300/800 pruned T1)** | N/A | N/A |
| **Co-located Verifier (hot / cold p50)** | **11.0 µs / 14.0 µs** (p99 `26 / 31 µs`) | 41.59 µs (IPC p50) | 1,200 µs |
| **Code Mode JIT Cached Exec (p50 / p99)** | **7.0 µs / 15.0 µs** (cold `152.7 ms`) | N/A | N/A |

### Optimization Progression (Same 2 vCPU Host)

| Metric | Initial Baseline | Round 1–4 | **Current (Round 5–6)** | Total Gain |
| --- | ---: | ---: | ---: | ---: |
| 10k Active RSS | 1,316.2 MB | 151.4–157.8 MB | **155.0 MB (15.9 KB/env)** | **88.2% ↓ (8.5× denser)** |
| 10k Rotating Rollout | 5,723.6 steps/s | 51.7k–58.0k steps/s | **59,009.3 steps/s** | **10.3× faster** |
| Hot-Slot Hit Rate (8 slots) | — | 0.6% (`25/4,000`) | **99.80%** | **166× higher hit rate** |
| Guest Verify Instructions (Fuel) | ~208,573 | ~208,573 | **51,271** | **4.1× fewer instructions** |
| Verifier `p50` (hot / cold) | 144.0 / 167.0 µs | 38.0–44.0 / 39.0–62.0 µs | **11.0 / 14.0 µs** | **11.9×–13.1× faster** |

## Repository Structure

```text
.
├── .github/workflows/ci.yml          # GitHub Actions CI (MoonBit, Rust, Python, Go)
├── artifacts/finrisk_env.wasm        # Precompiled wasm-opt -O3 FinRisk demo environment
├── benchmarks/                       # 10k benchmark harness, pure-Python SVG charts & reports
├── crates/
│   ├── songbox-core/                 # Rust + Wasmtime runtime kernel & integration tests
│   ├── songbox-ffi/                  # C-ABI shared library & include/songbox.h
│   └── songbox-py/                   # PyO3 (abi3-py39) native Python extension
├── docs/ARCHITECTURE.md              # Architecture whitepaper, MMIO ABI & invariants
├── examples/
│   ├── grpo_mcts_demo.py             # GRPO pruning + SBSN snapshot + VectorEnv + CodeMode demo
│   └── verl_grpo_pipeline.py         # Multi-epoch veRL/OpenRLHF-style batched GRPO pipeline
├── moonbit/
│   ├── guest-sdk/                    # Guest SDK, host_bus, finrisk_core & finrisk_env
│   └── codemode-workspace/           # Warm incremental check & JIT promotion workspace
├── sdk/
│   ├── python/                       # Python SDK (PEP 561 typed: py.typed, _native.pyi) & pytest
│   └── go/                           # Go CGO SDK with full parity & tests
├── activate_env.sh                   # Local isolated toolchain activator
├── Makefile                          # Build, wasm-opt, wheel, test & benchmark targets
├── README.md                         # English documentation (default)
├── README_zh-CN.md                   # Simplified Chinese documentation
└── LICENSE                           # MIT License
```

## Quick Start

### Prerequisites

- **MoonBit CLI** (`--target wasm`, `pkgtype(kind: "foreign_library")`)
- **Rust / Cargo** (stable)
- **Go 1.23+** (with CGO enabled)
- **Python 3.9+** (`pytest`, `build`, `wheel`)
- **Binaryen `wasm-opt`** (optional, for `-O3` optimization)

### Build, Test & Run

```bash
# Activate local isolated toolchains under .toolchains/ and .venv/ (if used)
source ./activate_env.sh

# Build MoonBit Wasm + Rust kernel + PEP 561 typed wheel (dist/songbox-0.1.0-py3-none-any.whl)
make wheel

# Run all 4 test suites (MoonBit 7/7 + Rust 3/3 + Python 21/21 + Go PASS)
make test

# Run standalone demos (768 batched GRPO trajectories finish in ~102 ms)
python examples/grpo_mcts_demo.py
python examples/verl_grpo_pipeline.py

# Reproduce the 10,000-environment benchmark & regenerate SVG/Markdown reports
make bench
```

## Code Examples

### 1. Python `SandboxPool`, Mega-Batch `GRPOGroupRunner`, `VectorSandboxEnv` & Portable Snapshots

```python
from songbox import GRPOGroupRunner, SandboxPool, VectorSandboxEnv

pool = SandboxPool("./artifacts/finrisk_env.wasm", cache_dir=".songbox_cache", num_workers=8)
runner = GRPOGroupRunner(pool, pruned_reward=-1.0)

# Step 32 prompts x 8 branches (256 concurrent envs) in ONE step_batch per turn
# and automatically reclaim all handles for flat O(1) multi-epoch memory.
groups = runner.rollout_batch_groups(
    [{"scenario": "high_risk_aml" if i % 2 else "false_positive_refund"} for i in range(32)],
    group_size=8,
    policy_fn=lambda p_idx, b_idx, turn, last_out: ...,
    prefix_actions_fn=lambda p_idx, cfg: [{"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}}],
    max_turns=6,
    cleanup_branches=True,
)

# Gymnasium-style vectorized env with autoreset
vec = VectorSandboxEnv(pool, num_envs=16, max_turns=6, autoreset=True)
obs, info = vec.reset()
obs, rewards, terminated, truncated, info = vec.step([...])
vec.close()

# Distributed sparse SBSN v1 snapshot export/import across workers/nodes
[env_id] = pool.create_envs(1, base_seed=42)
snap = pool.snapshot(env_id)
blob = pool.export_snapshot(snap)  # ~44 KB BLAKE3-protected sparse blob
snap2 = pool.import_snapshot(blob)
```

### 2. Python `CodeModeEngine`: Contract Compression, Self-Healing & Persistent JIT Cache

```python
from songbox import CodeModeEngine

# Persists verified <cache_dir>/skills/<hash>.wasm + .cwasm across process restarts;
# inference nodes do not even need the `moon` compiler once promoted.
cm = CodeModeEngine("./moonbit/codemode-workspace", cache_dir=".songbox_cache/cm", moon_bin="moon")
exec1 = cm.run_script_jit('''
#export_name("skill_run")
pub fn skill_run(seed : Int32) -> Int32 {
  match @tools.get_account("ACC-1001") {
    Some(acc) => acc.balance_cents.to_int() + seed
    None => -1
  }
}
''', param=7)
print(exec1.cache_hit, exec1.exec_us, exec1.return_value)
```

### 3. Least-Privilege `SKILL.md` Sandbox & MCP 2024-11-05 Server

```python
from songbox import McpSandboxServer, SandboxPool, SkillPackage

skill_dir = "./moonbit/guest-sdk/src/finrisk_env"
pkg = SkillPackage.from_dir(skill_dir)
print("mbti compression:", round(pkg.to_mbti("songbox/finrisk")["compression_ratio"], 2))

# Auto-derives least-privilege CapabilityPolicy strictly from SKILL.md frontmatter
pool = SandboxPool("./artifacts/finrisk_env.wasm", skill_dir=skill_dir, num_workers=4)
[env_id] = pool.create_envs(1, base_seed=77)
server = McpSandboxServer(pool, skill_dir, env_id, fuel_budget=500_000)

print(server.handle_request({"jsonrpc": "2.0", "id": 1, "method": "ping"}))
print(server.handle_request([
    {"jsonrpc": "2.0", "id": 2, "method": "initialize"},
    {"jsonrpc": "2.0", "method": "notifications/initialized"},
    {"jsonrpc": "2.0", "id": 3, "method": "tools/list"},
]))
```

### 4. Go SDK (CGO, Full Feature Parity)

```go
package main

import (
	"fmt"
	songbox "github.com/songbox/songbox-go"
)

func main() {
	pool, err := songbox.NewPool(songbox.PoolConfig{
		WasmPath:          "./artifacts/finrisk_env.wasm",
		CacheDir:          ".songbox_cache",
		NumWorkers:        4,
		DefaultFuelBudget: 2_000_000,
	})
	if err != nil {
		panic(err)
	}
	defer pool.Close()

	_ = pool.RegisterHTTPStub("/risk/detail", `{"tier":"gold","account_id":"ACC-1001"}`, `{"flag":"low"}`)
	envs, _ := pool.CreateEnvs(2, 42, "{}")
	snap, _ := pool.Snapshot(envs[0])
	blob, _ := pool.ExportSnapshot(snap)
	imported, _ := pool.ImportSnapshot(blob)
	siblings, _ := pool.ForkN(imported, 4, nil)
	evals, _ := pool.EvaluateBatch(siblings)
	fmt.Println("evaluated:", len(evals), "sparse_bytes:", len(blob))
	_, _ = pool.RemoveEnvs(siblings)
	_, _ = pool.RemoveSnapshot(imported)
}
```

## License

Licensed under the [MIT License](./LICENSE).
