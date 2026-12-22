from pathlib import Path
from songbox import CodeModeEngine, McpSandboxServer, SandboxPool, SkillPackage

ROOT = Path(__file__).resolve().parents[3]
WASM_PATH = ROOT / "moonbit/guest-sdk/target/wasm/release/build/finrisk_env/finrisk_env.wasm"
SKILL_DIR = ROOT / "moonbit/guest-sdk/src/finrisk_env"
CODEMODE_WS = ROOT / "moonbit/codemode-workspace"
MOON_BIN = ROOT / ".toolchains/moon/bin/moon"


def test_schema_to_mbti_token_compression():
    tools = [
        {
            "name": "get_account",
            "description": "Retrieve account summary and current freeze status",
            "input_schema": {
                "type": "object",
                "properties": {
                    "account_id": {"type": "string", "description": "Customer account identifier"},
                    "include_orders": {"type": "boolean", "description": "Include recent orders"},
                },
                "required": ["account_id"],
            },
            "returns": "AccountInfo?",
        },
        {
            "name": "issue_refund",
            "description": "Refund an order in integer cents",
            "input_schema": {
                "type": "object",
                "properties": {
                    "account_id": {"type": "string", "description": "Customer account identifier"},
                    "amount_cents": {"type": "integer", "description": "Amount to refund in cents"},
                },
                "required": ["account_id", "amount_cents"],
            },
            "returns": "Result[String, String]",
        },
    ]
    gen = CodeModeEngine.schema_to_mbti("songbox/finrisk", tools)
    assert gen["compression_ratio"] > 2.5
    assert "fn get_account(account_id: String, include_orders: Bool?)" in gen["mbti"] or \
           "include_orders: Bool?" in gen["mbti"]


def test_codemode_warm_check_distill_self_heal_and_jit_cache(tmp_path):
    cm = CodeModeEngine(
        CODEMODE_WS,
        cache_dir=tmp_path / "cm_cache",
        moon_bin=str(MOON_BIN),
        moon_home=str(ROOT / ".toolchains/moon"),
    )
    buggy_script = """///|
#export_name("skill_run")
pub fn skill_run(seed : Int32) -> Int32 {
  match @tools.get_account("ACC-1001") {
    Some(acc) => acc.balnce_cents.to_int() + seed
    None => -1
  }
}
"""
    fixed_script = """///|
#export_name("skill_run")
pub fn skill_run(seed : Int32) -> Int32 {
  match @tools.get_account("ACC-1001") {
    Some(acc) => acc.balance_cents.to_int() + seed
    None => -1
  }
}
"""

    def fixer(_src, diag):
        assert diag.error_count >= 1
        assert "balance_cents" in diag.compact_prompt
        assert diag.estimated_tokens < 60
        return fixed_script

    exec1, history = cm.self_heal_loop(buggy_script, fixer, param=7)
    assert len(history) == 2
    assert history[0].ok is False
    assert history[1].ok is True
    assert exec1.ok is True
    assert exec1.cache_hit is False
    assert exec1.return_value == 120007

    # Second call hits precompiled `.cwasm` cache -> microsecond invocation!
    exec2 = cm.run_script_jit(fixed_script, param=25)
    assert exec2.ok is True
    assert exec2.cache_hit is True
    assert exec2.return_value == 120025
    assert exec2.exec_us < 10_000
    assert exec1.compile_ms * 1000.0 > exec2.exec_us * 5


def test_mcp_bridge_and_otel_telemetry_export(tmp_path):
    pkg = SkillPackage.from_dir(SKILL_DIR)
    openai_tools = pkg.to_openai_tools()
    assert len(openai_tools) >= 10
    assert openai_tools[0]["type"] == "function"

    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "cache", num_workers=2)
    [env_id] = pool.create_envs(1, base_seed=77)
    server = McpSandboxServer(pool, SKILL_DIR, env_id, fuel_budget=500_000)

    init_resp = server.handle_request({"jsonrpc": "2.0", "id": 1, "method": "initialize"})
    assert init_resp["result"]["serverInfo"]["name"] == "finrisk-env"

    list_resp = server.handle_request({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
    assert len(list_resp["result"]["tools"]) >= 10

    call_resp = server.handle_request(
        {
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "verify_kyc",
                "arguments": {"user_id": "USR-1001", "kyc_pin": "4829"},
            },
        }
    )
    assert call_resp["result"]["isError"] is False
    assert call_resp["result"]["meta"]["fuel_consumed"] > 0

    jsonl_path = tmp_path / "trajectories.jsonl"
    count = pool.export_trajectories_jsonl(jsonl_path)
    assert count >= 1
    assert jsonl_path.exists()
    snap = pool.telemetry_snapshot()
    assert snap["total_steps"] >= 1
    assert snap["total_fuel_consumed"] > 0


def test_codemode_atomic_workflow_rollback_on_mid_failure(tmp_path):
    cm = CodeModeEngine(
        CODEMODE_WS,
        cache_dir=tmp_path / "cm_atomic",
        moon_bin=str(MOON_BIN),
        moon_home=str(ROOT / ".toolchains/moon"),
    )
    script = """///|
#export_name("skill_run")
pub fn skill_run(seed : Int32) -> Int32 {
  match @tools.get_account("ACC-1001") {
    Some(acc) => acc.balance_cents.to_int() + seed
    None => -1
  }
}
"""
    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "pool_atomic", num_workers=2)
    [env_id] = pool.create_envs(1, base_seed=88)
    pre_hash = pool.state_hash(env_id)

    # First step verifies KYC (mutates state), second step skips AML scan -> R2 violation!
    # Atomic workflow MUST roll back the entire env to pre_hash with empty outbox.
    res = cm.run_atomic_workflow(
        pool,
        env_id,
        script,
        lambda _exec: [
            {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}},
            {"action": "unfreeze_account", "args": {"account_id": "ACC-1001"}},
        ],
        param=1,
    )
    assert res["ok"] is False
    assert res["stage"] == "tool_step"
    assert res["rolled_back"] is True
    assert pool.state_hash(env_id) == pre_hash
    assert pool.drain_outbox(env_id) == []

