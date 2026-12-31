# SongBox

**面向工具型 AI Agent 的可分叉 Wasm 业务环境与 RLVR 评测引擎 —— 基于 MoonBit（Guest 侧 `--target wasm` 连续线性内存）+ Rust / Wasmtime 29（Host 管控内核，PyO3 `cp39-abi3` & C-ABI）。**

[English](./README.md) | **简体中文**

[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](./LICENSE)
[![CI](https://github.com/mujinsong/songBox/actions/workflows/ci.yml/badge.svg)](https://github.com/mujinsong/songBox/actions/workflows/ci.yml)
[![Guest](https://img.shields.io/badge/Guest-MoonBit%20Core%20Wasm-8b5cf6.svg)](./moonbit/guest-sdk)
[![Host](https://img.shields.io/badge/Host-Rust%20%2B%20Wasmtime%2029-f97316.svg)](./crates/songbox-core)
[![SDK](https://img.shields.io/badge/SDK-Python%20%7C%20Go-10b981.svg)](./sdk)

![SongBox 10,000 Concurrent Benchmark](./benchmarks/results/comparison_overview.svg)

---

## 项目定位与生态卡位

- **一句话定义**：为维护多轮客服、订单、退款、工单等工具型 Agent 的团队打造的**可分叉业务环境引擎**——先做**自动化回归评测**，再做**快照后分支决策比较**，最后接入**强化学习（RLVR）**。
- **每次改提示词、换模型或调工具权限后回答三个核心问题**：
  1. 哪些本来能通过的任务现在失败了？
  2. 第一次错误操作发生在哪一步？造成了什么业务后果？
  3. 如果保留出错前的业务状态，换一种决策能否修复账本与评分？
- **清晰能力边界**：不扩展到完整 Linux 内核、通用代码托管（如 SWE-bench、OSWorld）、自建训练集群或大型 Web 平台；专注多轮业务状态机、同内存合规/幻觉/附带误伤判题，以及受控业务编排脚本（`CodeMode`）。
- **开箱即用 Python Wheel（零工具链 / 零模型密钥）**：将 [artifacts/finrisk_env.wasm](./artifacts/finrisk_env.wasm)（**129.15 KB**，`wasm-opt -O3`）、`SKILL.md` 与 [examples/ecommerce_refund_env.yaml](./examples/ecommerce_refund_env.yaml) 直接打入带平台 ABI 标签的 **`cp39-abi3` wheel**（`Linux x86_64`，CPython `>= 3.9`，已在 Python `3.12` 验证）。

## 开箱即用快速开始（干净虚拟环境，无需 Rust / MoonBit / API Key）

```bash
# 1. 在全新虚拟环境安装本地构建的平台 ABI wheel
python -m venv /tmp/sb_venv
/tmp/sb_venv/bin/python -m pip install --no-deps /absolute/path/to/dist/songbox-0.1.0-cp39-abi3-linux_x86_64.whl

# 2. 离开源码目录直接运行 —— 无需工具链、无需网络、无需模型密钥
mkdir -p /tmp/sb_outside && cd /tmp/sb_outside
/tmp/sb_venv/bin/python -m songbox eval --env finrisk --policy scripted --seed 42 --out ./runs/demo

# 3. 查看失败业务用例与身份核验后 A/B/C 分支账本差异（默认隐藏 PIN / OTP / Token）
/tmp/sb_venv/bin/python -m songbox replay --run ./runs/demo --failed

# （已安装 MoonBit CLI `moon` 时）运行 6 用例电商退款自检与跨单审批 R2 分叉对比
/tmp/sb_venv/bin/python -m songbox eval --env ecommerce --policy scripted --seed 42 --out ./runs/ecom

# 对任意自定义 YAML / JSON / Wasm 环境运行声明式 eval_cases 与 fork_experiment
/tmp/sb_venv/bin/python -m songbox eval --env ./my_env.yaml --cases ./my_cases.yaml --policy scripted --seed 42 --out ./runs/custom
```

- **严格区分三种回放模式**：
  - `python -m songbox replay` 仅**查看已保存的脱敏离线记录**（不重新执行 Wasm 工具或调用大模型）；
  - **确定性工具重执行**需要未脱敏的原始参数与原始种子（如分支 C 显式设置 `branch_seed_offset=None` 可完整复现分支 A 的 OTP 随机序列、账本、Outbox 与 BLAKE3 `state_hash`）；
  - **重新调用大模型**不属于离线 v0.1 范畴，需配置可用模型端点与预算。
- **分开报告自检/独立评测/分叉评测**：5 条 FinRisk 自检用例（`5/5` 匹配，`2/5` 业务通过）用于校验评测器准确性，**不是模型成功率**；同一父快照分叉出的条件分支与从头独立运行分开统计；外部对话历史与真实世界副作用不会随 Wasm 快照回滚。
- **自定义 YAML / Python 环境**：编译新环境或未缓存 Code Mode 脚本需要 MoonBit CLI（`moon`）；缺失时错误信息会明确列出缺失组件和安装命令。内置预编译 `.wasm` 环境无需编译器。

v0.1 负责人交付说明与真实失败分支对比记录详见 **[docs/DELIVERY_V0_1.md](./docs/DELIVERY_V0_1.md)**。

## 四层架构总览

```mermaid
flowchart TB
    subgraph L1["Layer 1: 宿主接入与协议桥接层 (Python / Go SDK)"]
        PY["Python SDK (PEP 561 Typed)<br/>SandboxPool · GRPOGroupRunner · VectorSandboxEnv · CodeMode · MCP"]
        GO["Go SDK (CGO, 全量对齐)<br/>Pool · MemFS/Outbox/Traj · CodeModeEngine · ForkN · EvaluateBatch · SBSN"]
    end

    subgraph L2["Layer 2: 运行时管控内核 (crates/songbox-core)"]
        AOT["AotCacheManager<br/>可变 Globals 自动导出 + can_fast_reset + .cwasm mmap"]
        POOL["缓存行对齐 HotWorker 池<br/>64分片 · 快速纯净重置 · 分块粘性 · PAR_STEP=16"]
        SNAP["TripletSnapshot 引擎<br/>Stamped CowChunk · Arc::get_mut 复用 · HostCtx::sync_from · SBSN v1"]
        BUS["确定性虚拟宿主总线<br/>逻辑时钟 · ChaCha8Rng · CoWMemFS(O(1)配额) · Arc&lt;str&gt; HTTP 桩 · Outbox"]
        GUARD["资源熔断与可观测性<br/>Fuel · 1ms Epoch · StoreLimits · 确定性批次轨迹 / OTel"]
        CM["CodeMode / MCP Bridge<br/>SKILL.md→策略/.mbti · 诊断蒸馏 · 预热 JIT 槽池 + 磁盘缓存"]
    end

    subgraph L3["Layer 3: 跨语言 ABI 桥接层"]
        FFI["crates/songbox-ffi (C-ABI / songbox.h)<br/>crates/songbox-py (PyO3 abi3-py39, Arena 与广播批量)"]
        MMIO["Core Wasm 64 KiB 保留区 MMIO 协议<br/>guest_alloc / init / step / verify / canonical_state"]
    end

    subgraph L4["Layer 4: MoonBit Guest SDK 与环境 (moonbit/)"]
        SDK["src/sdk & src/host_bus<br/>@sdk.json_* · >32KB 零拷贝溢出 + mem_fill · ComplianceDFA"]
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

1. **高密度零堆吞吐底座**：将业务状态机编译为 `.cwasm`（745.61 KB）并通过 `mmap` 共享只读代码页；将 64 位 Wasm 默认 4 GiB 虚拟地址预留收敛至 `2 MiB`；采用 **64 字节缓存行对齐 `AlignedWorkerSlot`**、**64 分片** `envs` / **16 分片** `snapshots`、**3 层槽位亲和**（**99.80%** 命中率）、**用户态快速纯净重置**（`AotArtifactInfo::can_fast_reset` 复用纯净 CoW 块并将膨胀内存收回 128 KiB）、调优后的 **`PAR_STEP_THRESHOLD = (threads * 8).max(16)`**（热常驻实测 **`145,483.8 steps/s`**，10k 轮转 **`111,086.0 steps/s`**）、大批量轮转 **`> 2 * num_workers` 分块粘性租约**、**`HostCtx::sync_from`**、宿主总线 `&str` 零分配借用与前置能力守卫 + 有界 **HTTP 桩原始请求 memo 缓存**（命中零堆分配且强校验策略）、Rust/PyO3/C-ABI/Go 全量预编码 **`step_batch_same_action` / `StepBatchSameAction`** 零分配广播，以及 MoonBit **`@sdk.json_*` 扫描器 + 4 字节 SWAR ASCII `json_scan_quoted_end_mem` / `json_skip_ws_mem` / `json_trim_ws_end_mem` / `scan_json_utf8_escapes_mem` / `write_json_escaped_utf8_mem` + `host_bus` `> 8 KiB` 堆回退 + `<= 256 KiB` 动态钉扎输入 `abi_alloc` + `> 32 KiB` 零拷贝溢出切片（覆盖 `escalate_to_compliance`、`submit_resolution`、引号膨胀 HTTP 桩、精简报错与零拷贝未知动作响应）及批量 `mem_fill` 清理 + 顶层单例 `live_fx`** — `guest_step` Fuel 压至 **`7,336`**（较初版降 **13.6×+**），`guest_verify` Fuel 压缩 **55.1×** 至 **`3,788`**，30 KiB 空白填充 JSON 维持 `128 KiB` 不膨胀，40 KiB 未知动作 Fuel 压降 **10.2×**（`12.82M` → **`1.25M`** 未优化），40 KiB 非 JSON 桩 Fuel 从 `>10M` 降至 **`787K`**（`wasm-opt -O3`，内存 **`262 KiB`**）！
2. **微秒级防 ABA 时间戳 CoW 与独享原地复用**：锁定 MoonBit `--target wasm`（编译期 Perceus 引用计数连续线性内存）；用单调递增 64 位时间戳 **`CowChunk<N>`** 取代裸指针比对（根绝分配器 ABA），全零块存为 `None`。当环境独享（`Arc::strong_count == 1`）时，`update_or_capture_clean_triplet()`（同时覆盖 **`SmallCowChunks` 与 `LargeCowPages`**）与 `write_memfs`/`drain_outbox` 通过 **`Arc::get_mut` 原地复用**，结合 `sync_pinned_host_ctx` 保留热槽位绑定并跳过 `refresh_clean_stamps` 对独享块的无效 `memcmp`；零分配原地 **`try_hash_canonical_guest_state`** 直喂二进制 `SBFK` v1 至 BLAKE3（**1.31M hashes/s** 单查 / **1.92M hashes/s** 缓存批量 / **120.7k/s** 冷批量）；支持 **BLAKE3 校验** `SBSN` v1 稀疏快照（`44.39 KB`，导出 `13.00 µs` / 导入 `15.37 µs`）。
3. **确定性总线与保持戳位的只读判题**：Core Wasm 默认零隐式权限，全部时间、随机流、`MemFS`（$O(1)$ 配额跟踪）、语义 HTTP 桩与仅哈希已提交游标的 Outbox 均由宿主显式注入（非零状态自动回滚未提交 Outbox）；启用 `preserve_number_repr=true` 使 JSON 与 MessagePack 统一拒绝浮点 `Int64` 数值，并将 1 字节正 fixint 提升为 `uint8`（`0xcc`）消除与 ASCII 字符的碰撞；`ComplianceDFA` 同内存分叉并立即短路剪枝违规分支；`evaluate()` 与 `state_hash()` 结束后仅修补脏堆块并保留热槽位绑定（**热 `10.0 µs` / 冷 `15.0 µs` `p50`**），而在轮转分块未命中场景保持干净块戳位并通过 `record_worker_hits_misses` / `record_verifies` 精确聚合遥测；`EvalOutcome` 原生暴露 `score` 与 `hard_gate_passed` 字段，RL 奖励循环无需反序列化 JSON。
4. **Code Mode 静态自愈、`wasm-opt` 与安全加固持久化 JIT 缓存**：`Schema`（含 OpenAI Strict 可空联合类型 `["string", "null"]` 与 `anyOf`/`oneOf` → `String?`）与 `SKILL.md`（`split_top_level_commas` 兼容单/双引号）直转 `.mbti`；自动扫描工作区 `pub fn`/`Type::method`/`struct`（支持单/多行 `mut`/`pub mut` 字段）/`enum`（含变体构造器与限定名 `Type::Variant` 纠错）/`pub const`/`pub let`/`pub typealias` 符号辅助 Levenshtein 纠错；多行诊断压缩为单行 `compact_prompt`；快照兜底原子执行，编译子进程具备 `max_script_bytes`（默认 `128 KiB`）、`env_clear()` 密钥隔离、有界 stdout/stderr 管道、拒绝软链以及进程组 `SIGKILL` 超时强杀 `compile_timeout_ms`（默认 `15 s`）；通过 `wasm-opt --all-features -O3` 优化并持久化 `<cache_dir>/skills/<hash>.wasm`（`0o700` 缓存目录、`0o600` `O_EXCL` 原子写入并拒绝软链 `.cwasm`），复用最多 16 个受 `can_fast_reset` 保护的 `WarmJitSlot`（裁剪非零区仅恢复脏块，实测 **`1.0 µs` `p50` / `1.0 µs` `p99`**）。
5. **Python / Go 全量四层对齐、声明式 YAML/Python 构建器、最小权限 `SKILL.md`、RL 适配器与 Harbor `ATIF-v1.6` 轨迹导出**：Fuel + 1 ms Epoch + `StoreLimits` 三重硬熔断（先读取 MMIO 输出再执行加固 Fuel/Epoch/Trap 的动态输入与溢出 `fn_free`，`reset_one` 提交前验证 eager 哈希）；**零外部依赖的声明式 YAML/JSON 与流式 Python `EnvBuilder` → 原生 MoonBit `.wasm` + `SKILL.md`**（支持 `python -m songbox.builder build ...`、`EnvBuilder.from_yaml()` 完整链式扩展、紧凑序列齐平子序列与 `|+`/`>+` 保留换行、多行块 `#` 保留、静态 + 运行期 `enum_values` 校验、绑定行后置 `compliance_gates`、`$memfs.<path>` 只读引用与初始化/判题 `$clock_ms`、`http_stub` `response_key` 结构化 JSON 直嵌、拒绝软链与临时文件原子重命名落盘、`warm_ws` 增量构建缓存、零堆直写 `write_canonical_to_mem`、`can_fast_reset == true`、同内存三层判题、`ComplianceDFA` 早剪枝、`SBFK` 哈希与 Go `BuildEnvWasm` / `ParseYAMLToJSON` / `RenderEnvSources`）；`VecDeque` $O(1)$ 轨迹环按 `[0..n]` 确定性批次顺序通过 `record_batch_trajectories` 刷入（配零 AST `extract_action_name`）+ 缓存 OTel Tracer；零开销 CoW 分叉感知的 **Harbor `ATIF-v1.6`** 标准轨迹导出（$O(1)$ `VecDeque` 轮次队列、共享 `Arc<str>` 初始化载荷、自动解包嵌套 `args`/`arguments` 至 `ToolCall.arguments`、并行批量与分块并行 JSONL 导出、状态变更自动清理过期 `last_eval`，严格遵守 `ConfigDict(extra="forbid")`，提供 `export_atif` / `export_atif_batch` / `save_atif` / `export_atif_jsonl`、`GRPOGroupRunner(..., record_atif=True)`、`VectorSandboxEnv(..., record_atif=True)` / `info["final_atif"]` 覆盖 `autoreset=True/False` 及 `info["final_turns"]`，以及 Go `ExportATIF` / `ExportATIFBatch` / `SaveATIF` / `ExportATIFJSON` / `ExportATIFJSONL`）；**Python 与 Go SDK 均支持** `SkillDir` 最小权限自动绑定（顶层 frontmatter 作用域隔离、行内 `#` 注释剥离、YAML 引号反转义、引号感知反引号 Schema 解析）、完整 MCP 2024-11-05（含 `$/` LSP 通知、未知通知静默抑制、单次请求 `epoch_deadline_ms` 墙钟超时熔断与 `meta.trap_kind`）、`ExportOpenAITools`、`ExportSkillMBTI`、`SchemaToMBTI` 及 `CodeModeEngine`，Go 校验全部 `json.Marshal` 错误并全量补齐 `Step`、`StepWithOptions`、`StepBatchWithOptions`、`StepBatchSameActionWithOptions`、`HandleMCPRPCWithOptions`、`RunScriptJITWithOptions`、`Telemetry`、`Metrics`、`ExportTrajectoriesJSONL`、`MemoryHash`、`ReadMemFS`、`WriteMemFS`、`DrainOutbox` 与 `DrainTrajectories`；Python 在 `memory_hash`/`write_memfs`/`drain_outbox` 释放 GIL，拓宽 PEP 561 缓冲类型注解（`bytes | bytearray | memoryview`），`step_batch` 对泛型迭代器按 `len(env_ids)` 截断并拦截短迭代器防 OOM 或静默截断，`GRPOGroupRunner` / `VectorSandboxEnv` 拒绝裸 `str`/`dict`/`bytes`，且 `VectorSandboxEnv(..., autoreset=True)` 保留各环境独立 `configs`。

## 实测基准（10,000 并发环境，2 vCPU）

完整数据与复现说明见 [benchmarks/results/benchmark_report.md](./benchmarks/results/benchmark_report.md) 与 [benchmarks/results/metrics.json](./benchmarks/results/metrics.json)（`.wasm` **129.15 KB** / `.cwasm` **745.61 KB**，`24` 个自动导出的可变 Globals）。

| 指标 | SongBox (实测, 2 vCPU, 8 slots) | Python MP + Pickle (16 进程实测；内存线性外推) | Docker 容器 (行业参考值) |
| --- | ---: | ---: | ---: |
| **10,000 并发环境总内存** | **168.1 MB (0.164 GB)**（实测） | 205.1 GB（由 16 进程外推） | 390.6 GB（参考值） |
| **单环境物理内存** | **17.22 KB (活跃) / 1.29 KB (空闲)**（实测） | 21.00 MB / 进程（实测） | 40.0 MB / 容器（参考值） |
| **16 GB 节点预估并发上限** | **974,467**（外推） | 780（外推） | 409（参考值） |
| **10,000 环境创建耗时** | **14.64 ms**（实测） | N/A | N/A |
| **5 轮 50,000 步全量 Rollout** | **0.450 s（111,086.0 steps/s，p50 13 µs）**（实测） | OOM（外推） | OOM（参考值） |
| **热常驻吞吐** | **145,483.8 steps/s（99.80% 命中率）**（实测） | 8,528.6 steps/s（实测） | 350 steps/s（参考值） |
| **已有快照上创建分支 (p50 / p99)** | **0.68 µs / 1.26 µs**（父快照在计时前已创建） | 65.07 µs / 225.79 µs（pickle+IPC） | 150,000 / 350,000 µs（CRIU 参考值） |
| **GRPO 批量分叉 (8,000 分支)** | **12.80 ms (1.600 µs/分支)**（实测） | N/A | N/A |
| **稀疏快照 `SBSN` v1 导出 / 导入** | **44.39 KB（`13.00 µs` / `15.37 µs` p50）**（实测） | N/A | N/A |
| **BLAKE3 `state_hash()` 吞吐** | **1.31M/s 单查 · 1.92M/s 批量 · 120.7k/s 冷批量**（实测） | N/A | N/A |
| **ComplianceDFA 早剪枝节省** | **31.25% 步数（300/800 Turn 1 剪枝）**（实测） | N/A | N/A |
| **同内存判题耗时 (热 / 冷 p50)** | **10.0 µs / 15.0 µs**（p99 `20 / 35 µs`） | 39.42 µs (IPC p50) | 1,200 µs（参考值） |
| **Code Mode JIT 缓存执行 (p50 / p99)** | **1.0 µs / 1.0 µs**（冷编译 `165.2 ms`） | N/A | N/A |

### 优化演进对比（同机 2 vCPU）

| 指标 | 初版基线 | Round 7 | Round 8 | **当前** | 累计提升 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 10,000 环境活跃 RSS | 1,316.2 MB | 152.7 MB | 150.3 MB | **168.1 MB (17.2 KB/env)** | **内存 ↓87.2%（7.8×）** |
| 10k 轮转 Rollout 吞吐 | 5,723.6 steps/s | 90,325.1 steps/s | 103,768.5 steps/s | **111,086.0 steps/s** | **19.4× 提速** |
| 热常驻吞吐 | — | — | 75,818.0 steps/s | **145,483.8 steps/s** | **较 Round 8 快 1.92×** |
| 单步指令消耗（Fuel） | ~100,000+ | 19,433 | 8,583 | **7,336** | **13.6×+ 缩减** |
| 判题指令消耗（Fuel） | ~208,573 | 3,673 | 3,673 | **3,788** | **指令数 ↓98.2%（55.1×）** |
| 冷批量 `state_hash()` | — | — | 182.4k/s | **120.7k/s** | **0.66× vs Round 8** |
| 同内存判题 `p50`（热 / 冷） | 144.0 / 167.0 µs | 4.0 / 7.0 µs | 7.0 / 7.0 µs | **10.0 / 15.0 µs** | **14.4× / 11.1× 提速** |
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
├── docs/
│   ├── ARCHITECTURE.md               # 详细架构设计、ABI 规范与不变量说明
│   └── DELIVERY_V0_1.md              # v0.1 负责人交付说明与真实失败分支对比记录
├── examples/
│   ├── ecommerce_refund_env.yaml     # 声明式 YAML 环境规范，一键编译为 MoonBit .wasm + SKILL.md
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

# 构建 MoonBit Wasm、Rust 内核与带平台 ABI 标签的 wheel（dist/songbox-0.1.0-cp39-abi3-linux_x86_64.whl）
make wheel

# 运行全部四套测试（MoonBit + Rust + Python + Go）
make test

# 运行端到端 Demo（768 条批量 GRPO 轨迹总耗时约 38 ms）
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
    record_atif=True,
    agent_name="songbox-grpo",
    model_name="policy-v1",
)
# 直接获取符合 Harbor ATIF-v1.6 规范的轨迹（在分支清理前完成导出）
atif_doc = groups[0].atif_trajectories[0]

# Gymnasium 风格向量化环境（支持 autoreset=True，在重置前捕获 info["final_atif"]）
vec = VectorSandboxEnv(pool, num_envs=16, max_turns=6, autoreset=True, record_atif=True)
obs, info = vec.reset()
obs, rewards, terminated, truncated, info = vec.step([...])
finished_atif = info.get("final_atif", {})
vec.close()

# 分布式 SBSN v1 稀疏快照导出/导入
[env_id] = pool.create_envs(1, base_seed=42)
snap = pool.snapshot(env_id)
blob = pool.export_snapshot(snap)  # 约 44 KB，附 32 字节 BLAKE3 校验
snap2 = pool.import_snapshot(blob)
pool.export_atif_jsonl([env_id], "trajectories.atif.jsonl", agent_name="songbox-agent")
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
	atifDoc, _ := pool.ExportATIF(siblings[0], &songbox.AtifExportOptions{AgentName: "go-agent"})
	fmt.Println("atif version:", atifDoc.SchemaVersion, "steps:", len(atifDoc.Steps))
	_, _ = pool.ExportATIFJSONL(siblings, "trajectories.atif.jsonl", &songbox.AtifExportOptions{AgentName: "go-agent"})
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

### 5. 声明式 YAML 与 Python `EnvBuilder` → 原生 MoonBit `.wasm` + `SKILL.md`

无需手写 MoonBit MMIO 胶水代码，直接用 YAML 或 Python 链式 API 声明状态表、工具、合规规则、目标断言与防误伤校验，自动编译为 100% 原生 MoonBit 线性内存 `.wasm`：

```bash
# CLI 一键构建（内容寻址缓存 + wasm-opt -O3）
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

## 开源许可

本项目采用 [MIT License](./LICENSE) 许可协议。
