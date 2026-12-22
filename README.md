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
- **Drop-in SDK integration**: RL and platform teams keep their existing Python (veRL, OpenRLHF, Gymnasium) or Go stack and drive precompiled `.wasm` environments directly (ships with [artifacts/finrisk_env.wasm](./artifacts/finrisk_env.wasm), **102.17 KB** after `wasm-opt -O3`).

## 4-Layer Architecture

```mermaid
flowchart TB
    subgraph L1["Layer 1: Host SDKs & Protocol Bridges (Python / Go)"]
        PY["Python SDK (PEP 561 Typed)<br/>SandboxPool · GRPOGroupRunner · VectorSandboxEnv · CodeMode · MCP"]
        GO["Go SDK (CGO, Full Parity)<br/>Pool · SkillDir · CodeModeEngine · ForkN · EvaluateBatch · Export/ImportSnapshot"]
    end

    subgraph L2["Layer 2: Runtime Control Kernel (crates/songbox-core)"]
        AOT["AotCacheManager<br/>Auto-Export Mutable Globals + .cwasm mmap"]
        POOL["Lock-Free HotWorker Pool<br/>64-Shard Table · 3-Tier Slot Affinity · 1-Call MMIO · Readonly Repin"]
        SNAP["TripletSnapshot Engine<br/>Option&lt;Arc&gt; Zero-Atomic CoW · First-Diff Skip · SBSN v1 Sparse Wire"]
        BUS["Deterministic Virtual Host Bus<br/>Logical Clock · ChaCha8Rng · CoWMemFS · Semantic HTTP Stubs · Outbox"]
        GUARD["Fuses & Observability<br/>Fuel · 1ms Epoch · StoreLimits · VecDeque Ring / OpenTelemetry"]
        CM["CodeMode / MCP Bridge<br/>SKILL.md→Policy/.mbti · Distiller · Warm JIT Slot Pool + Disk Cache"]
    end

    subgraph L3["Layer 3: Cross-Language ABI Layer"]
        FFI["crates/songbox-ffi (C-ABI / songbox.h)<br/>crates/songbox-py (PyO3 abi3-py39, GIL-free)"]
        MMIO["Core Wasm 64 KiB MMIO Protocol<br/>guest_alloc / init / step / verify / canonical_state"]
    end

    subgraph L4["Layer 4: MoonBit Guest SDK & Environments (moonbit/)"]
        SDK["src/sdk & src/host_bus<br/>#borrow memory.copy · Direct MMIO Writers · ComplianceDFA · Verifier"]
        ENV["src/finrisk_core & src/finrisk_env<br/>tau-bench-style FinRisk Env · Zero-Alloc Parser · Zero-Heap Verifier & SBFK v1"]
        WS["codemode-workspace<br/>Warm Incremental Check & wasm-opt JIT Promotion Workspace"]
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

1. **High-Density Zero-Heap Execution Kernel**: Compiles environments to `.cwasm` (`571.82 KB`, mmap-shared read-only code pages) and converges Wasmtime's default 4 GiB 64-bit virtual memory reservation to `2 MiB`. Combines a **64-shard** `envs` table, **16-shard** `snapshots` table, **3-tier deterministic slot affinity** (**99.80%** hit rate across 8 slots), inline `len() == 1` fast-paths for `step_batch` / `evaluate_batch` / `reset_batch`, PyO3 `PyString::to_cow()` pointer deduplication, **1-call static MMIO**, and MoonBit **`#borrow` `memory.copy` + zero-heap direct linear-memory `parse_action_mem` / `step_to_mem` / `verify_to_mem` / `write_canonical_to_mem`** + `%string.unsafe_from_uint16_fixedarray` — cutting `guest_verify` Fuel **56.8×** (from `208,573` → **`3,673`** instructions!) and `guest_step` to **`19,433`** instructions.
2. **Microsecond Zero-Atomic CoW & Sparse Portable Snapshots**: Locks MoonBit `--target wasm` (compile-time Perceus RC, linear memory, zero background GC pauses). Captures `(Linear Memory, Mutable Globals, HostCtx)` atomically; stores all-zero 4 KiB / 64 KiB blocks as `None` (eliminating cross-core atomic refcount contention) and short-circuits unchanged `SmallCowChunks` with **zero `Vec`/`Box` allocations** on first-diff scan. `guest_canonical_state()` streams binary `SBFK` v1 straight to `OUT_BUF_BASE` (`milestones` kept pre-sorted; `OnceLock` cached **1.52M hashes/s** single / **2.16M hashes/s** batch / **187.8k/s** cold binary). Exports/imports BLAKE3-verified sparse **`SBSN` v1** blobs (`44.31 KB`, `13.06 µs` export / `14.25 µs` import) including exact `ChaCha8Rng` `(seed, stream, word_pos)` continuation across nodes.
3. **Deterministic Virtual Bus & Repinned Co-located Verifier**: Zero ambient guest authority—logical clock, `ChaCha8Rng`, `CoWMemFS` ($O(1)$ quota tracking), semantic HTTP stubs (dropping ephemeral keys like `request_id`/`trace_id`/`nonce`), and transactional Outbox (truncated on non-zero status). `ComplianceDFA` lives in the same linear memory so forks clone compliance state and short-circuit violations immediately. `evaluate()` and `state_hash()` use `repin_after_readonly()` to preserve hot worker pinning (**`4.0 µs` hot / `7.0 µs` cold `p50`**), and `EvalOutcome` exposes native `score` / `hard_gate_passed` fields (zero GIL `json.loads` in RL reward loops!).
4. **Code Mode Self-Healing, `wasm-opt` & Warm Pooled Persistent JIT Cache**: Converts JSON Schema or `SKILL.md` directly to compact `.mbti` contracts; runs warm `moon check --target wasm --output-json` with Levenshtein symbol repair, type-mismatch, non-exhaustive `match`, and checked-error hints; snapshots before execution for atomic rollback; optimizes compiled scripts with best-effort `wasm-opt --all-features -O3`; persists `<cache_dir>/skills/<hash>.wasm` across restarts (no `moon` CLI needed on inference nodes); and reuses up to 16 warm pooled `WarmJitSlot` instances (**`1.0 µs` `p50` / `2.0 µs` `p99`**!).
5. **Full Python & Go 4-Layer Parity, Least-Privilege `SKILL.md` & RL Adapters**: Fuel + 1 ms Epoch + `StoreLimits` hard fuses; `VecDeque` $O(1)$ trajectory ring + OpenTelemetry; `SkillDir` least-privilege auto-binding and full MCP 2024-11-05 (`initialize`, `ping`, `notifications/*`, `tools/list`, `tools/call`, batch arrays) in **both Python and Go SDKs** (including Go `CodeModeEngine`, `ExportOpenAITools`, `ExportSkillMBTI`, and `SchemaToMBTI`); Python ships `GRPOGroupRunner` (`rollout_batch_groups` + `cleanup_branches=True`) and `VectorSandboxEnv` (`autoreset=True`, fast terminal-action precheck).

## 10,000-Environment Benchmark (2 vCPU)

Full report & raw JSON: [benchmarks/results/benchmark_report.md](./benchmarks/results/benchmark_report.md) · [benchmarks/results/metrics.json](./benchmarks/results/metrics.json) (`.wasm` **102.17 KB** / `.cwasm` **571.82 KB**, `8` auto-exported mutable globals).

| Metric | SongBox (Measured, 2 vCPU, 8 slots) | Python MP + Pickle (16 `spawn` procs) | Docker Container (Ref) |
| --- | ---: | ---: | ---: |
| **10,000 Concurrent Envs Memory** | **152.7 MB (0.149 GB)** | 205.0 GB (projected) | 390.6 GB |
| **Memory per Env** | **15.64 KB (active) / 0.05 KB (idle)** | 20.99 MB / proc | 40.0 MB / container |
| **Est. Max Envs (16 GB Node)** | **1,072,876** | 780 | 409 |
| **10,000-Env Spawn Time** | **4.05 ms** | N/A | N/A |
| **5-Turn 50,000-Step Rollout** | **0.554 s (90,325.1 steps/s, p50 16 µs)** | OOM | OOM |
| **Hot-Pinned Throughput** | **96,828.2 steps/s (99.80% hit rate)** | 13,149.7 steps/s | 350 steps/s |
| **Single Snapshot + Fork (p50 / p99)** | **0.67 µs / 1.17 µs** | 116.74 µs / 186.62 µs | 150,000 / 350,000 µs |
| **GRPO Batch Fork (8,000 branches)** | **6.63 ms (0.828 µs/branch)** | N/A | N/A |
| **Sparse `SBSN` v1 Export / Import** | **44.31 KB (13.06 µs / 14.25 µs p50)** | N/A | N/A |
| **BLAKE3 `state_hash()` Throughput** | **1.52M/s single · 2.16M/s batch · 187.8k/s cold** | N/A | N/A |
| **ComplianceDFA Early Pruning** | **31.25% steps saved (300/800 pruned T1)** | N/A | N/A |
| **Co-located Verifier (hot / cold p50)** | **4.0 µs / 7.0 µs** (p99 `7 / 16 µs`) | 87.23 µs (IPC p50) | 1,200 µs |
| **Code Mode JIT Cached Exec (p50 / p99)** | **1.0 µs / 2.0 µs** (cold `165.8 ms`, disk reload `1.6 ms`) | N/A | N/A |

### Optimization Progression (Same 2 vCPU Host)

| Metric | Initial Baseline | Round 1–4 | Round 5–6 | **Current (Round 7)** | Total Gain |
| --- | ---: | ---: | ---: | ---: | ---: |
| 10k Active RSS | 1,316.2 MB | 151.4–157.8 MB | 155.0 MB | **152.7 MB (15.6 KB/env)** | **88.4% ↓ (8.6× denser)** |
| 10k Rotating Rollout | 5,723.6 steps/s | 51.7k–58.0k steps/s | 59,009.3 steps/s | **90,325.1 steps/s** | **15.8× faster** |
| Hot-Pinned Throughput | — | — | 47,708.3 steps/s | **96,828.2 steps/s** | **2.0× vs Round 6** |
| Guest Verify Fuel | ~208,573 | ~208,573 | 51,271 | **3,673** | **56.8× fewer instructions** |
| Verifier `p50` (hot / cold) | 144.0 / 167.0 µs | 38.0–44.0 / 39.0–62.0 µs | 11.0 / 14.0 µs | **4.0 / 7.0 µs** | **36.0× / 23.9× faster** |
| CodeMode JIT Cached `p50` | — | ~13 µs | 7.0 µs | **1.0 µs** | **7.0× vs Round 6** |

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

# Run all 4 test suites (MoonBit 8/8 + Rust 3/3 + Python 21/21 + Go 2/2 PASS)
make test

# Run standalone demos (768 batched GRPO trajectories finish in ~60 ms)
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
		SkillDir:          "./moonbit/guest-sdk/src/finrisk_env",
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
	fmt.Println("evaluated:", len(evals), "score[0]:", evals[0].Score, "sparse_bytes:", len(blob))
	_, _ = pool.RemoveEnvs(siblings)
	_, _ = pool.RemoveSnapshot(imported)

	// Full CodeMode parity from Go (warm static check + .cwasm JIT pool)
	cm, _ := songbox.NewCodeModeEngine(songbox.CodeModeConfig{
		WorkspaceDir: "./moonbit/codemode-workspace",
		CacheDir:     ".songbox_cache/cm",
		MoonBin:      "moon",
	})
	defer cm.Close()
	res, _ := cm.RunScriptJIT(`#export_name("skill_run")`+"\npub fn skill_run(x : Int32) -> Int32 { x + 42 }", 7, 2_000_000)
	fmt.Println("codemode ret:", res.ReturnValue, "exec_us:", res.ExecUs)
}
```

## License

Licensed under the [MIT License](./LICENSE).
