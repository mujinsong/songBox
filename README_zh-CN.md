# SongBox

**基于 MoonBit（Guest 侧 `--target wasm` 连续线性内存）+ Rust / Wasmtime 29（Host 管控内核，PyO3 & C-ABI）构建的高并发 AI Agent Wasm 沙箱执行与 RLVR 评测底座。**

[English](./README.md) | **简体中文**

[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](./LICENSE)
[![CI](https://github.com/mujinsong/songBox/actions/workflows/ci.yml/badge.svg)](https://github.com/mujinsong/songBox/actions/workflows/ci.yml)
[![Guest](https://img.shields.io/badge/Guest-MoonBit%20Core%20Wasm-8b5cf6.svg)](./moonbit/guest-sdk)
[![Host](https://img.shields.io/badge/Host-Rust%20%2B%20Wasmtime%2029-f97316.svg)](./crates/songbox-core)
[![SDK](https://img.shields.io/badge/SDK-Python%20%7C%20Go-10b981.svg)](./sdk)

![SongBox 10,000 Concurrent Benchmark](./benchmarks/results/comparison_overview.svg)

---

## 项目定位与生态卡位

- **一句话定义**：为多轮工具强化学习（RLVR / GRPO / MCTS / TreeRL）、受控 Code Mode 动态代码执行以及多租户轻量 MCP 插件托管打造的**进程内常驻池化控制面、微秒级状态分叉引擎与同内存判题底座**。
- **不重复造轮子**：MoonBit 官方已覆盖 `.mbtx` 单文件脚本、`mooncakes.io/skills` 技能包规范和 `moonx` 本地启动器；SongBox 聚焦服务端生产控制面与高并发强化学习集群中间件。
- **清晰能力边界**：不碰依赖完整 Linux 内核、进程 Fork 或重型 C/C++ 编译链的任务（如 SWE-bench、OSWorld，交由 Docker / Firecracker）；专注“传统容器太重、动态 Python 太脆弱”的高密度业务状态机仿真与评测场景。
- **无感接入体验**：AI 算法与平台团队无需重构现有 Python（veRL、OpenRLHF、Gymnasium）或 Go 主干架构，直接引入 Python / Go SDK 即可驱动预编译轻量 `.wasm` 环境（仓库内置 [artifacts/finrisk_env.wasm](./artifacts/finrisk_env.wasm)，经 `wasm-opt -O3` 优化为 **121.75 KB**，同时支持 JSON 与 MessagePack ABI 载荷）。

## 四层架构总览

```mermaid
flowchart TB
    subgraph L1["Layer 1: 宿主接入与协议桥接层 (Python / Go SDK)"]
        PY["Python SDK (PEP 561 Typed)<br/>SandboxPool · GRPOGroupRunner · VectorSandboxEnv · CodeMode · MCP"]
        GO["Go SDK (CGO, 全量对齐)<br/>Pool · SkillDir · CodeModeEngine · ForkN · EvaluateBatch · Export/ImportSnapshot"]
    end

    subgraph L2["Layer 2: 运行时管控内核 (crates/songbox-core)"]
        AOT["AotCacheManager<br/>可变 Globals 自动导出 + .cwasm mmap"]
        POOL["缓存行对齐 HotWorker 池<br/>64分片 · 3层亲和 · 分块粘性租约 · PAR_STEP=16"]
        SNAP["TripletSnapshot 引擎<br/>Stamped CowChunk · Arc::get_mut 复用 · HostCtx::sync_from · SBSN v1"]
        BUS["确定性虚拟宿主总线<br/>逻辑时钟 · ChaCha8Rng · CoWMemFS(O(1)配额) · 语义 HTTP 桩 · Outbox"]
        GUARD["资源熔断与可观测性<br/>Fuel · 1ms Epoch · StoreLimits · VecDeque 轨迹环 / OTel"]
        CM["CodeMode / MCP Bridge<br/>SKILL.md→策略/.mbti · 诊断蒸馏 · 预热 JIT 槽池 + 磁盘缓存"]
    end

    subgraph L3["Layer 3: 跨语言 ABI 桥接层"]
        FFI["crates/songbox-ffi (C-ABI / songbox.h)<br/>crates/songbox-py (PyO3 abi3-py39, Arena 与广播批量)"]
        MMIO["Core Wasm 64 KiB 保留区 MMIO 协议<br/>guest_alloc / init / step / verify / canonical_state"]
    end

    subgraph L4["Layer 4: MoonBit Guest SDK 与环境 (moonbit/)"]
        SDK["src/sdk & src/host_bus<br/>@sdk.json_* 扫描器 · emit_outbox_mem · #borrow memory.copy · ComplianceDFA"]
        ENV["src/finrisk_core & src/finrisk_env<br/>FinRisk 状态机 · 单例 live_fx · 零堆 Outbox 与判题 · SBFK v1"]
        WS["codemode-workspace<br/>预热增量检查与 wasm-opt JIT 晋升工作区"]
    end

    PY --> FFI
    GO --> FFI
    FFI --> AOT & POOL & SNAP & BUS & GUARD & CM
    POOL --> MMIO
    MMIO --> SDK & ENV
    CM --> WS
```

深度原理、MMIO 寄存器布局规范与路线图详见 **[docs/ARCHITECTURE.md](./docs/ARCHITECTURE.md)**。

## 五大核心技术破局

1. **高密度零堆吞吐底座**：将业务状态机编译为 `.cwasm`（700.44 KB）并通过 `mmap` 共享只读代码页；将 64 位 Wasm 默认 4 GiB 虚拟地址预留收敛至 `2 MiB`；采用 **64 字节缓存行对齐 `AlignedWorkerSlot`**、**64 分片** `envs` / **16 分片** `snapshots`、**3 层槽位亲和**（**99.80%** 命中率）、调优后的 **`PAR_STEP_THRESHOLD = (threads * 8).max(16)`**（避免 8 槽位热常驻与 GRPO 分组批撞上 Rayon 唤醒悬崖，实测 **`170,829.5 steps/s`**）、大批量轮转 **`> 2 * num_workers` 分块粘性租约（Chunk-Sticky Worker Leasing）**（每块仅借用一次 L1d 热槽位）、**`HostCtx::sync_from`**（跳过共享 `Arc` 原子计数抖动与空 `outbox` 拷贝）、Rust/PyO3/C-ABI/Go 全量 **`step_batch_same_action` / `StepBatchSameAction`** 零分配广播（Python 自动识别同构 `[act] * N` / `(act,) * N`），以及 MoonBit **`@sdk.json_*` 可复用零堆扫描器 + `http_call_mem` / `fs_write_mem` / `emit_outbox_mem` + 顶层单例 `live_fx`** — `guest_step` Fuel 压至 **`6,694`**（较初版降 **14.9×+**），`guest_verify` Fuel 压缩 **55.9×** 至 **`3,731`** 条指令！
2. **微秒级防 ABA 时间戳 CoW 与独享原地复用**：锁定 MoonBit `--target wasm`（编译期 Perceus 引用计数连续线性内存）；用单调递增 64 位时间戳 **`CowChunk<N>`** 取代裸指针比对（根绝分配器 ABA），全零块存为 `None`。当环境独享（`Arc::strong_count == 1`）时，`update_or_capture_clean_triplet()` 通过 **`Arc::get_mut` 原地复用 4 KiB 块**（零 `Vec`/`Box` 堆分配抖动），遇到 `snapshot()`/`fork()` 共享自动退回 CoW；`guest_canonical_state()` 直写二进制 `SBFK` v1（**1.28M hashes/s** 单查 / **1.74M hashes/s** 批量 / **118.5k/s** 冷批量）；支持 **BLAKE3 校验** `SBSN` v1 稀疏快照（`44.34 KB`，导出 `13.09 µs` / 导入 `14.72 µs`）。
3. **确定性总线与只读重钉（`repin_after_readonly`）**：Core Wasm 默认零隐式权限，全部时间、随机流、`MemFS`（$O(1)$ 配额跟踪）、语义 HTTP 桩与仅哈希已提交游标的 Outbox 均由宿主显式注入（非零状态自动回滚未提交 Outbox）；`ComplianceDFA` 同内存分叉并立即短路剪枝违规分支；`evaluate()` 与 `state_hash()` 结束后仅修补脏堆块并保留热槽位绑定（**热 `10.0 µs` / 冷 `14.0 µs` `p50`**），而在轮转分块模式下自动跳过无效重钉；`EvalOutcome` 原生暴露 `score` 与 `hard_gate_passed` 字段，RL 奖励循环无需反序列化 JSON。
4. **Code Mode 静态自愈、`wasm-opt` 与预热池化持久化 JIT 缓存**：`Schema / SKILL.md → .mbti` 极简契约直转、常驻预热 `moon check --target wasm --output-json` 报错蒸馏（模糊符号纠错、类型不匹配、`match` 漏分支与未处理 `raise` 受检错误）、快照兜底原子执行、编译后自动尝试 `wasm-opt --all-features -O3`、`<cache_dir>/skills/<hash>.wasm` 跨进程持久化（推理节点无需安装 `moon`），并复用最多 16 个预热 `WarmJitSlot` 实例（实测 **`1.0 µs` `p50` / `1.0 µs` `p99`**）。
5. **Python / Go 全量四层对齐、最小权限 `SKILL.md` 与 RL 适配器**：Fuel + 1 ms Epoch + `StoreLimits` 三重硬熔断；`VecDeque` $O(1)$ 轨迹环 + OTel；**Python 与 Go SDK 均支持** `SkillDir` 最小权限自动绑定、完整 MCP 2024-11-05（`initialize`、`ping`、`notifications/*`、`tools/list`、`tools/call`、批数组）、`ExportOpenAITools`、`ExportSkillMBTI`、`SchemaToMBTI` 及 `CodeModeEngine`；Python 内置 `GRPOGroupRunner`（`rollout_batch_groups` + `cleanup_branches=True`）与 `VectorSandboxEnv`（`autoreset=True` + 终止动作快筛）。

## 实测基准（10,000 并发环境，2 vCPU）

完整数据与复现说明见 [benchmarks/results/benchmark_report.md](./benchmarks/results/benchmark_report.md) 与 [benchmarks/results/metrics.json](./benchmarks/results/metrics.json)（`.wasm` **121.75 KB** / `.cwasm` **700.44 KB**，`14` 个自动导出的可变 Globals）。

| 指标 | SongBox (实测, 2 vCPU, 8 slots) | Python MP + Pickle (16 `spawn` 进程) | Docker 容器 (参考值) |
| --- | ---: | ---: | ---: |
| **10,000 并发环境总内存** | **156.7 MB (0.153 GB)** | 204.7 GB (外推) | 390.6 GB |
| **单环境物理内存** | **16.05 KB (活跃) / 1.03 KB (空闲)** | 20.97 MB / 进程 | 40.0 MB / 容器 |
| **16 GB 节点预估并发上限** | **1,045,309** | 781 | 409 |
| **10,000 环境创建耗时** | **11.56 ms** | N/A | N/A |
| **5 轮 50,000 步全量 Rollout** | **0.373 s（134,007.0 steps/s，p50 11 µs）** | OOM | OOM |
| **热常驻吞吐** | **170,829.5 steps/s（99.80% 命中率）** | 9,901.1 steps/s | 350 steps/s |
| **单次快照分叉 (p50 / p99)** | **0.66 µs / 1.33 µs** | 130.24 µs / 472.47 µs | 150,000 / 350,000 µs |
| **GRPO 批量分叉 (8,000 分支)** | **13.49 ms (1.686 µs/分支)** | N/A | N/A |
| **稀疏快照 `SBSN` v1 导出 / 导入** | **44.34 KB（`13.09 µs` / `14.72 µs` p50）** | N/A | N/A |
| **BLAKE3 `state_hash()` 吞吐** | **1.28M/s 单查 · 1.74M/s 批量 · 118.5k/s 冷批量** | N/A | N/A |
| **ComplianceDFA 早剪枝节省** | **31.25% 步数（300/800 Turn 1 剪枝）** | N/A | N/A |
| **同内存判题耗时 (热 / 冷 p50)** | **10.0 µs / 14.0 µs**（p99 `19 / 31 µs`） | 75.68 µs (IPC p50) | 1,200 µs |
| **Code Mode JIT 缓存执行 (p50 / p99)** | **1.0 µs / 1.0 µs**（冷编译 `193.0 ms`） | N/A | N/A |

### 优化演进对比（同机 2 vCPU）

| 指标 | 初版基线 | Round 7 | Round 8 | **当前** | 累计提升 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 10,000 环境活跃 RSS | 1,316.2 MB | 152.7 MB | 150.3 MB | **156.7 MB (16.1 KB/env)** | **内存 ↓88.1%（8.4×）** |
| 10k 轮转 Rollout 吞吐 | 5,723.6 steps/s | 90,325.1 steps/s | 103,768.5 steps/s | **134,007.0 steps/s** | **23.4× 提速** |
| 热常驻吞吐 | — | — | 75,818.0 steps/s | **170,829.5 steps/s** | **较 Round 8 快 2.25×** |
| 单步指令消耗（Fuel） | ~100,000+ | 19,433 | 8,583 | **6,694** | **14.9×+ 缩减** |
| 判题指令消耗（Fuel） | ~208,573 | 3,673 | 3,673 | **3,731** | **指令数 ↓98.2%（55.9×）** |
| 冷批量 `state_hash()` | — | — | 182.4k/s | **118.5k/s** | **0.65× vs Round 8** |
| 同内存判题 `p50`（热 / 冷） | 144.0 / 167.0 µs | 4.0 / 7.0 µs | 7.0 / 7.0 µs | **10.0 / 14.0 µs** | **14.4× / 11.9× 提速** |
| Code Mode JIT 缓存 `p50` | — | 1.0 µs | 1.0 µs | **1.0 µs** | **较 Round 6 快 7.0×** |

## 仓库目录结构

```text
.
├── .github/workflows/ci.yml          # GitHub Actions CI（MoonBit / Rust / Python / Go）
├── artifacts/finrisk_env.wasm        # 预编译并经 wasm-opt -O3 优化的 FinRisk 示范环境
├── benchmarks/                       # 10,000 并发压测脚本、纯 Python SVG 图表与实测报告
├── crates/
│   ├── songbox-core/                 # Rust + Wasmtime 运行时内核与集成测试
│   ├── songbox-ffi/                  # C-ABI 动态库与 include/songbox.h
│   └── songbox-py/                   # PyO3 (abi3-py39) 原生 Python 扩展
├── docs/ARCHITECTURE.md              # 详细架构设计、ABI 规范与不变量说明
├── examples/
│   ├── grpo_mcts_demo.py             # GRPO 早剪枝 + SBSN 快照 + VectorEnv + CodeMode 演示
│   └── verl_grpo_pipeline.py         # 多轮 veRL / OpenRLHF 风格大批量 GRPO 训练采样管线
├── moonbit/
│   ├── guest-sdk/                    # 可复用 Guest SDK、host_bus、finrisk_core 与 finrisk_env
│   └── codemode-workspace/           # Code Mode 增量检查与 JIT 晋升预热工作区
├── sdk/
│   ├── python/                       # Python SDK（PEP 561: py.typed / _native.pyi）与 pytest
│   └── go/                           # Go CGO SDK 全量对齐与集成测试
├── activate_env.sh                   # 本地隔离工具链一键激活脚本
├── Makefile                          # 构建、wasm-opt 优化、wheel 打包、测试与压测入口
├── README.md                         # 英文文档（默认）
├── README_zh-CN.md                   # 简体中文文档
└── LICENSE                           # MIT License
```

## 快速开始

### 环境要求

- **MoonBit CLI**（支持 `--target wasm` 与 `pkgtype(kind: "foreign_library")`）
- **Rust / Cargo**（stable）
- **Go 1.23+**（启用 CGO）
- **Python 3.9+**（`pytest`、`build`、`wheel`）
- **Binaryen `wasm-opt`**（可选，用于 `-O3` 体积与速度优化）

### 构建、测试与运行

```bash
# 若使用项目内 .toolchains/ 与 .venv/ 隔离工具链，先执行：
source ./activate_env.sh

# 构建 MoonBit Wasm、Rust 内核与带类型存根的 wheel（dist/songbox-0.1.0-py3-none-any.whl）
make wheel

# 运行全部四套测试（MoonBit 17/17 + Rust 9/9 + Python 43/43 + Go 2/2 PASS）
make test

# 运行端到端 Demo（768 条批量 GRPO 轨迹总耗时约 54 ms）
python examples/grpo_mcts_demo.py
python examples/verl_grpo_pipeline.py

# 重跑 10,000 并发压测并更新 metrics.json / benchmark_report.md / comparison_overview.svg
make bench
```

## 代码示例

### 1. Python `SandboxPool`、大批量 `GRPOGroupRunner`、`VectorSandboxEnv` 与跨节点快照

```python
from songbox import GRPOGroupRunner, SandboxPool, VectorSandboxEnv

pool = SandboxPool("./artifacts/finrisk_env.wasm", cache_dir=".songbox_cache", num_workers=8)
runner = GRPOGroupRunner(pool, pruned_reward=-1.0)

# 单步打包 32 prompt × 8 分支 = 256 个并发环境进一次 step_batch，结束后自动回收保持扁平内存
groups = runner.rollout_batch_groups(
    [{"scenario": "high_risk_aml" if i % 2 else "false_positive_refund"} for i in range(32)],
    group_size=8,
    policy_fn=lambda p_idx, b_idx, turn, last_out: ...,
    prefix_actions_fn=lambda p_idx, cfg: [{"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}}],
    max_turns=6,
    cleanup_branches=True,
)

# Gymnasium 风格向量化环境（支持 autoreset=True）
vec = VectorSandboxEnv(pool, num_envs=16, max_turns=6, autoreset=True)
obs, info = vec.reset()
obs, rewards, terminated, truncated, info = vec.step([...])
vec.close()

# 分布式 SBSN v1 稀疏快照导出/导入
[env_id] = pool.create_envs(1, base_seed=42)
snap = pool.snapshot(env_id)
blob = pool.export_snapshot(snap)  # 约 44 KB，附 32 字节 BLAKE3 校验
snap2 = pool.import_snapshot(blob)
```

### 2. Python `CodeModeEngine`：跨进程持久化 JIT 缓存

```python
from songbox import CodeModeEngine

# 校验编译后的 <cache_dir>/skills/<hash>.wasm + .cwasm 跨进程持久化，推理节点无需安装 moon CLI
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

### 3. 最小权限 `SKILL.md` 沙箱与 MCP 2024-11-05 Server

```python
from songbox import McpSandboxServer, SandboxPool, SkillPackage

skill_dir = "./moonbit/guest-sdk/src/finrisk_env"
pkg = SkillPackage.from_dir(skill_dir)
print("mbti compression:", round(pkg.to_mbti("songbox/finrisk")["compression_ratio"], 2))

# 自动依据 SKILL.md 声明推导最小权限 CapabilityPolicy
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

### 4. Go SDK（CGO，全量对齐）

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

	// Go 侧全量对齐 CodeMode（预热静态检查 + .cwasm JIT 池）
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

## 开源许可

本项目采用 [MIT License](./LICENSE) 许可协议。
