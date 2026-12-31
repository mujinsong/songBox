# SongBox

**Forkable Wasm business-workflow evaluation & RLVR environment engine for tool-using AI agents — built with MoonBit (`--target wasm` linear memory) + Rust / Wasmtime 29 (PyO3 `cp39-abi3` & C-ABI).**

**English** | [简体中文](./README_zh-CN.md)

[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](./LICENSE)
[![CI](https://github.com/mujinsong/songBox/actions/workflows/ci.yml/badge.svg)](https://github.com/mujinsong/songBox/actions/workflows/ci.yml)
[![Guest](https://img.shields.io/badge/Guest-MoonBit%20Core%20Wasm-8b5cf6.svg)](./moonbit/guest-sdk)
[![Host](https://img.shields.io/badge/Host-Rust%20%2B%20Wasmtime%2029-f97316.svg)](./crates/songbox-core)
[![SDK](https://img.shields.io/badge/SDK-Python%20%7C%20Go-10b981.svg)](./sdk)

![SongBox 10,000 Concurrent Benchmark](./benchmarks/results/comparison_overview.svg)

---

## Why SongBox & Ecosystem Positioning

- **One-line definition**: A **forkable Wasm business-workflow environment engine** for teams maintaining multi-turn customer support, order, refund, and ticketing agents — first **automated regression evaluation**, then **post-snapshot branch decision comparison**, then **RLVR training rollouts**.
- **Three core questions it answers after every prompt/model/permission change**:
  1. Which previously passing tasks now fail?
  2. At which step did the first erroneous action occur, and what business consequence did it cause?
  3. If we keep the business state prior to the mistake, can a different decision fix the ledger and score?
- **Clear boundary vs coding sandboxes (Docker / Firecracker)**: SongBox intentionally does **not** target full Linux kernels, `fork()`, general software-engineering repos (e.g., SWE-bench, OSWorld), or self-hosted training clusters. It owns deterministic multi-turn business state machines, in-memory compliance/anti-hallucination/collateral-damage grading, and controlled tool-orchestration scripting (`CodeMode`).
- **Out-of-the-box Python wheel (zero toolchains / zero model keys)**: Bundles [artifacts/finrisk_env.wasm](./artifacts/finrisk_env.wasm) (**129.15 KB**, `wasm-opt -O3`) + `SKILL.md` + [examples/ecommerce_refund_env.yaml](./examples/ecommerce_refund_env.yaml) inside a proper platform-tagged **`cp39-abi3` wheel** (`Linux x86_64`, CPython `>= 3.9`, verified on Python `3.12`).

## Out-of-the-Box Quickstart (Clean Wheel, No Rust / MoonBit / API Key)

```bash
# 1. Install the locally built platform-tagged abi3 wheel in a clean virtualenv
python -m venv /tmp/sb_venv
/tmp/sb_venv/bin/python -m pip install --no-deps /absolute/path/to/dist/songbox-0.1.0-cp39-abi3-linux_x86_64.whl

# 2. Run outside the source tree — zero toolchains, zero network, zero model keys
mkdir -p /tmp/sb_outside && cd /tmp/sb_outside
/tmp/sb_venv/bin/python -m songbox eval --env finrisk --policy scripted --seed 42 --out ./runs/demo

# 3. Inspect failed business cases & post-KYC Branch A/B/C ledger diffs (secrets redacted by default)
/tmp/sb_venv/bin/python -m songbox replay --run ./runs/demo --failed

# (When MoonBit CLI `moon` is installed) Run the 6-case e-commerce refund suite + cross-order R2 fork diff
/tmp/sb_venv/bin/python -m songbox eval --env ecommerce --policy scripted --seed 42 --out ./runs/ecom

# Run declarative eval_cases / fork_experiment against any custom YAML/JSON/Wasm environment
/tmp/sb_venv/bin/python -m songbox eval --env ./my_env.yaml --cases ./my_cases.yaml --policy scripted --seed 42 --out ./runs/custom
```

- **Replay modes (clearly separated)**:
  - `python -m songbox replay` is **view-only** over saved redacted records (does not re-execute Wasm tools or re-call LLMs).
  - **Deterministic Wasm tool re-execution** requires unredacted arguments + the original seed (e.g., Branch C with `branch_seed_offset=None` reproduces Branch A's exact OTP sequence, ledger, outbox, and BLAKE3 `state_hash`).
  - **Live LLM re-invocation** is not bundled in offline v0.1 and requires a configured model endpoint.
- **Separate evaluation reporting**: The 5 FinRisk **self-check cases** (`5/5` matched, `2/5` business passed) are diagnostic checks validating the evaluator — NOT a model success rate. **Conditional fork branches** share a post-KYC parent snapshot and are reported separately from **independent from-scratch runs**. External LLM chat history and real-world side effects are NOT rolled back by Wasm snapshots.
- **Custom YAML / Python envs**: Compiling new specs or uncached Code Mode scripts requires the MoonBit CLI (`moon`); missing-toolchain errors print the missing component and install command. Built-in precompiled `.wasm` environments require no compiler.

Full v0.1 handover note & captured Branch B -> Branch A ledger diff: **[docs/DELIVERY_V0_1.md](./docs/DELIVERY_V0_1.md)**.

## 4-Layer Architecture

```mermaid
flowchart TB
    subgraph L1["Layer 1: Host SDKs & Protocol Bridges (Python / Go)"]
        PY["Python SDK (PEP 561 Typed)<br/>SandboxPool · GRPOGroupRunner · VectorSandboxEnv · CodeMode · MCP"]
        GO["Go SDK (CGO, Full Parity)<br/>Pool · MemFS/Outbox/Traj · CodeModeEngine · ForkN · EvaluateBatch · SBSN"]
    end

    subgraph L2["Layer 2: Runtime Control Kernel (crates/songbox-core)"]
        AOT["AotCacheManager<br/>Auto-Export Mutable Globals + can_fast_reset + .cwasm mmap"]
        POOL["Cache-Line-Aligned HotWorker Pool<br/>64-Shard · Fast Pristine Reset · Chunk-Sticky · PAR_STEP=16"]
        SNAP["TripletSnapshot Engine<br/>Stamped CowChunk · Arc::get_mut Reuse · HostCtx::sync_from · SBSN v1"]
        BUS["Deterministic Virtual Host Bus<br/>Logical Clock · ChaCha8Rng · CoWMemFS · Arc&lt;str&gt; HTTP Stubs · Outbox"]
        GUARD["Fuses & Observability<br/>Fuel · 1ms Epoch · StoreLimits · Det Batch Trajectories / OTel"]
        CM["CodeMode / MCP Bridge<br/>SKILL.md→Policy/.mbti · Distiller · Warm JIT Slot Pool + Disk Cache"]
    end

    subgraph L3["Layer 3: Cross-Language ABI Layer"]
        FFI["crates/songbox-ffi (C-ABI / songbox.h)<br/>crates/songbox-py (PyO3 abi3-py39, Arena & Broadcast Batch)"]
        MMIO["Core Wasm 64 KiB MMIO Protocol<br/>guest_alloc / init / step / verify / canonical_state"]
    end

    subgraph L4["Layer 4: MoonBit Guest SDK & Environments (moonbit/)"]
        SDK["src/sdk & src/host_bus<br/>@sdk.json_* · >32KB Pinned Overflow + mem_fill · ComplianceDFA"]
        ENV["src/finrisk_core & src/finrisk_env<br/>FinRisk Env · Singleton live_fx · Zero-Heap Outbox & Verifier · SBFK v1"]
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

1. **High-Density Zero-Heap Execution Kernel**: Compiles environments to `.cwasm` (`745.61 KB`, mmap-shared read-only code pages) and converges Wasmtime's default 4 GiB 64-bit virtual memory reservation to `2 MiB`. Uses **64-byte cache-line-aligned `AlignedWorkerSlot`**, **64-shard** `envs` / **16-shard** `snapshots`, **3-tier deterministic slot affinity** (**99.80%** hit rate), **fast userspace pristine reset** (`AotArtifactInfo::can_fast_reset` shares CoW pristine chunks and shrinks inflated memory back to 128 KiB), tuned **`PAR_STEP_THRESHOLD = (threads * 8).max(16)`** (**`145,483.8 steps/s`** hot-pinned; **`111,086.0 steps/s`** 10k rotating), **Chunk-Sticky worker leasing** (`> 2 * num_workers`), **`HostCtx::sync_from`**, borrowed-`&str` host bus reads with early capability guards + bounded **raw-request HTTP stub memo cache** (zero-alloc on hit, policy-enforced), pre-encoded **`step_batch_same_action` / `StepBatchSameAction`** zero-allocation broadcast across Rust/PyO3/C-ABI/Go, and MoonBit **`@sdk.json_*` scanners + 4-byte SWAR ASCII `json_scan_quoted_end_mem` / `json_skip_ws_mem` / `json_trim_ws_end_mem` / `scan_json_utf8_escapes_mem` / `write_json_escaped_utf8_mem` + `> 8 KiB` `host_bus` heap fallbacks + `<= 256 KiB` dynamic pinned input `abi_alloc` + `> 32 KiB` zero-copy pinned step/error overflow (`escalate_to_compliance`, `submit_resolution`, quote-expanded stubs, compact errors, zero-copy unknown-action framing) with bulk `mem_fill` cleanup + singleton `live_fx`** — cutting `guest_step` Fuel to **`7,336`** (**13.6×+** below baseline), `guest_verify` Fuel **55.1×** (from `208,573` → **`3,788`**), keeping 30 KiB whitespace-padded JSON payloads at `128 KiB`, 40 KiB unknown-action Fuel **10.2×** (`12.82M` → **`1.25M`** unoptimized), and 40 KiB non-JSON stub Fuel from `> 10M` → **`787K`** (`wasm-opt -O3`, `262 KiB` mem)!
2. **Microsecond ABA-Free Stamped CoW & In-Place Unshared Reuse**: Locks MoonBit `--target wasm` (compile-time Perceus RC, linear memory, zero background GC pauses). Wraps 4 KiB / 64 KiB blocks in monotonic 64-bit stamped **`CowChunk<N>`** (immune to allocator ABA); all-zero blocks stay `None`. When an env is unshared (`Arc::strong_count == 1`), `update_or_capture_clean_triplet()` (for **both** `SmallCowChunks` and `LargeCowPages`!) and `write_memfs`/`drain_outbox` mutate **in place via `Arc::get_mut`**, preserving hot worker pinning (`sync_pinned_host_ctx`) and skipping redundant `memcmp` on unshared chunks during `refresh_clean_stamps`. Zero-allocation in-place `try_hash_canonical_guest_state` streams binary `SBFK` v1 straight into BLAKE3 (**1.31M hashes/s** single / **1.92M hashes/s** cached batch / **120.7k/s** cold binary). Exports/imports BLAKE3-verified sparse **`SBSN` v1** blobs (`44.39 KB`, `13.00 µs` export / `15.37 µs` import).
3. **Deterministic Virtual Bus & Stamp-Preserving Co-located Verifier**: Zero ambient guest authority—logical clock, `ChaCha8Rng`, `CoWMemFS` ($O(1)$ quota tracking), semantic HTTP stubs (dropping ephemeral keys like `request_id`/`trace_id`/`nonce`), and transactional Outbox (truncated on non-zero status). Strict `preserve_number_repr=true` JSON/MessagePack decoding rejects float tokens for `Int64` fields, promotes 1-byte MessagePack positive fixints to `uint8` (`0xcc`), and handles 1-byte ASCII digits identically across both codecs. `ComplianceDFA` lives in the same linear memory so forks clone compliance state and short-circuit violations immediately. `evaluate()` and `state_hash()` use `repin_after_readonly()` to preserve hot worker pinning (**`10.0 µs` hot / `15.0 µs` cold `p50`**), while rotating chunk-sticky misses preserve clean chunk stamps and aggregate exact telemetry counts via `record_worker_hits_misses` / `record_verifies`. `EvalOutcome` exposes native `score` / `hard_gate_passed` fields (zero GIL `json.loads` in RL reward loops).
4. **Code Mode Self-Healing, `wasm-opt` & Hardened Warm JIT Cache**: Converts JSON Schema (including OpenAI Strict nullable unions `["string", "null"]` and `anyOf`/`oneOf` → `String?`) or `SKILL.md` (single/double quote-aware `split_top_level_commas`) to compact `.mbti` contracts; auto-discovers workspace `pub fn`/`Type::method`/`struct` (single- and multi-line `mut`/`pub mut` fields)/`enum` (including variant constructors and qualified `Type::Variant` errors)/`pub const`/`pub let`/`pub typealias` symbols for Levenshtein repair; collapses multiline diagnostics to single-line `compact_prompt`; snapshots before execution for atomic rollback; hardens compiler subprocesses with `max_script_bytes` (default `128 KiB`), `env_clear()` secret scrubbing, bounded stdout/stderr pipes, symlink refusal, and process-group `SIGKILL` `compile_timeout_ms` (default `15 s`); optimizes compiled scripts with best-effort `wasm-opt --all-features -O3`; persists `<cache_dir>/skills/<hash>.wasm` across restarts (`0o700` dirs, `0o600` `O_EXCL` atomic writes, symlink rejection); and reuses up to 16 `can_fast_reset`-guarded `WarmJitSlot` instances with trimmed dirty-only restore (**`1.0 µs` `p50` / `1.0 µs` `p99`**).
5. **Full Python & Go 4-Layer Parity, Declarative YAML/Python Builder, Least-Privilege `SKILL.md`, RL Adapters & Harbor `ATIF-v1.6` Export**: Fuel + 1 ms Epoch + `StoreLimits` hard fuses (with MMIO-first reads and fuel/epoch/trap-hardened dynamic input & overflow `fn_free`, plus pre-commit eager hash validation in `reset_one`); **zero-external-dependency declarative YAML/JSON & fluent Python `EnvBuilder` → native MoonBit `.wasm` + `SKILL.md`** (`python -m songbox.builder build ...`, `EnvBuilder.from_yaml()` full AST chaining, flush block sequences & `|+`/`>+` chomping, `#`-safe block scalars, static + runtime `enum_values` checks, post-bind row `compliance_gates`, `$memfs.<path>` read operand & `$clock_ms` in init/verify, structured JSON embedding for `http_stub` `response_key`, symlink-safe atomic temp-file output/cache writes, warm incremental `warm_ws` build cache, zero-heap direct-MMIO `write_canonical_to_mem`, `can_fast_reset == true`, 3-gate co-located verifier, `ComplianceDFA` early pruning, `SBFK` hashing, and Go `BuildEnvWasm` / `ParseYAMLToJSON` / `RenderEnvSources`); `VecDeque` $O(1)$ trajectory ring flushed in deterministic `[0..n]` batch order with zero-AST `extract_action_name` + cached OpenTelemetry tracer; zero-overhead CoW fork-aware **Harbor `ATIF-v1.6`** trajectory export ($O(1)$ `VecDeque` turns, shared `Arc<str>` init payloads, unwrapped nested `args`/`arguments` in `ToolCall.arguments`, parallel batch & bounded chunked parallel JSONL export, automatic stale `last_eval` invalidation on state mutation, strict `ConfigDict(extra="forbid")` compliance, `export_atif` / `export_atif_batch` / `save_atif` / `export_atif_jsonl`, `GRPOGroupRunner(..., record_atif=True)`, `VectorSandboxEnv(..., record_atif=True)` / `info["final_atif"]` with or without `autoreset` + `info["final_turns"]`, and Go `ExportATIF` / `ExportATIFBatch` / `SaveATIF` / `ExportATIFJSON` / `ExportATIFJSONL`); `SkillDir` least-privilege auto-binding (top-level frontmatter scoped, inline `#` comment stripping, YAML quote unescaping, quote-aware backtick tool schemas) and full MCP 2024-11-05 (`initialize`, `ping`, `notifications/*`, `$/` LSP notifications, unknown notification suppression, `tools/list`, `tools/call` with per-call `epoch_deadline_ms` & `meta.trap_kind`, batch arrays) in **both Python and Go SDKs** (Go checks all `json.Marshal` errors and includes `Step`, `StepWithOptions`, `StepBatchWithOptions`, `StepBatchSameActionWithOptions`, `HandleMCPRPCWithOptions`, `RunScriptJITWithOptions`, `Telemetry`, `Metrics`, `ExportTrajectoriesJSONL`, `MemoryHash`, `ReadMemFS`, `WriteMemFS`, `DrainOutbox`, `DrainTrajectories`, alongside `CodeModeEngine`, `ExportOpenAITools`, `ExportSkillMBTI`, and `SchemaToMBTI`); Python releases the GIL on `memory_hash`/`write_memfs`/`drain_outbox`, widens PEP 561 buffer hints (`bytes | bytearray | memoryview`), bounds `step_batch` iterators at `len(env_ids)` and rejects short generators to prevent infinite-generator OOMs or silent truncation, rejects bare `str`/`dict`/`bytes` in `GRPOGroupRunner` and `VectorSandboxEnv`, and preserves per-env `configs` across `VectorSandboxEnv(..., autoreset=True)`.

## 10,000-Environment Benchmark (2 vCPU)

Full report & raw JSON: [benchmarks/results/benchmark_report.md](./benchmarks/results/benchmark_report.md) · [benchmarks/results/metrics.json](./benchmarks/results/metrics.json) (`.wasm` **129.15 KB** / `.cwasm` **745.61 KB**, `24` auto-exported mutable globals).

| Metric | SongBox (Measured, 2 vCPU, 8 slots) | Python MP + Pickle (16 procs; mem projected) | Docker Container (Ref) |
| --- | ---: | ---: | ---: |
| **10,000 Concurrent Envs Memory** | **168.1 MB (0.164 GB)** (measured) | 205.1 GB (projected from 16 procs) | 390.6 GB (ref) |
| **Memory per Env** | **17.22 KB (active) / 1.29 KB (idle)** (measured) | 21.00 MB / proc (measured) | 40.0 MB / container (ref) |
| **Est. Max Envs (16 GB Node)** | **974,467** (projected) | 780 (projected) | 409 (ref) |
| **10,000-Env Spawn Time** | **14.64 ms** (measured) | N/A | N/A |
| **5-Turn 50,000-Step Rollout** | **0.450 s (111,086.0 steps/s, p50 13 µs)** (measured) | OOM (projected) | OOM (ref) |
| **Hot-Pinned Throughput** | **145,483.8 steps/s (99.80% hit rate)** (measured) | 8,528.6 steps/s (measured) | 350 steps/s (ref) |
| **Fork from Existing Snapshot (p50 / p99)** | **0.68 µs / 1.26 µs** (parent snapshot created prior to timer) | 65.07 µs / 225.79 µs (pickle+IPC) | 150,000 / 350,000 µs (CRIU ref) |
| **GRPO Batch Fork (8,000 branches)** | **12.80 ms (1.600 µs/branch)** (measured) | N/A | N/A |
| **Sparse `SBSN` v1 Export / Import** | **44.39 KB (13.00 µs / 15.37 µs p50)** (measured) | N/A | N/A |
| **BLAKE3 `state_hash()` Throughput** | **1.31M/s single · 1.92M/s batch · 120.7k/s cold** (measured) | N/A | N/A |
| **ComplianceDFA Early Pruning** | **31.25% steps saved (300/800 pruned T1)** (measured) | N/A | N/A |
| **Co-located Verifier (hot / cold p50)** | **10.0 µs / 15.0 µs** (p99 `20 / 35 µs`) | 39.42 µs (IPC p50) | 1,200 µs (ref) |
| **Code Mode JIT Cached Exec (p50 / p99)** | **1.0 µs / 1.0 µs** (cold `165.2 ms`) | N/A | N/A |

### Optimization Progression (Same 2 vCPU Host)

| Metric | Initial Baseline | Round 7 | Round 8 | **Current** | Total Gain |
| --- | ---: | ---: | ---: | ---: | ---: |
| 10k Active RSS | 1,316.2 MB | 152.7 MB | 150.3 MB | **168.1 MB (17.2 KB/env)** | **87.2% ↓ (7.8× denser)** |
| 10k Rotating Rollout | 5,723.6 steps/s | 90,325.1 steps/s | 103,768.5 steps/s | **111,086.0 steps/s** | **19.4× faster** |
| Hot-Pinned Throughput | — | — | 75,818.0 steps/s | **145,483.8 steps/s** | **1.92× vs Round 8** |
| Guest Step Fuel | ~100,000+ | 19,433 | 8,583 | **7,336** | **13.6×+ fewer instructions** |
| Guest Verify Fuel | ~208,573 | 3,673 | 3,673 | **3,788** | **55.1× fewer instructions** |
| Cold Batch `state_hash()` | — | — | 182.4k/s | **120.7k/s** | **0.66× vs Round 8** |
| Verifier `p50` (hot / cold) | 144.0 / 167.0 µs | 4.0 / 7.0 µs | 7.0 / 7.0 µs | **10.0 / 15.0 µs** | **14.4× / 11.1× faster** |
| CodeMode JIT Cached `p50` | — | 1.0 µs | 1.0 µs | **1.0 µs** | **7.0× vs Round 6** |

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
├── docs/
│   ├── ARCHITECTURE.md               # Architecture whitepaper, MMIO ABI & invariants
│   └── DELIVERY_V0_1.md              # v0.1 release handover & captured fork diff report
├── examples/
│   ├── ecommerce_refund_env.yaml     # Declarative YAML env spec compiled into MoonBit .wasm + SKILL.md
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

# Build MoonBit Wasm + Rust kernel + platform-tagged abi3 wheel (dist/songbox-0.1.0-cp39-abi3-linux_x86_64.whl)
make wheel

# Run all 4 test suites (MoonBit + Rust + Python + Go)
make test

# Run standalone demos (768 batched GRPO trajectories finish in ~38 ms)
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
    record_atif=True,
    agent_name="songbox-grpo",
    model_name="policy-v1",
)
# Export Harbor ATIF-v1.6 trajectories directly from live or GRPO-cleaned envs
atif_doc = groups[0].atif_trajectories[0]

# Gymnasium-style vectorized env with autoreset + ATIF capture before reset
vec = VectorSandboxEnv(pool, num_envs=16, max_turns=6, autoreset=True, record_atif=True)
obs, info = vec.reset()
obs, rewards, terminated, truncated, info = vec.step([...])
finished_atif = info.get("final_atif", {})
vec.close()

# Distributed sparse SBSN v1 snapshot export/import across workers/nodes
[env_id] = pool.create_envs(1, base_seed=42)
snap = pool.snapshot(env_id)
blob = pool.export_snapshot(snap)  # ~44 KB BLAKE3-protected sparse blob
snap2 = pool.import_snapshot(blob)
pool.export_atif_jsonl([env_id], "trajectories.atif.jsonl", agent_name="songbox-agent")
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
	atifDoc, _ := pool.ExportATIF(siblings[0], &songbox.AtifExportOptions{AgentName: "go-agent"})
	fmt.Println("atif version:", atifDoc.SchemaVersion, "steps:", len(atifDoc.Steps))
	_, _ = pool.ExportATIFJSONL(siblings, "trajectories.atif.jsonl", &songbox.AtifExportOptions{AgentName: "go-agent"})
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

### 5. Declarative YAML & Python `EnvBuilder` → Native MoonBit `.wasm` + `SKILL.md`

Define new multi-turn environments with zero MoonBit boilerplate—compiled to native `--target wasm` linear memory with `can_fast_reset == true`, `ComplianceDFA` early pruning, 3-gate verifier, `SBFK` hashing, and `ATIF-v1.6` export:

```bash
# CLI build from YAML/JSON spec (content-addressable cache + wasm-opt -O3)
python -m songbox.builder build examples/ecommerce_refund_env.yaml -o out/ecom.wasm --skill-dir out/skill
```

```python
from songbox import EnvBuilder

pool = (
    EnvBuilder("counter-env", capabilities=["clock", "outbox"])
    .add_state("count", "int", 0)
    .add_state("unlocked", "bool", False)
    .add_compliance_rule("R1", "Must unlock before incrementing.")
    .add_tool("unlock", set_milestones=["unlocked"], mutations=[{"target": "$state.unlocked", "op": "set", "value": True}])
    .add_tool(
        "increment",
        params=[{"name": "delta", "type": "int", "required": True}],
        require_milestones=[{"milestone": "unlocked", "rule_id": "R1"}],
        mutations=[{"target": "$state.count", "op": "+=", "value": "$arg.delta"}],
    )
    .add_scenario("reach_five", goals=[{"name": "count_eq_5", "left": "$state.count", "op": "==", "right": 5}])
    .build_pool("out/counter.wasm", skill_dir="out/counter_skill", num_workers=4)
)
```

## License

Licensed under the [MIT License](./LICENSE).
