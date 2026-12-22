# SongBox

**基于 MoonBit（Guest 侧 `--target wasm` 连续线性内存）+ Rust / Wasmtime（Host 管控内核，PyO3 & C-ABI）构建的高并发 AI Agent Wasm 沙箱执行与 RLVR 评测底座。**

[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](./LICENSE)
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
- **无感接入体验**：AI 算法与平台团队无需重构现有 Python（如 veRL、OpenRLHF）或 Go 主干架构，直接引入 Python / Go SDK 即可驱动预编译轻量 `.wasm` 环境（仓库内置 [artifacts/finrisk_env.wasm](./artifacts/finrisk_env.wasm)，经 `wasm-opt -O3` 优化仅 **96.41 KB**）。

## 四层架构总览

```mermaid
flowchart TB
    subgraph L1["Layer 1: 宿主接入与协议桥接层 (Python / Go SDK)"]
        PY["Python SDK (PEP 561 Typed)<br/>SandboxPool · GRPOGroupRunner · VectorSandboxEnv · CodeMode · MCP"]
        GO["Go SDK (CGO, 全量对齐)<br/>Pool · ForkN · EvaluateBatch · RegisterHTTPStub · Lifecycle"]
    end

    subgraph L2["Layer 2: 运行时管控内核 (crates/songbox-core)"]
        AOT["AotCacheManager<br/>可变 Globals 自动导出 + .cwasm mmap"]
        POOL["锁自由亲和 HotWorker 池<br/>64分片 EnvTable · 1-Call MMIO · 单租用 Verify · 批量回收"]
        SNAP["TripletSnapshot 引擎<br/>4KiB/64KiB 分层 CoW · 前缀指针保留 · 二进制 BLAKE3"]
        BUS["确定性虚拟宿主总线<br/>逻辑时钟 · ChaCha8Rng · CoWMemFS · 语义 HTTP 桩 · Outbox"]
        GUARD["资源熔断与可观测性<br/>Fuel · 1ms Epoch · StoreLimits · VecDeque 轨迹环 / OTel"]
        CM["CodeMode / MCP Bridge<br/>Schema→.mbti · 诊断蒸馏 · SkillPackage 缓存 · 池化 JIT"]
    end

    subgraph L3["Layer 3: 跨语言 ABI 桥接层"]
        FFI["crates/songbox-ffi (C-ABI / songbox.h)<br/>crates/songbox-py (PyO3 abi3-py39, 释放 GIL)"]
        MMIO["Core Wasm 64 KiB 保留区 MMIO 协议<br/>guest_alloc / init / step / verify / canonical_state"]
    end

    subgraph L4["Layer 4: MoonBit Guest SDK 与环境 (moonbit/)"]
        SDK["src/sdk & src/host_bus<br/>ComplianceDFA · 双层 VerificationReport · 精简报错"]
        ENV["src/finrisk_core & src/finrisk_env<br/>tau-bench 风格客服/风控状态机 (97 KB .wasm)"]
        WS["codemode-workspace<br/>预热增量检查与 JIT 晋升工作区"]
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

1. **高密度吞吐底座**：将业务状态机编译为轻量 `.cwasm`（523.98 KB）并通过 `mmap` 共享只读代码页；将 64 位 Wasm 默认 4 GiB 虚拟地址预留收敛至 `2 MiB`；使用 64 分片 `envs` / 16 分片 `snapshots` 表（支持分桶 `remove_envs` / `remove_snapshot` 扁平内存回收）、无锁 `AtomicBool` 线程本地 `HotWorker` 借用、**1-Call 静态 MMIO 输入快路径**与 Guest **4 字节字对齐 `mem_load32`/`mem_store32` MMIO 搬运**，并通过 Python 原生 PyO3 `StepOutcome`/`EvalOutcome` 与 `py.allow_threads` 消除双层 JSON 序列化与 GIL 竞争（附 PEP 561 `py.typed` 与 `_native.pyi` 完整类型存根）。
2. **微秒级三元组快照与 4 KiB / 64 KiB 分层 CoW 分叉**：锁定 MoonBit `--target wasm`（编译期 Perceus 引用计数连续线性内存）；自动导出模块内全部未导出的可变 Globals；原子捕获 `(Linear Memory, Mutable Globals, HostCtx)`；`<= 256 KiB` 走 **4 KiB 子页 CoW**（前导 `0x0000..0x10000` 零区直跳 `ZERO_CHUNK_4K` + 父子未变块 `Arc` 共享），`> 256 KiB` 走 **64 KiB 页级 CoW**；`guest_canonical_state()` 升级为**零 JSON AST 二进制 `Buffer` 编码（`SBFK` v1）**，冷态批量 `state_hash_batch` 达 **206k hashes/s**，缓存态 `OnceLock` 读取达 **1.06M hashes/s**。
3. **确定性总线与单租用融合判题**：Core Wasm 默认零隐式权限，全部时间、随机流、虚拟文件系统、语义 HTTP 桩（自动剥离 `request_id` 等瞬态字段）与 Outbox 均由宿主显式注入；`ComplianceDFA` 与业务状态机编译进同一份线性内存，随分叉同步、违规立即短路剪枝；`evaluate()` 在**单次 Worker 借用**内融合 `guest_verify` + 按需 `guest_canonical_state`，并通过 `invalidate_heap_pin()` 保留 `0x0000..0x10000` 全零前缀指针，减半后续恢复拷贝量。
4. **Code Mode 静态自愈与池化 JIT 晋升**：`Schema → .mbti` 极简契约注入、常驻预热 `moon check --target wasm --output-json` 报错蒸馏（支持模糊符号纠错、类型不匹配、`match` 漏分支与未处理 `raise` 受检错误）、快照兜底原子执行、以及池化 Wasmtime + 缓存 `Linker` + 1ms `EpochTicker` 护航的 `.cwasm` JIT 晋升缓存（命中后个位数微秒级 `p50`）。
5. **细粒度多租户熔断、MCP 缓存与 RL/Go 全量对齐**：Fuel + 1ms Epoch + `StoreLimits` 三重硬熔断；`VecDeque` $O(1)$ 轨迹环形缓冲区 + OTel；`SandboxPool::handle_mcp_rpc` 缓存解析后的 `Arc<SkillPackage>` 消除每请求读盘；Python 内置 `GRPOGroupRunner`（含 `cleanup_branches=True`）与 Gymnasium/veRL 风格 `VectorSandboxEnv`；C-ABI 与 Go SDK 全量对齐 `ForkN` / `EvaluateBatch` / `RegisterHTTPStub` / `SnapshotStats` / `RemoveEnv(s)` / `RemoveSnapshot`。

## 实测基准（10,000 并发环境，2 vCPU）

完整数据与复现说明见 [benchmarks/results/benchmark_report.md](./benchmarks/results/benchmark_report.md) 与 [benchmarks/results/metrics.json](./benchmarks/results/metrics.json)（`.wasm` **96.41 KB** / `.cwasm` **523.98 KB**）。

| 指标 | SongBox (优化后实测, 2 vCPU) | Python MP + Pickle (实测, 16 `spawn` 进程) | Docker 容器 (参考值) |
| --- | ---: | ---: | ---: |
| **10,000 并发环境总内存** | **157.8 MB (0.154 GB)** | 201.6 GB (按实测外推) | 390.6 GB |
| **单环境物理内存** | **16.16 KB (活跃) / 0.82 KB (空闲)** | 20.64 MB / 进程 | 40.0 MB / 容器 |
| **16 GB 节点预估并发上限** | **1,038,296** | 793 | 409 |
| **10,000 环境创建耗时** | **9.51 ms** | N/A | N/A |
| **5 轮 50,000 步全量 Rollout** | **0.967 s（51,699.4 steps/s，p50 33 µs）** | OOM | OOM |
| **热常驻吞吐** | **46,522.3 steps/s** | 14,919.5 steps/s | 350 steps/s |
| **单次快照分叉 (p50 / p99)** | **0.74 µs / 1.37 µs** | 97.07 µs / 570.35 µs | 150,000 µs / 350,000 µs |
| **GRPO 批量分叉 (8,000 分支)** | **6.86 ms (0.857 µs/分支)** | N/A | N/A |
| **BLAKE3 `state_hash()` 读取** | **1,063,745 hashes/s 缓存 / 206,051 hashes/s 冷批量（Turn-4 去重率 99.98%）** | N/A | N/A |
| **ComplianceDFA 早剪枝节省** | **31.25% 步数（300/800 违规分支 Turn 1 即剪枝）** | N/A | N/A |
| **同内存判题耗时 (冷 p50 / p99)** | **39.0 µs / 55.0 µs**（热 p50 57.0 µs） | 81.07 µs (IPC p50) | 1,200 µs |
| **Code Mode JIT 缓存执行 (p50 / p99)** | **9.0 µs / 18.0 µs**（冷编译 146.2 ms） | N/A | N/A |

### 三轮热路径优化演进对比（同机 2 vCPU）

| 指标 | 初版基线 | Round-1 | Round-2 | **Round-3 (当前)** |
| --- | ---: | ---: | ---: | ---: |
| 10,000 环境活跃 RSS | 1,316.2 MB (134.8 KB/env) | 156.5 MB (16.0 KB/env) | 153.9 MB (15.8 KB/env) | **157.8 MB (16.2 KB/env)** |
| 10k 轮转 Rollout 吞吐 | 5,723.6 steps/s | 51,960.6 steps/s | 57,959.8 steps/s | **51,699.4 steps/s** |
| 冷态 `evaluate()` p50 / p99 | 167.0 µs / — | 41.0 µs / — | 41.0 µs / 75.0 µs | **39.0 µs / 55.0 µs** |
| 冷态二进制 `state_hash_batch` | — | — | — | **206,051 hashes/s** |

## 仓库目录结构

```text
.
├── .github/workflows/ci.yml          # GitHub Actions 自动化 CI（MoonBit/Rust/Python/Go）
├── artifacts/finrisk_env.wasm        # 预编译并经 wasm-opt -O3 优化的 97 KB 示范环境
├── benchmarks/                       # 10,000 并发压测脚本、纯 Python SVG 图表生成与实测报告
├── crates/
│   ├── songbox-core/                 # Rust + Wasmtime 运行时内核与集成测试
│   ├── songbox-ffi/                  # C-ABI 动态库与 include/songbox.h
│   └── songbox-py/                   # PyO3 (abi3-py39) 原生 Python 扩展
├── docs/ARCHITECTURE.md              # 详细架构设计、ABI 规范与演进路线白皮书
├── examples/grpo_mcts_demo.py        # 端到端 GRPO 组采样 + 早剪枝 + Code Mode 自愈演示
├── moonbit/
│   ├── guest-sdk/                    # 可复用 Guest SDK、host_bus、finrisk_core 与 finrisk_env
│   └── codemode-workspace/           # Code Mode 增量检查与 JIT 晋升预热工作区
├── sdk/
│   ├── python/                       # Python SDK（含 GRPOGroupRunner、py.typed / _native.pyi）与 pytest
│   └── go/                           # Go CGO SDK 与集成测试
├── activate_env.sh                   # 本地隔离工具链一键激活脚本
├── Makefile                          # 构建、wasm-opt 优化、wheel 打包、测试与压测入口
└── LICENSE                           # Apache License 2.0
```

## 快速开始

### 环境要求

- **MoonBit CLI**（支持 `--target wasm` 与 `pkgtype(kind: "foreign_library")`）
- **Rust / Cargo**（stable）
- **Go 1.23+**（启用 CGO）
- **Python 3.9+**（构建扩展或 wheel 需要 `pytest`、`build`、`wheel` / `maturin`）
- **Binaryen `wasm-opt`**（可选，用于 `-O3` 体积与速度优化）

### 构建、打包与全端测试

```bash
# 若使用项目内 .toolchains/ 与 .venv/ 隔离工具链，先执行：
source ./activate_env.sh

# 优化并构建 MoonBit Wasm、Rust 内核，打包 dist/songbox-0.1.0-py3-none-any.whl
make wheel

# 运行全部四套测试（MoonBit 6/6 + Rust 3/3 + Python 16/16 + Go PASS）
make test

# 运行 GRPO 组采样 + 合规早剪枝 + Code Mode 自愈端到端演示
python examples/grpo_mcts_demo.py

# 重跑 10,000 并发压测并更新 metrics.json / benchmark_report.md / comparison_overview.svg
make bench
```

## 代码示例

### 1. Python `SandboxPool` 与 `GRPOGroupRunner`：向量化 Rollout、MCTS 分叉与合规早剪枝

```python
from songbox import GRPOGroupRunner, SandboxPool

pool = SandboxPool("./artifacts/finrisk_env.wasm", cache_dir=".songbox_cache", num_workers=4)
pool.register_http_stub(
    "/risk/detail",
    {"tier": "gold", "account_id": "ACC-1001", "request_id": "ignored-ephemeral"},
    {"risk_score_band": "low", "flag": "travel_false_positive"},
)

[env_id] = pool.create_envs(1, base_seed=42)
pool.step_transactional(env_id, {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}})

snap = pool.snapshot(env_id)
bad_branch, good_branch = pool.fork_n(snap, 2, branch_seed_offset=100)

res = pool.step_transactional(bad_branch, {"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}})
assert res.status == 2 and res.prune_branch  # ComplianceDFA 立即短路剪枝

# 或使用开箱即用的 GRPOGroupRunner（cleanup_branches=True 保持多轮训练常驻内存扁平）
runner = GRPOGroupRunner(pool, pruned_reward=-1.0)
group = runner.rollout_group(env_id, group_size=8, policy_fn=lambda i, t, out: ..., max_turns=6, cleanup_branches=True)
print("advantages:", group.advantages, "saved_steps:", group.steps_saved_by_pruning)

# 也可通过 Gymnasium / veRL 风格 VectorSandboxEnv 驱动批量回合
from songbox import VectorSandboxEnv
vec = VectorSandboxEnv(pool, num_envs=16, max_turns=6)
obs, info = vec.reset()
obs, rewards, terminated, truncated, info = vec.step([...])
vec.close()
```

### 2. Python `CodeModeEngine`：契约压缩、报错蒸馏自愈与 JIT `.cwasm` 缓存

```python
from songbox import CodeModeEngine, SandboxPool

cm = CodeModeEngine("./moonbit/codemode-workspace", cache_dir=".songbox_cache/cm", moon_bin="moon")
contract = CodeModeEngine.schema_to_mbti("songbox/demo", [
    {
        "name": "get_account",
        "description": "Retrieve account summary",
        "input_schema": {
            "type": "object",
            "properties": {"account_id": {"type": "string"}},
            "required": ["account_id"],
        },
        "returns": "AccountInfo?",
    }
])
print("compression_ratio:", round(contract["compression_ratio"], 2))

pool = SandboxPool("./artifacts/finrisk_env.wasm", num_workers=2)
[env_id] = pool.create_envs(1, base_seed=88)

# 静态检查 -> 拍快照 -> JIT 执行 -> 若任一工具步失败/违规，微秒级无损回滚
result = cm.run_atomic_workflow(
    pool,
    env_id,
    '''
#export_name("skill_run")
pub fn skill_run(seed : Int32) -> Int32 {
  match @tools.get_account("ACC-1001") {
    Some(acc) => acc.balance_cents.to_int() + seed
    None => -1
  }
}
''',
    lambda _exec: [{"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}}],
    param=7,
)
print(result["stage"], result["exec"].cache_hit, result["exec"].return_value)
```

### 3. `SkillPackage` 与 `McpSandboxServer`：`SKILL.md` 一键暴露 OpenAI / MCP 协议

```python
from songbox import McpSandboxServer, SandboxPool, SkillPackage

skill_dir = "./moonbit/guest-sdk/src/finrisk_env"
openai_tools = SkillPackage.from_dir(skill_dir).to_openai_tools()

pool = SandboxPool("./artifacts/finrisk_env.wasm", num_workers=2)
[env_id] = pool.create_envs(1, base_seed=77)
server = McpSandboxServer(pool, skill_dir, env_id, fuel_budget=500_000)

print(server.handle_request({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}))
print(server.handle_request({
    "jsonrpc": "2.0",
    "id": 2,
    "method": "tools/call",
    "params": {"name": "lookup_customer", "arguments": {"user_id": "USR-1001"}},
}))
```

### 4. Go SDK（CGO 零外部依赖）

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

	envs, _ := pool.CreateEnvs(2, 42, "{}")
	outs, _ := pool.StepBatch(envs, []string{
		`{"action":"verify_kyc","args":{"user_id":"USR-1001","kyc_pin":"4829"}}`,
		`{"action":"lookup_customer","args":{"user_id":"USR-1001"}}`,
	}, true, 0)
	fmt.Println(outs[0].FormatSummary())
}
```

## 开源许可

本项目采用 [Apache License 2.0](./LICENSE) 许可协议。
