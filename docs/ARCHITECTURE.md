# SongBox 架构设计白皮书

[English README](../README.md) | [简体中文 README](../README_zh-CN.md)

本文档详述 SongBox 的生态定位、五大技术破局设计、Core Wasm MMIO ABI 内存布局规范与分阶段演进路线。

---

## 1. 项目定位、生态卡位与能力边界

### 1.1 一句话定义

**SongBox** 是面向工具型 AI Agent 的**可分叉 Wasm 业务环境与 RLVR 评测引擎**（Guest 侧 MoonBit `--target wasm` 连续线性内存 + Host 侧 Rust / Wasmtime，向上暴露 Python `cp39-abi3` 与 Go C-ABI SDK）。演进顺序为：**自动化回归评测 → 快照后分支决策比较 → 强化学习（RLVR）**。

### 1.2 生态卡位

- **与 MoonBit 官方工具链互补**：官方已提供 `.mbtx` 单文件脚本、`mooncakes.io/skills` 技能规范及 `moonx` 本地启动器；SongBox 不重复造单机轮子，而是聚焦服务端生产控制面与强化学习（RLVR）集群中间件——进程内常驻池化调度、微秒级三元组状态分叉、确定性虚拟总线与同内存双层判题。
- **与 Docker / Firecracker 的边界**：明确不承接需要完整 Linux 内核、进程 Fork 或重型 C/C++ 编译链的任务（如 SWE-bench、OSWorld），也不自建训练集群或大型 Web 平台；专注多轮业务状态机仿真、可分叉决策对比、同内存合规/幻觉/附带误伤判题、受控业务编排脚本（`CodeMode`）与轻量 MCP 插件托管。

---

## 2. 五大核心痛点与底层破局机制

### 2.1 高密度吞吐底座（破局算力倒挂与内存墙）

- **AOT `.cwasm` 代码页共享与缓存加固**：`crates/songbox-core/src/aot_cache.rs` 按 `BLAKE3(engine_config_tag || instrumented_wasm)` 缓存编译产物，并强制缓存目录 `0o700`、`O_EXCL` `0o600` 临时文件原子落盘与 `symlink_metadata` 非软链/非组写校验；加载时使用 `Module::deserialize_file` 通过操作系统 `mmap` 在成千上万个逻辑实例间共享只读原生机器码页。
- **收敛 64 位 Wasm 4 GiB 虚拟地址预留**：`crates/songbox-core/src/worker.rs` 显式配置：
  - `memory_reservation(max_memory_bytes)`（默认 `2 MiB`）
  - `memory_guard_size(64 * 1024)`
  - `memory_reservation_for_growth(0)`
  从而在 `vm.overcommit_memory = 0` 的默认 Linux 内核限制下安全运行池化分配器，避免 `ENOMEM`。
- **热页常驻、64 分片表、无锁亲和调度与 1-Call MMIO 快路径**：
  - `envs` 拆分为 **64 分片** `RwLock<HashMap<...>>`（`(env_id as usize) & 63`），`snapshots` 拆分为 **16 分片**（`(snap_id as usize) & 15`）；`create_envs`、`fork_n` 与 `remove_envs` 均先按分片分桶再按序加锁批量操作，`remove_snapshot` 支持多轮 RL 扁平内存回收。
  - `WorkerPoolQueue` 采用 **64 字节缓存行对齐 `AlignedWorkerSlot`**（`#[repr(align(64))]`，封装 `busy: AtomicBool` + `pinned_env: AtomicU64` + `worker: Mutex<HotWorker>`），消除跨核伪共享；`SlotGuard::drop` 在释放锁前直接发布 `pinned_env` 消除冗余 `try_lock()`，并以 `busy.swap(false, Ordering::SeqCst)` 配合 `waiters` 兜底。调度遵循 **3 层确定性 `home = preferred_env_id % n` 亲和策略**（实测 8 槽位命中率 **99.80%**）。`reset_batch` 在 `len < PAR_RESET_THRESHOLD (4)` 时内联执行；`step_batch` / `step_batch_same_action` / `evaluate_batch` / 冷态 `state_hash_batch` 使用 **`PAR_STEP_THRESHOLD = (threads * 8).max(16)`**（避免 8 槽位热常驻与分组批撞上 Rayon 唤醒悬崖），并在 `len > num_workers * 2` 的大批量轮转场景下切换为 **分块粘性租约（Chunk-Sticky Worker Leasing）**——每块按 `chunk_len = (n / (threads * 4)).clamp(8, 256)` 仅获取一次 `HotWorker` 槽位并在块内顺序复用（保持 128 KiB 线性内存 L1d/L2 热驻并消除逐环境 CAS/Mutex 抖动）；非轨迹录制模式下 `step_batch` 通过 `TelemetryHub::record_batch_all(...)` 单次聚合计数器。PyO3 `step_batch` 自动识别同构 `[act] * N` / `(act,) * N` 广播并直走 `step_batch_same_action`（零 `spans`/`act_refs` 分配），异构批则打包进单一连续 **`arena: String` + `spans`**；C-ABI 同步提供接收裸 `*const u64` 指针的 `songbox_step_batch_same_action`（Go `StepBatchSameAction`）。
  - `HotWorker` 实例化时探测 `guest_alloc(8) == IN_BUF_BASE (0x0040)`：命中 SongBox 静态 MMIO 协议且载荷 `<= 16,320 B` 时，宿主直接写入 `0x0040` 并将 `guest_alloc + guest_step + guest_free` 3 次跨边界调用压缩为 **1 次 Wasm 调用**；超过 `16,320 B`（最高 `256 KiB`）时 `abi_alloc` 分配并钉扎 `overflow_in_pin`（`abi_reset_header` 不再误清零活跃输入缓冲，`abi_free` 通过 `mem_fill` 清理后释放），宿主先读取 MMIO 输出再刷新 Fuel/Epoch 执行 `guest_free`（失败按 Trap 回滚）。若 `guest_step` 返回溢出堆指针（`>= 0x10000`），宿主同样刷新 Fuel/Epoch 并校验 `i32` 范围后调用 `guest_free`，触发 Guest `clear_overflow_pins()`（以 Wasm `memory.fill` 先清零再释放 Perceus RC，并在正常 `< 32 KiB` 返回时同步清理未消费的 `overflow_arr_pin`）。模块满足 `AotArtifactInfo::can_fast_reset`（至多 1 个内存、无可变导入 Globals、无 tags/bulk-table/data-drop 指令）时，池初始化在槽位 0 捕获一份纯净三元组并用于用户态快速重置与 CoW 共享。Guest SDK (`src/sdk/ffi.mbt`) 提供可复用零堆 JSON 扫描原语 **`@sdk.json_*`**（含 4 字节 SWAR ASCII **`json_scan_quoted_end_mem` / `json_skip_ws_mem` / `json_trim_ws_end_mem`** 与 **`read_utf8_json_trimmed`** 避免空白填充载荷膨胀线性内存）、批量 `mem_fill`、`memory.copy` 版 `read_bytes_from_mem`、4 字节 SWAR ASCII 快跳的 RFC 3629 UTF-8 校验/转义原语 **`scan_json_utf8_escapes_mem` / `write_json_escaped_utf8_mem`** 与 `#borrow(lit)` 4 字节字对齐 `mem_eq_bytes`；`host_bus` 在 `> 8 KiB` 时支持堆缓冲回退，`emit_outbox_mem` 直接从线性内存发射 Outbox 载荷，`ComplianceDFA::new` 预分配 `milestones`（cap 6）/ `transitions`（cap 12），`finrisk_env` 将 `live_fx` 提升为顶层单例，且 `finrisk_core` 通过单遍无预扫融合 **`exec_step_mem`**（含 `> 32 KiB` 零拷贝 JSON/ASCII 溢出切片，覆盖 `escalate_to_compliance`、`submit_resolution`、引号膨胀 HTTP 桩、精简报错短接与零拷贝 `write_unknown_action_err_mem`——40 KiB 未知动作 Fuel `12.82M` → **`1.25M`** 未优化，40 KiB 非 JSON 桩从 `>10M` 降至 **`787K` Fuel** / **`262 KiB`**）与零堆 **`verify_to_mem` / `write_canonical_to_mem`**，将 `guest_step` Fuel 压至 **`7,336`**、`guest_verify` Fuel 压至 **`3,788`**（**55.1×** 缩减）。
  - `evaluate()` 与 `state_hash()` 在单次 `HotWorker` 借用内执行只读调用后，通过 `repin_after_readonly()` 仅修补脏堆块并恢复 Globals / 最小 `HostCtx` 字段（保留 `(env_id, generation)` 绑定与 `0x0000..0x10000` `ZERO_STAMP_SENTINEL` 前缀；轮转分块未命中路径通过 `try_compute_canonical_hash_for` / `call_verify_for` 保持干净块戳位并跳过独享块 `memcmp`，同时经 `record_worker_hits_misses` / `record_verifies` 精确聚合遥测）；`EvalOutcome` 直接提取原生 `score: f64` 与 `hard_gate_passed: bool`，免除 RL 奖励循环 GIL 下 `json.loads` 开销；`PySandboxPool::state_hash` 命中缓存时直接跳过 `py.allow_threads`，`state_hash_batch` 全命中时跳过 Rayon 调度并使用 64 字节 LUT `hex_hash`（单查 **1.31M/s** / 缓存批量 **1.92M/s** / 冷批量 **120.7k/s**）。
  - 配合 `loaded_small_stamps` / `loaded_page_stamps` 跳过未变块拷贝，并以 `zero_dirty_mmio()` 仅清零控制头与本步触碰的输入/输出区（仅在触发宿主总线回调时才擦除 `0x4000..0x8000`），规避高频 `madvise(MADV_DONTNEED)` 引发的 TLB Shootdown 与整页 `memset` 开销。
- **零双层 JSON 的原生 PyO3 对象与 GIL 释放**：`crates/songbox-py/src/lib.rs` 直接暴露 `#[pyclass]` 的 `StepOutcome` / `EvalOutcome`（`.response` / `.report` 通过 `OnceLock<Py<PyAny>>` 按需惰性解析），并在 `reset_batch`、`step_batch`、`fork_n`、`state_hash_batch`、`evaluate_batch`、`register_http_stub`、`handle_mcp_rpc` 与 Code Mode 路径复用 Rust 原生快速 JSON 编码器及 `py.allow_threads(...)` 多核并行执行；Go SDK 的 `Pool` 与 `CodeModeEngine` 通过 `sync.RWMutex` 防护并发 `Close()` 释放竞态。

### 2.2 微秒级三元组快照与分层 CoW 分叉（破局状态不可逆）

- **锁定 `--target wasm` 连续线性内存后端**：MoonBit 在该后端采用编译期 **Perceus 精确引用计数**，无后台追踪式 GC 线程，堆状态紧凑驻留在连续线性内存中，轮次边界调用栈自然归零。
- **自动导出全部未导出可变 Globals**：编译器通常将影子栈指针与分配器游标存放在未导出的可变 Wasm `Global` 中；`instrument_mutable_globals()` 在编译前利用 `wasmparser` + `wasm-encoder` 扫描 `ImportSection`、`GlobalSection` 与 `ExportSection`，将缺失导出的可变全局变量自动补充为 `__songbox_mut_global_{idx}`，确保快照与恢复 **100% 一致**（`finrisk_env.wasm` 共自动捕获 24 个可变 Globals）。
- **原子“三元组快照”契约 (`TripletSnapshot`)**：
  1. `MemorySnapshot`（单调时间戳 `CowChunk<N>` + 独享原地复用 + 无锁零块 CoW）：
     - 每个非零块封装为 `CowChunk<N> { stamp: u64, data: [u8; N] }`（全局单调 64 位版本戳，`ZERO_STAMP_SENTINEL = 1` 表示全零块），热槽位比对 `loaded_*_stamps` 彻底根绝堆分配器 ABA 问题；
     - `SmallCowChunks`（`<= 256 KiB`）：按 **4 KiB 子页**切片，全零块统一存为 `None`。当环境未被 `snapshot()`/`fork()` 共享（`Arc::strong_count == 1`）时，`exec_step_inner` 在加锁前释放本地 `prev_snap`，由 `update_or_capture_clean_triplet()` 通过 **`Arc::get_mut` 原地覆写脏块并递增 `stamp`**（零 `Vec`/`Box` 堆分配）；一旦共享则自动回退至 CoW 首差异块扫描拷贝。
     - `LargeCowPages`（`> 256 KiB`）：按 **64 KiB Wasm 页**切片，全零页同样存为 `None`，独享时同样通过 `Arc::get_mut` 原地覆写脏页并递增 `stamp`（免除每步 64 KiB 重分配），共享时复用 `Some(Arc<CowChunk<65536>>)` 指针实现零拷贝写时复制。
  2. `globals`：全部可变 Wasm Globals 镜像值（`I32` / `I64` / `F32` / `F64` / `V128`）。
  3. `HostCtx`：宿主侧逻辑时钟、`ChaCha8Rng` 随机流内部状态、`Arc<BTreeMap>` CoW 虚拟文件系统（$O(1)$ `memfs_bytes` 配额跟踪）、语义 HTTP 桩及仅对已提交游标参与哈希的事务 Outbox（非零状态返回时自动截断未提交 Outbox）。`HostCtx::sync_from()` 仅在 `Arc::ptr_eq` 为假时克隆共享只读单例，并在 `outbox` 为空时直接 `clear()` 保留容量，消除跨核原子 refcount 抖动。
- **分布式稀疏二进制快照 (`SBSN` v1)**：`TripletSnapshot::to_sparse_bytes()` / `from_sparse_bytes()` 跳过全部全零 4 KiB 块，编码非零块索引、可变 Globals、精确 `ChaCha8Rng` `(seed, stream, word_pos)`、`MemFS` 与已提交 `Outbox`，尾部附 **32 字节 BLAKE3 完整性校验**；跨池导入时强校验魔数、版本、校验和、`max_memory_bytes`、`exported_mut_globals` 数量与策略配额，并暴露于 Python `export_snapshot`/`import_snapshot` 与 C-ABI/Go `ExportSnapshot`/`ImportSnapshot`（`44.39 KB`，导出 `13.00 µs` / 导入 `15.37 µs` p50）。
- **按需惰性 $O(1)$ 状态去重与二进制 `SBFK` v1 编码**：`guest_canonical_state()` 通过 `write_canonical_to_mem` 直写定长前缀分帧二进制（头 `"SBFK" + v1`，`i32_le` / `i64_le` / UTF-16LE `memory.copy`），宿主 `try_hash_canonical_guest_state` 直接对线性内存切片执行零分配原地 BLAKE3 哈希。`TripletSnapshot` 使用 `OnceLock<[u8; 32]>` 惰性缓存 `canonical_state_hash` 与 `raw_memory_hash`（默认 `eager_state_hash = false`；启用时在 `write_memfs`、`drain_outbox` 与 `import_snapshot` 后立即预热并经 `sync_pinned_host_ctx` 保留热钉，`reset_one` 在提交状态前校验 eager 哈希），冷态批量 `state_hash_batch()` 实测 **120.7k hashes/s**，缓存态读取达 **1.31M/s 单查 / 1.92M/s 批量**；同时提供 `step_transactional()` 在 Trap 或协议错误时微秒级原子回滚至步前快照。

### 2.3 确定性虚拟宿主总线与同内存双层判题

- **确定性总线 (`crates/songbox-core/src/host_bus.rs`)**：Core Wasm 默认无文件、网络、时钟或随机源权限，宿主显式注入：
  - `host_clock_now_ms()`：单调递增逻辑时钟（杜绝物理时钟抖动干扰 `pass^k`）。
  - `host_random_u64()`：可锁死种子、可随分支 `reseed_branch()` 的 `ChaCha8Rng`。
  - `host_fs_read` / `host_fs_write`：基于 `Arc::make_mut` 的 CoWMemFS（随分叉/回滚同步）。
  - `host_http_call`：语义 HTTP 录制桩（宿主总线零分配借用 `&str`，`HashMap` + 有界原始请求 memo 缓存命中零堆分配且强校验 `CapabilityPolicy`，底层以 `Arc<str>` 共享返回），对请求 JSON 递归排序键名并自动剥离 `request_id`、`trace_id`、`timestamp`、`nonce` 等瞬态字段。
  - `host_emit_effect`：带 `committed_outbox_cursor` 提交游标的事务 Outbox 缓冲，未提交步骤回滚时自动截断。
- **同内存判题底座 (`moonbit/guest-sdk/src/sdk/`)**：
  - 将 `ComplianceDFA` 过程合规有限状态自动机与 `finrisk_core` 业务状态机编译进同一模块线性内存；分叉时自动同步合规里程碑与违规记录，违规（如跳过 `verify_kyc` 或高风险账户未升级却试图解冻）当场置位 `prune_branch = true` 短路剪枝。
  - 终态判题 (`guest_verify`) 依次校验：过程合规门禁 (`R1`–`R3`)、目标达成、旁观账户零附带误伤（Collateral Damage）与反幻觉门禁（`R4`：声称结果必须与真实账本状态完全一致）。仅当全部硬门禁通过后才填充 `soft_judge_slice` 供按需软性评分。

### 2.4 Code Mode 四步静态自愈流水线

实现位于 `crates/songbox-core/src/codemode.rs` 与 `sdk/python/songbox/codemode.py`：

1. **契约高密度注入**：`schema_to_mbti()` 将冗长 JSON Schema / MCP Tool 列表转换为极简 `.mbti` 签名与强类型桩函数，大幅压缩上下文 Token。
2. **常驻热检与报错蒸馏**：基于预热的 `moonbit/codemode-workspace/` 调用 `moon check --target wasm --output-json`，解析 NDJSON 结构化诊断并用 Levenshtein 编辑距离在已知符号表中模糊匹配拼写错误（如 `balnce_cents` → `did you mean balance_cents?`），同时为类型不匹配、`match` 漏分支（`Partial match` / `missing case`）、`Option` 与未处理 `raise` 受检错误生成高密度纠错提示，压缩为几十 Token。
3. **快照兜底的原子执行**：`run_atomic_workflow()` 在静态检查通过后先对环境拍下 `TripletSnapshot`，再执行 JIT 模块与工具调用序列；任一环节失败或触发违规即刻无损回滚。
4. **动态脚本跨进程池化 JIT 晋升与编译子进程加固**：`CodeModeEngine` 使用 32 槽位 `PoolingAllocationConfig`（`linear_memory_keep_resident = 128 KiB`）、自动扫描工作区 `pub fn`/`struct`/`enum`（含变体构造器与限定名）/字段/`const`/`let`/`typealias` 符号、按规范路径跨实例共享的工作区互斥锁、预构建并共享的空导入 `jit_linker`、后台 1ms `EpochTicker` 看门狗、编译前 `max_script_bytes`（默认 `128 KiB`）与软链 `script.mbt` 拒绝、`env_clear()` 环境变量白名单隔离、有界 stdout/stderr 管道与进程组 `SIGKILL` `compile_timeout_ms`（默认 `15 s`）、编译期自动尝试 `wasm-opt --all-features -O3`（超时 `5 s`），并将相对 `workspace_dir`/`moon_bin`/`moon_home` 规范化为绝对路径；验证通过的脚本写入进程内 `skill_cache`（最多缓存 16 个受 `can_fast_reset` 保护并裁剪非零区仅恢复脏块的 `WarmJitSlot`）与 `0o700`/`0o600` 加固的持久化 `<cache_dir>/skills/<hash>.wasm` 磁盘缓存（实测 **`1.0 µs` `p50` / `1.0 µs` `p99`**）；`check_and_distill` 与 `run_atomic_workflow` 均优先命中该缓存，使已晋升技能在无 `moon` 推理节点上单遍零开销运行。

### 2.5 多租户 MCP 插件细粒度隔离与可观测性

- **最小权限自动绑定**：`CapabilityPolicy` 显式控制时钟、随机源、MemFS 配额、允许访问的 HTTP 前缀及 Outbox 上限；`SkillPackage::to_capability_policy()` 从 `SKILL.md` frontmatter 自动推导最小权限（`SandboxPool(..., skill_dir=...)` 一键绑定），`to_mbti()` 支持从 `SKILL.md` 直转极简 `.mbti` 接口签名。
- **完整 MCP 2024-11-05 协议兼容**：`SandboxPool::handle_mcp_rpc` 缓存 `Arc<SkillPackage>` 与预序列化 Schema JSON，完整支持 `initialize`、`ping`、`notifications/*`（`serve_stdio` 对无 `id` 通知静默处理）、`tools/list`、`tools/call` 与 JSON-RPC 批数组。
- **三重算力熔断**：
  1. `consume_fuel(true)`：每步精确指令步数计费，死循环在 `OutOfFuel` 时安全 Trap。
  2. `epoch_interruption(true)`：后台 1 ms 定时器线程驱动墙钟超时 `EpochTimeout`。
  3. `StoreLimitsBuilder::new().memory_size(...)`：线性内存页硬上限拦截内存炸弹。
- **OpenTelemetry、确定性轨迹环、Harbor `ATIF-v1.6` CoW 轨迹追踪与 RL 训练适配器**：`crates/songbox-core/src/telemetry.rs` 集成 `opentelemetry_sdk 0.27`（缓存 `Tracer` + Metrics），使用 `VecDeque` 环形 `TrajectoryRecord` 缓冲区通过 `record_batch_trajectories` 按 `[0..n]` 确定性批次顺序刷入（配合零 AST `extract_action_name`）并导出 JSONL；`crates/songbox-core/src/atif.rs` 与 `SandboxPool` 实现零开销开关（仅当 `max_trajectory_records > 0` 时分配，默认关闭时共享空 `empty_atif_turns`）、分叉写时复制感知（`Arc<VecDeque<Arc<AtifTurnRecord>>>` + `Arc::make_mut` 在分支发散时仅克隆指针队列，回滚同步截断并清除 `last_eval`）的 **Harbor `ATIF-v1.6`** 标准轨迹导出，自动解包单键嵌套 `args`/`arguments` 至 `ToolCall.arguments`，大批量 `export_atif_jsonl` 按 256 条分块并行序列化并保序流式落盘，严格满足 Pydantic `ConfigDict(extra="forbid")` 约束（`ToolCall` 与 `ObservationResult` 不输出 `extra`，非 `agent` 步不包含 `tool_calls`/`observation`，ISO-8601 UTC 时间戳取自确定性逻辑时钟，非对象/畸形动作安全包装为 `{"_raw": ...}`，执行遥测与 `guest_verify` 得分写入 `Step.extra` 与 `FinalMetrics.extra`）。Python SDK 在 `sdk/python/songbox/rl.py` 提供 `GRPOGroupRunner`（支持 `record_atif=True`，在 `cleanup_branches` 回收前完成导出并将 `grpo_reward`/`grpo_advantage`/`pruned` 写入 `final_metrics.extra`；`rollout_batch_groups` 即时回收暂存 `root_ids`、异常必清理、仅重置差异配置槽位）及支持 `autoreset=True` 与 `record_atif=True`（在重置前写入 `info["final_atif"]` 与 `info["final_turns"]`，并暴露 `export_atif`）的 `VectorSandboxEnv`，并提供完整示例 `examples/verl_grpo_pipeline.py`；C-ABI 与 Go SDK 全量对齐 `Step`、`StepWithOptions`、`StepBatchWithOptions`、`StepBatchSameActionWithOptions`、`HandleMCPRPCWithOptions`（含 `meta.trap_kind`）、`RunScriptJITWithOptions`、`Telemetry`、`Metrics`、`ExportTrajectoriesJSONL`、`ExportATIF`、`ExportATIFBatch`、`SaveATIF`、`ExportATIFJSON`、`ExportATIFJSONL`、`PoolConfig.SkillDir`、`ExportOpenAITools`、`ExportSkillMBTI`、`SchemaToMBTI`、`CodeModeEngine`、`ForkN`、`EvaluateBatch`、`RegisterHTTPStub`、`MemoryHash`、`ReadMemFS`、`WriteMemFS`、`DrainOutbox`、`DrainTrajectories`、`SnapshotStats`、`RemoveEnv(s)`、`RemoveSnapshot`、`ExportSnapshot` 与 `ImportSnapshot`。

---

## 3. Core Wasm 64 KiB MMIO 线性内存 ABI 规范

在 `moonbit/guest-sdk/src/finrisk_env/moon.pkg` 中配置 `"heap-start-address": 65536`（`0x10000`），`"memory-limits": { "min": 2, "max": 16 }`（初始 128 KiB，上限 1 MiB）。第 0 页（`0x0000..0x10000`）专供 ABI 通信，宿主在每轮读取结果及 `guest_canonical_state` 后立即清零该区，避免瞬态请求/响应污染快照：

| 地址区间 | 长度 | 用途说明 |
| --- | ---: | --- |
| `0x0000 .. 0x0040` | 64 B | 控制头寄存器：`0x00` Magic (`0x53424F58` `"SBOX"`)、`0x04` Version (`1`)、`0x08` Alloc Cursor、`0x10` Out Ptr、`0x14` Out Len、`0x18` Last Status (`0`=Ok, `1`=DomainErr, `2`=ComplianceViolation, `3`=ProtocolErr)、`0x1C` Prune Flag |
| `0x0040 .. 0x4000` | 16,320 B | Guest 输入 Scratch 缓冲区（JSON / MessagePack 载荷） |
| `0x4000 .. 0x6000` | 8,192 B | 宿主总线请求 / 路径 / Key 缓冲区 |
| `0x6000 .. 0x8000` | 8,192 B | 宿主总线响应缓冲区 |
| `0x8000 .. 0x10000` | 32,768 B | Guest 输出 Scratch 缓冲区 |
| `0x10000 ..` | 动态 | MoonBit 静态数据段与 Perceus 托管堆 |

### 导出函数签名

- `guest_alloc(size: i32) -> i32`
- `guest_free(ptr: i32, size: i32) -> ()`
- `guest_init(ptr: i32, len: i32) -> i32`
- `guest_step(ptr: i32, len: i32) -> i32`
- `guest_verify(ptr: i32, len: i32) -> i32`
- `guest_canonical_state() -> i32`

### 宿主导入签名（module: `"songbox"`）

- `host_clock_now_ms() -> i64`
- `host_random_u64() -> i64`
- `host_fs_read(path_ptr: i32, path_len: i32, out_ptr: i32, out_cap: i32) -> i32`
- `host_fs_write(path_ptr: i32, path_len: i32, data_ptr: i32, data_len: i32) -> i32`
- `host_http_call(req_ptr: i32, req_len: i32, out_ptr: i32, out_cap: i32) -> i32`
- `host_emit_effect(topic_ptr: i32, topic_len: i32, data_ptr: i32, data_len: i32) -> i32`

---

## 4. 分阶段路线图与后续演进

- **Phase 1（已完成）**：宿主池化内核、可变 Globals 插桩、分层 CoW 三元组快照、`state_hash`、Fuel/Epoch/内存熔断、Python PyO3 与 Go C-ABI 绑定、MoonBit Guest SDK 与同内存双层 Verifier。
- **Phase 2（已完成）**：对标 `tau-bench` 的 `finrisk_env` 金融风控环境、10,000 并发环境实测脚本、干净 `spawn` Python 多进程基线对比、SVG 图表与 Markdown 基准报告。
- **Phase 3（已完成）**：`Schema → .mbti` 桥接、常驻 `moon check --output-json` 诊断蒸馏、原子快照执行、`.cwasm` JIT 晋升缓存、MCP JSON-RPC 2.0 Server、OpenTelemetry SDK + JSONL 轨迹导出、零开销 CoW 分叉感知 Harbor `ATIF-v1.6` 标准轨迹导出（$O(1)$ `VecDeque` 轮次队列、共享 `Arc<str>` 初始化载荷、自动解包嵌套 `args`/`arguments`、并行批量与 256 条分块并行流式 JSONL 导出、状态变更自动清理过期 `last_eval`），以及零外部依赖的声明式 YAML/JSON 与流式 Python `EnvBuilder` → 原生 MoonBit `.wasm` + `SKILL.md` 构建器（`crates/songbox-core/src/env_builder.rs` `songbox-env-builder-v7`、紧凑序列齐平子序列与 `|+`/`>+` 保留换行、块标量字面 `\t` 保留、`STATUS_PROTOCOL_ERR` 零 `ComplianceDFA` `step_idx` 漂移、CRLF `SKILL.md` 清洗与 `Int64` `Add`/`Sub` 溢出原子回滚 `ARITHMETIC_OVERFLOW`、`warm_ws` 增量构建缓存、拒绝软链与原子重命名输出/缓存写入、零堆 `write_canonical_to_mem`、`$memfs.<path>` 只读引用与初始化/判题 `$clock_ms`、`http_stub` `response_key` 结构化 JSON 直嵌、绑定行后置 `compliance_gates`、静态 + 运行期 `enum_values` 校验、`sdk/python/songbox/builder.py`、CLI `python -m songbox.builder`、C-ABI `songbox_build_env_wasm` / `songbox_parse_yaml_to_json` / `songbox_render_env_sources` 与 Go `BuildEnvWasm` / `ParseYAMLToJSON` / `RenderEnvSources` 全栈对齐）。
- **后续性能优化方向**：
  - 按需扩展标准 Wasm Component Model / WIT 适配器以对接更多生态组件。
  - 探索将 `VectorSandboxEnv` / `GRPOGroupRunner` 直接对接 veRL / OpenRLHF 分布式训练脚本的端到端示例。
