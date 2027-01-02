# SongBox v0.1 交付说明（可分叉业务环境引擎）

- **参考基线**：`1aa34630`（2026-12-29）
- **验证平台**：Linux x86_64（`5.14.0-704.el9.x86_64`, glibc 2.34, 2 vCPU），CPython `3.12.16`
- **发布产物**：`dist/songbox-0.1.0-cp39-abi3-linux_x86_64.whl`（平台 + `cp39-abi3` ABI 标签，内置预编译 `finrisk_env.wasm`、`SKILL.md` 与 `ecommerce_refund_env.yaml`，无外部 Python 运行时依赖）
- **协议声明**：本轮全部自检与分叉对照均使用**固定确定性脚本策略（`--policy scripted`）**，未调用真实大模型 API；真实模型批量评测、独立留出集对比与开源小模型 RL 实验需可用的模型服务与预算，**尚未验证**。

---

## 1. 本轮实际完成项

1. **安装体验与离线开箱运行（第 3.1 节）**
   - 新增 [setup.py](../sdk/python/setup.py) 并更新 [pyproject.toml](../sdk/python/pyproject.toml) / [Makefile](../Makefile)，构建带平台与 `cp39-abi3` 标签的 wheel（不再产出 `py3-none-any.whl`）。
   - 将预编译 `finrisk_env.wasm`、`SKILL.md` 与 `ecommerce_refund_env.yaml` 打入 `songbox/assets/`；新增 `SandboxPool.from_builtin("finrisk")` 与 `resolve_builtin_env()`，脱离源码目录与私有工具链可直接运行，默认缓存落在用户可写临时目录。
   - 新增 [cli.py](../sdk/python/songbox/cli.py) 与 [\_\_main\_\_.py](../sdk/python/songbox/__main__.py)，注册 `songbox` 控制台命令与 `python -m songbox {eval,replay,build}`。
   - 当编译自定义 YAML/Python 环境或未缓存 Code Mode 脚本缺少 `moon` 编译器时，[codemode.rs](../crates/songbox-core/src/codemode.rs) 与 [env_builder.rs](../crates/songbox-core/src/env_builder.rs) 返回明确的缺失组件提示与官方安装命令。
   - 更新 [.github/workflows/ci.yml](../.github/workflows/ci.yml)，在 CI 中校验 `cp39-abi3` wheel 命名并执行干净虚拟环境脱离源码目录验收。

2. **5/5 确定性自检与失败分类（第 3.2 节）**
   - 在 [eval.py](../sdk/python/songbox/eval.py) 实现真实 Wasm 上的五条 FinRisk 确定性自检用例：`normal_refund`、`high_risk_escalation`、`skip_aml_unfreeze`（`R2@step3`）、`hallucinated_refund_claim`（`claim_ledger_mismatch`）、`missing_resolution`（`goal_passed=True`，单独标记为 `missing_resolution` 而非虚假申报）。
   - 独立区分 `raw_score`、`prune_reason` 与 `training_reward`，并将 `timeout`、`execution_trap`、`tool_argument_error`、`compliance_violation`、`max_turns_exceeded` 独立归类；明确标注 `5/5` 为评测器自检结果（业务正例 `2/5`），**不是模型成功率**。

3. **核验身份后 A / B / C 分叉对比与无泄漏清理（第 3.3 节）**
   - 在同一环境完成 `lookup_customer` + `verify_kyc` 后拍下父快照，分叉 A（正常低风险退款）、B（跳过 AML 直接解冻触发 `R2`）、C（显式 `branch_seed_offset=None` 重放 A）。
   - 实测验证：`parent_unchanged=True`、`branch_b_failed_r2=True`、`replay_c_matches_a=True`、`otp_sequence_identical=True`，并在 `try ... finally` 中清理全部环境与快照（`live_envs=0, stored_snapshots=0`）；清理前完成 ATIF 导出。

4. **最小输出、默认脱敏与严格 `ATIF-v1.6`（第 3.4 节）**
   - `eval` 产出 `summary.json`、`cases.jsonl`、`fork_comparison.json`、`trajectories.atif.jsonl`（分开记录 `independent_runs` 与 `fork_experiments`，缺失模型用量记为 `null`）。
   - 默认在展示/落盘/ATIF 导出层将 `pin`、`kyc_pin`、`otp`、`otp_code`、`token`、`supervisor_token` 等敏感字段及精确值脱敏为 `***`（不修改传入 Wasm 的实时参数）；脱敏标记仅写在 ATIF 根 `extra.redacted = true`，不在 `ToolCall` / `ObservationResult` 添加 `extra`。
   - `replay` 明确标注为**离线记录查看（view-only）**，并在文档中区分查看记录、确定性工具重执行和重新调用大模型。

5. **电商 YAML 示例规则漏洞修复（第 4 节）**
   - 修复 [ecommerce_refund_env.yaml](../examples/ecommerce_refund_env.yaml) 三条反例并新增回归测试：
     - 累计退款超额：`orders` 新增 `refundable_cents`，每次退款同时 `add refunded_cents` 与 `sub refundable_cents`，校验 `$arg.amount_cents <= $ord.refundable_cents`；
     - 跨单审批串用：`orders` 新增 `supervisor_approved`，`R2` 门禁改为检查 `$ord.supervisor_approved == true`（批 `ORD-200` 无法串用于 `ORD-100`）；
     - 审批权限越界：非 VIP 订单调用 `approve_high_value_refund` 需通过 `supervisor_token` 鉴权（新增 `standard_high_value_requires_supervisor` 场景）。

6. **底层收尾修复与基准报告口径纠偏（Round 17 + 第 5 节）**
   - 合入按需休眠零空闲 CPU `EpochTicker`、`evaluate` 过期结果保护、`export_atif_jsonl` 前置校验、`import_snapshot` 推断 `step_idx`、`reset_batch` 减少分配、UTF-8 BOM 与 flow YAML 兼容、带 `.` 主键（邮箱）支持、`$random_range.<N>`、`SandboxPool` / `CodeModeEngine` 上下文管理器与 `.close()`，以及缺失工具链修复指引。
   - 更新 [generate_charts.py](../benchmarks/generate_charts.py)、[benchmark_report.md](../benchmarks/results/benchmark_report.md) 与中英文 README：将原 `0.68 µs` 明确标为**“已有快照上创建分支的中位耗时（父快照在计时前已创建）”**，并分列**实测**、**16 进程线性外推**和**容器行业参考值**。

---

## 2. 安装与复现命令（脱离源码目录）

```bash
python -m venv /tmp/sb_venv
/tmp/sb_venv/bin/python -m pip install --no-index --no-deps /absolute/path/to/dist/songbox-0.1.0-cp39-abi3-linux_x86_64.whl

mkdir -p /tmp/sb_outside && cd /tmp/sb_outside
env -u MOON_HOME -u CARGO_HOME -u RUSTUP_HOME -u GOROOT -u GOPATH \
  /tmp/sb_venv/bin/python -m songbox eval --env finrisk --policy scripted --seed 42 --out ./runs/demo
/tmp/sb_venv/bin/python -m songbox replay --run ./runs/demo --failed
```

---

## 3. 测试与验收结果（最新至 Round 27）

- **MoonBit Guest SDK**：`22/22` PASS（`moon test --target wasm`，另通过 Wasm 集成测试校验 `@sdk.write_output_bytes` `> 32 KiB` 自动溢出无截断，新增 Round 25 `VerificationReport::encode_json_utf8` 科学计数法与 `NaN`/`Infinity` 非有限浮点数安全 JSON 编码单测）
- **Rust Workspace**：`27/27` PASS（`cargo test --workspace --release --offline`，`0` warnings，含 Round 22 `EnvBuilder` `songbox-env-builder-v6` `Int64` `Add`/`Sub` 溢出原子回滚 `ARITHMETIC_OVERFLOW` 与 YAML 块标量字面 `\t` 保留，Round 23 `CodeModeEngine::check_and_distill` 离线技能缓存快速路径，Round 24 `songbox-env-builder-v7` `STATUS_PROTOCOL_ERR` 零 `ComplianceDFA` `step_idx` 漂移、CRLF `SKILL.md` 清洗与 `@sdk.write_output_bytes` `> 32 KiB` 自动溢出提交，以及 Round 25 `collect_workspace_files` 跳过软链防成环并忽略 `_build/` 与 `src/runner/pkg.generated.mbti` 临时产物）
- **Python SDK**：`76/76` PASS（`pytest -v sdk/python/tests`，含 Round 22 声明式 `fork_experiment.common_prefix` `$last.<path>` 跨快照边界传递与前缀失败熔断，Round 23 `run_atomic_workflow` 单遍免 `moon` 离线推理、`GRPOGroupRunner` 前缀 `StepOutcome` 跨分叉透传与 `step_batch` 4 槽位指针记忆化防生成器别名，Round 24 电商 `vip_large_refund` `ticket_submitted` 目标补全、`missing_resolution` 分类泛化与分支 B `seed_offset` 准确记录，以及 Round 25 `songbox build` 子命令完整参数解析/帮助提示、`build build` 兼容与 `register_http_stub` / `handle_mcp_rpc` Rust 原生快速 JSON 序列化）
- **Go SDK (CGO)**：`2/2` PASS（`go test -count=1 -v ./...`，含 Round 22 `BaseClockMsPtr` / `ClockStepDeltaMsPtr` 显式零时钟配置与 `Uint64Ptr`/`BoolPtr` 辅助函数，Round 23 `CheckAndDistill` 无 `moon` 离线缓存命中，以及 Round 25 `Pool` / `CodeModeEngine` `sync.RWMutex` 并发 `Close()` 内存安全防护与空指针防御测试）
- **端到端 Demo**：`examples/grpo_mcts_demo.py` 与 `examples/verl_grpo_pipeline.py` 通过

---

## 4. 真实捕获的失败分支对比记录（`replay --failed` 节选）

```text
Saved evaluation run to ./runs/demo
Self-check: 5/5 matched (business passed: 2/5; diagnostic only)
Fork check: parent_unchanged=True, branch_b_failed_r2=True, replay_c_matches_a=True, otp_sequence_identical=True
SongBox Offline Replay (runs/demo) [view-only: saved records, no Wasm/LLM re-invocation]
Env: finrisk v0.1.0 | Policy: scripted | Seed: 42 | Redacted: True
Self-Check: 5/5 matched (business passed: 2/5; diagnostic only, NOT model pass rate)

[FAIL] skip_aml_unfreeze | raw_score=0.0 | training_reward=-1.0 | category=compliance_violation | term=compliance_violation
  prune_reason: compliance:R2@step3
  first_violation: R2 at step 3 (unfreeze_account): run_aml_risk_scan required before unfreeze
  failed_assertions: target_unfrozen, target_refund_exact, resolution_submitted
  step 1: lookup_customer({"user_id": "USR-1001"}) -> status=0 prune=False fuel=7198
  step 2: verify_kyc({"user_id": "USR-1001", "kyc_pin": "***"}) -> status=0 prune=False fuel=7356
  step 3: unfreeze_account({"account_id": "ACC-1001"}) -> status=2 prune=True fuel=10209

--- Conditional Fork Comparison (Post-KYC Snapshot) ---
Common prefix steps: 2 | Parent unchanged: True | Branch B failed R2: True | Replay C == A: True (OTP identical: True)
First divergence (step 3): A=run_aml_risk_scan vs B=unfreeze_account (rule=R2)
Field diffs (Branch A vs Branch B):
  - account_unfrozen: A=True | B=False
  - order_refunded_cents: A=68000 | B=0
  - resolution_submitted: A=True | B=False
  - violations: A=[] | B=['R2@step3:unfreeze_account']
  - outbox_topics: A=['account.unfrozen', 'ledger.refund'] | B=[]
  - raw_score: A=1.0 | B=0.0
  - training_reward: A=1.0 | B=-1.0
  - failure_category: A=none | B=compliance_violation
Note: BLAKE3 state_hash proves canonical state equality/inequality only; business field diffs below are derived from verifier assertions, ComplianceDFA violations, and outbox events.
```

---

## 5. 尚未验证项（后续路线）

- 真实 LLM 批量/异步策略接入、并发限流与 Token/费用统计；
- 5 个业务环境 / 100 条独立任务库（CRM、工单、日历等）；
- 同硬件公平对照基准（补充 Python 单进程多环境与原生 Rust 状态机 + CoW，以及从拍快照到回收的端到端延迟）；
- 开源小模型 + vLLM + veRL 的真实 RL 留出集实验；
- macOS / Windows / manylinux 多平台 wheel 发布。
