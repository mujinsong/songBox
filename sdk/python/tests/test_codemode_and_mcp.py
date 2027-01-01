import os
import shutil
from pathlib import Path
from songbox import CodeModeEngine, McpSandboxServer, SandboxPool, SkillPackage

ROOT = Path(__file__).resolve().parents[3]
WASM_PATH = ROOT / "moonbit/guest-sdk/target/wasm/release/build/finrisk_env/finrisk_env.wasm"
SKILL_DIR = ROOT / "moonbit/guest-sdk/src/finrisk_env"
CODEMODE_WS = ROOT / "moonbit/codemode-workspace"
_LOCAL_MOON_BIN = ROOT / ".toolchains/moon/bin/moon"
_LOCAL_MOON_HOME = ROOT / ".toolchains/moon"
MOON_BIN = (
    str(_LOCAL_MOON_BIN)
    if _LOCAL_MOON_BIN.exists()
    else (shutil.which("moon") or "moon")
)
MOON_HOME = (
    str(_LOCAL_MOON_HOME)
    if _LOCAL_MOON_HOME.exists()
    else os.environ.get("MOON_HOME")
)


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
    rel_moon_bin = (
        os.path.relpath(MOON_BIN, Path.cwd())
        if Path(MOON_BIN).exists()
        else MOON_BIN
    )
    cm = CodeModeEngine(
        CODEMODE_WS,
        cache_dir=tmp_path / "cm_cache",
        moon_bin=rel_moon_bin,
        moon_home=MOON_HOME,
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
        moon_bin=MOON_BIN,
        moon_home=MOON_HOME,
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


def test_codemode_cross_process_disk_cache_without_moon_binary(tmp_path):
    cache_dir = tmp_path / "persistent_cm"
    cm1 = CodeModeEngine(
        CODEMODE_WS,
        cache_dir=cache_dir,
        moon_bin=MOON_BIN,
        moon_home=MOON_HOME,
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
    first = cm1.run_script_jit(script, param=5)
    assert first.ok is True
    assert first.cache_hit is False
    assert first.return_value == 120005

    # Simulate a brand-new inference process without any `moon` compiler binary installed.
    cm2 = CodeModeEngine(
        CODEMODE_WS,
        cache_dir=cache_dir,
        moon_bin="/nonexistent/moon_binary",
    )
    reloaded = cm2.run_script_jit(script, param=17)
    assert reloaded.ok is True
    assert reloaded.cache_hit is True
    assert reloaded.return_value == 120017

    # Round 23: check_and_distill, self_heal_loop, and run_atomic_workflow all succeed offline.
    diag = cm2.check_and_distill(script)
    assert diag.ok is True
    assert diag.check_latency_ms == 0.0
    heal_res, heal_hist = cm2.self_heal_loop(script, lambda s, _d: s, param=11)
    assert heal_res.ok is True and heal_res.return_value == 120011 and len(heal_hist) == 1
    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "r23_cm_pool", num_workers=1)
    try:
        [env_id] = pool.create_envs(1, base_seed=33)
        wf = cm2.run_atomic_workflow(
            pool,
            env_id,
            script,
            lambda ex: [{"action": "lookup_customer", "args": {"user_id": "USR-1001"}}],
            param=7,
        )
        assert wf["ok"] is True
        assert wf["stage"] == "committed"
        assert wf["exec"].return_value == 120007
    finally:
        pool.close()


def test_skill_least_privilege_policy_mbti_and_mcp_lifecycle(tmp_path):
    pkg = SkillPackage.from_dir(SKILL_DIR)
    mbti_info = pkg.to_mbti("songbox/finrisk")
    assert mbti_info["compression_ratio"] > 1.5
    assert "fn verify_kyc(" in mbti_info["mbti"]

    # Create a restricted SKILL.md declaring only `clock` (no memfs, http_stub, or outbox).
    restricted_dir = tmp_path / "restricted_skill"
    restricted_dir.mkdir()
    (restricted_dir / "SKILL.md").write_text(
        """---
name: restricted-env
version: 0.1.0
description: Clock-only restricted sandbox skill.
capabilities:
  - clock
---

## Tools

- `verify_kyc`: `{"user_id": string, "kyc_pin": string}` — Verify KYC PIN.
- `get_account_risk_detail`: `{"account_id": string}` — Fetch risk detail.
""",
        encoding="utf-8",
    )
    pool = SandboxPool(
        WASM_PATH,
        cache_dir=tmp_path / "restricted_cache",
        num_workers=2,
        skill_dir=restricted_dir,
    )
    pool.register_http_stub(
        "/risk/detail",
        {"tier": "gold", "account_id": "ACC-1001"},
        {"flag": "should_be_blocked"},
    )
    [env_id] = pool.create_envs(1, base_seed=12)
    assert pool.write_memfs(env_id, "/audit/test.log", b"denied") is False
    pool.step_transactional(
        env_id, {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}}
    )
    detail = pool.step_transactional(
        env_id, {"action": "get_account_risk_detail", "args": {"account_id": "ACC-1001"}}
    )
    assert detail.status == 0
    assert detail.response["data"]["risk_stub"]["source"] == "local_default"

    # Full MCP 2024-11-05 lifecycle: ping, notifications/initialized, and batch arrays.
    server = McpSandboxServer(pool, restricted_dir, env_id, fuel_budget=500_000)
    ping = server.handle_request({"jsonrpc": "2.0", "id": 10, "method": "ping"})
    assert ping["result"] == {}
    notif = server.handle_request({"jsonrpc": "2.0", "method": "notifications/initialized"})
    assert notif["result"]["ack"] is True
    batch = server.handle_request(
        [
            {"jsonrpc": "2.0", "id": 1, "method": "initialize"},
            {"jsonrpc": "2.0", "method": "notifications/initialized"},
            {"jsonrpc": "2.0", "id": 2, "method": "ping"},
        ]
    )
    assert len(batch) == 2
    assert batch[0]["id"] == 1 and batch[1]["id"] == 2 and batch[1]["result"] == {}


def test_codemode_runtime_trap_atomic_rollback_and_no_snapshot_leak(tmp_path):
    cm = CodeModeEngine(
        CODEMODE_WS,
        cache_dir=tmp_path / "cm_trap",
        moon_bin=MOON_BIN,
        moon_home=MOON_HOME,
    )
    loop_script = """///|
#export_name("skill_run")
pub fn skill_run(_seed : Int32) -> Int32 {
  let mut x : Int32 = 0
  while true {
    x = x + 1
  }
  x
}
"""
    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "pool_trap", num_workers=2)
    [env_id] = pool.create_envs(1, base_seed=91)
    pre_hash = pool.state_hash(env_id)

    res = cm.run_atomic_workflow(
        pool,
        env_id,
        loop_script,
        lambda _e: [{"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}}],
        fuel_budget=15_000,
    )
    assert res["ok"] is False
    assert res["stage"] == "jit_exec"
    assert res["rolled_back"] is True
    assert res["trap_kind"] == "OutOfFuel"
    assert res["exec"].ok is False
    assert res["exec"].trap_kind == "OutOfFuel"
    assert pool.state_hash(env_id) == pre_hash
    assert pool.pool_metrics()["stored_snapshots"] == 0


def test_skill_crlf_optional_params_override_and_empty_mcp_batch(tmp_path):
    crlf_dir = tmp_path / "crlf_skill"
    crlf_dir.mkdir()
    content = (
        "---\n"
        "name: crlf-env\n"
        "version: 0.2.0\n"
        "description: CRLF & optional params test.\n"
        "capabilities:\n"
        "  - clock\n"
        "  - rng\n"
        "  - http_stub\n"
        "---\n\n"
        "## Tools\n\n"
        "- `verify_kyc`: `{\"user_id\": string, \"kyc_pin\": string, \"note\"?: string, \"retries\": integer?}` — Verify KYC.\n"
        "- `get_account_risk_detail`: `{\"account_id\": string}` — Risk detail.\n"
    ).replace("\n", "\r\n")
    (crlf_dir / "SKILL.md").write_bytes(content.encode("utf-8"))

    pkg = SkillPackage.from_dir(crlf_dir)
    schema = pkg.to_mcp_tools()["tools"][0]["inputSchema"]
    assert schema["required"] == ["user_id", "kyc_pin"]
    assert "note" in schema["properties"] and "retries" in schema["properties"]

    # Explicit allow_http=False overrides SKILL.md's http_stub grant.
    pool = SandboxPool(
        WASM_PATH,
        cache_dir=tmp_path / "crlf_cache",
        num_workers=2,
        skill_dir=crlf_dir,
        allow_http=False,
    )
    pool.register_http_stub(
        "/risk/detail",
        {"tier": "gold", "account_id": "ACC-1001"},
        {"flag": "must_be_blocked"},
    )
    [env_id] = pool.create_envs(1, base_seed=5)
    pool.step_transactional(
        env_id, {"action": "verify_kyc", "args": {"user_id": "USR-1001", "kyc_pin": "4829"}}
    )
    detail = pool.step_transactional(
        env_id, {"action": "get_account_risk_detail", "args": {"account_id": "ACC-1001"}}
    )
    assert detail.response["data"]["risk_stub"]["source"] == "local_default"

    server = McpSandboxServer(pool, crlf_dir, env_id)
    empty_batch = server.handle_request([])
    assert empty_batch["error"]["code"] == -32600
    bad_item = server.handle_request([{"jsonrpc": "2.0", "id": 7}])
    assert bad_item[0]["error"]["code"] == -32600


def test_codemode_restores_script_mbt_and_forwards_fuel_budget(tmp_path):
    script_path = CODEMODE_WS / "src/runner/script.mbt"
    original_bytes = script_path.read_bytes()

    cm = CodeModeEngine(
        CODEMODE_WS,
        cache_dir=tmp_path / "cm_restore",
        moon_bin=MOON_BIN,
        moon_home=MOON_HOME,
    )
    diag = cm.check_and_distill(
        "///|\n#export_name(\"skill_run\")\npub fn skill_run(_x : Int32) -> Int32 { broken_sym }\n"
    )
    assert diag.ok is False
    assert script_path.read_bytes() == original_bytes

    loop_script = """///|
#export_name("skill_run")
pub fn skill_run(_seed : Int32) -> Int32 {
  let mut x : Int32 = 0
  while true {
    x = x + 1
  }
  x
}
"""
    exec_res, history = cm.self_heal_loop(
        loop_script, lambda src, _d: src, fuel_budget=12_000
    )
    assert len(history) == 1 and history[0].ok is True
    assert exec_res.ok is False
    assert exec_res.trap_kind == "OutOfFuel"
    assert script_path.read_bytes() == original_bytes

    import pytest

    with pytest.raises(ValueError, match="max_rounds"):
        cm.self_heal_loop(loop_script, lambda src, _d: src, max_rounds=0)

    # Verify MCP allowlist rejects undeclared tools with -32602.
    restricted_dir = tmp_path / "r_mcp"
    restricted_dir.mkdir()
    (restricted_dir / "SKILL.md").write_text(
        "---\nname: r\nversion: 0.1.0\ndescription: R\ncapabilities:\n  - clock\n---\n\n## Tools\n- `lookup_customer`: `{\"user_id\": string}` — Lookup\n",
        encoding="utf-8",
    )
    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "r_mcp_pool", num_workers=2)
    [env_id] = pool.create_envs(1, base_seed=1)
    srv = McpSandboxServer(pool, restricted_dir, env_id)
    bad = srv.handle_request(
        {
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {"name": "unfreeze_account", "arguments": {"account_id": "ACC-1001"}},
        }
    )
    assert bad["error"]["code"] == -32602


def test_round5_atomic_static_check_trap_kind_and_self_heal_short_circuit(tmp_path):
    cm = CodeModeEngine(
        CODEMODE_WS,
        cache_dir=tmp_path / "r5_cm",
        moon_bin=MOON_BIN,
        moon_home=MOON_HOME,
    )
    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "r5_pool", num_workers=2)
    [env_id] = pool.create_envs(1, base_seed=3)
    broken = "///|\n#export_name(\"skill_run\")\npub fn skill_run(_x : Int32) -> Int32 { broken_sym }\n"

    atomic_res = cm.run_atomic_workflow(pool, env_id, broken, lambda _e: [])
    assert atomic_res["ok"] is False
    assert atomic_res["stage"] == "static_check"
    assert "trap_kind" in atomic_res and atomic_res["trap_kind"] is None

    exec_res, history = cm.self_heal_loop(broken, lambda src, _d: src, max_rounds=2)
    assert len(history) == 2
    assert exec_res.ok is False
    assert exec_res.skill_hash == ""
    assert exec_res.diagnostics is not None and exec_res.diagnostics.ok is False
    assert exec_res.trap_kind is None


def test_round7_codemode_fuel_validation_and_pkg_distill(tmp_path):
    import pytest

    cm = CodeModeEngine(
        CODEMODE_WS,
        cache_dir=tmp_path / "r7_cm",
        moon_bin=MOON_BIN,
        moon_home=MOON_HOME,
    )
    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "r7_pool", num_workers=2)
    [env_id] = pool.create_envs(1, base_seed=5)
    valid = '///|\n#export_name("skill_run")\npub fn skill_run(x : Int32) -> Int32 { x + 1 }\n'

    for bad_fuel in (0, -1):
        with pytest.raises(ValueError, match="fuel_budget"):
            cm.run_script_jit(valid, fuel_budget=bad_fuel)
        with pytest.raises(ValueError, match="fuel_budget"):
            cm.self_heal_loop(valid, lambda s, _d: s, fuel_budget=bad_fuel)
        with pytest.raises(ValueError, match="fuel_budget"):
            cm.run_atomic_workflow(pool, env_id, valid, lambda _e: [], fuel_budget=bad_fuel)
    assert pool.pool_metrics()["stored_snapshots"] == 0

    diag = cm.check_and_distill(
        '///|\npub fn skill_run(_s : Int32) -> Int32 {\n  match @tools.get_acount("ACC-1001") {\n    Some(a) => a.balance_cents.to_int()\n    None => 0\n  }\n}\n'
    )
    assert diag.ok is False
    assert "get_account" in diag.compact_prompt

    skill_dir = tmp_path / "r7_skill"
    skill_dir.mkdir()
    (skill_dir / "SKILL.md").write_text(
        '---\nname: r7\nversion: 0.1.0\ndescription: R7\ncapabilities:\n  - clock\n---\n\n## Tools\n- `ping` — Health check\n- `query`: `{"user_id": \'string\', "note?": string}` — Query\n',
        encoding="utf-8",
    )
    pkg = SkillPackage.from_dir(skill_dir)
    tools = pkg.to_mcp_tools()["tools"]
    assert tools[0]["description"] == "Health check"
    assert tools[1]["inputSchema"]["required"] == ["user_id"]
    assert "note" in tools[1]["inputSchema"]["properties"]


def test_round9_nullable_mbti_and_lsp_notifications(tmp_path):
    contract = CodeModeEngine.schema_to_mbti(
        "songbox/r9",
        [
            {
                "name": "search",
                "description": "Search",
                "input_schema": {
                    "type": "object",
                    "properties": {
                        "q": {"type": ["string", "null"]},
                        "limit": {"type": ["integer", "null"]},
                    },
                    "required": ["q"],
                },
                "returns": "String",
            }
        ],
    )
    assert "q: String?" in contract["mbti"]
    assert "limit: Int64?" in contract["mbti"]
    assert "??" not in contract["mbti"]

    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "r9_mcp", num_workers=2)
    [env_id] = pool.create_envs(1, base_seed=3)
    skill_dir = tmp_path / "r9_skill"
    skill_dir.mkdir()
    (skill_dir / "SKILL.md").write_text(
        '---\nname: r9\nversion: 0.1.0\ndescription: R9\ncapabilities:\n  - clock\n---\n\n## Tools\n- `lookup_customer`: `{"user_id": string}` — Lookup\n',
        encoding="utf-8",
    )
    server = McpSandboxServer(pool, skill_dir, env_id)
    batch = server.handle_request(
        [
            {"jsonrpc": "2.0", "method": "$/cancelRequest", "params": {"id": 1}},
            {"jsonrpc": "2.0", "method": "custom/event"},
            {"jsonrpc": "2.0", "id": 5, "method": "ping"},
        ]
    )
    assert len(batch) == 1 and batch[0]["id"] == 5


def test_round10_anyof_mbti_and_mut_field_discovery(tmp_path):
    contract = CodeModeEngine.schema_to_mbti(
        "songbox/r10",
        [
            {
                "name": "fetch",
                "description": "Fetch",
                "input_schema": {
                    "type": "object",
                    "properties": {
                        "q": {"anyOf": [{"type": "string"}, {"type": "null"}]},
                        "limit": {"oneOf": [{"type": "integer"}, {"type": "null"}]},
                    },
                    "required": ["q"],
                },
                "returns": "String",
            }
        ],
    )
    assert "q: String?" in contract["mbti"]
    assert "limit: Int64?" in contract["mbti"]
    assert "??" not in contract["mbti"]

    ws = tmp_path / "r10_ws"
    (ws / "src" / "tools").mkdir(parents=True)
    (ws / "src" / "runner").mkdir(parents=True)
    (ws / "moon.mod").write_text(
        'name = "songbox/r10"\nversion = "0.1.0"\npreferred_target = "wasm"\nsource = "src"\n',
        encoding="utf-8",
    )
    (ws / "src" / "tools" / "moon.pkg").write_text("", encoding="utf-8")
    (ws / "src" / "tools" / "sym.mbt").write_text(
        "pub(all) struct Foo {\n  mut mut_only_field : Int64 // trailing\n  pub mut pub_mut_field : String\n}\n"
        "pub(all) struct InlineBar { mut inline_balance : Int64; pub inline_tag : String }\n"
        "pub fn Foo::custom_method(_self : Foo) -> Int32 { 0 }\n",
        encoding="utf-8",
    )
    (ws / "src" / "runner" / "moon.pkg").write_text(
        'import {\n  "songbox/r10/tools",\n}\n',
        encoding="utf-8",
    )
    cm = CodeModeEngine(ws, cache_dir=tmp_path / "r10_cm", moon_bin=MOON_BIN, moon_home=MOON_HOME)
    d1 = cm.check_and_distill("pub fn skill_run(x : @tools.Foo) -> Int64 { x.mut_only_fild }\n")
    assert d1.ok is False and "mut_only_field" in d1.compact_prompt
    d2 = cm.check_and_distill("pub fn skill_run(x : @tools.Foo) -> String { x.pub_mut_fild }\n")
    assert d2.ok is False and "pub_mut_field" in d2.compact_prompt
    d3 = cm.check_and_distill("pub fn skill_run(x : @tools.Foo) -> Int32 { x.custom_mthod() }\n")
    assert d3.ok is False and "custom_method" in d3.compact_prompt
    d4 = cm.check_and_distill("pub fn skill_run(x : @tools.InlineBar) -> Int64 { x.inline_balnce }\n")
    assert d4.ok is False and "inline_balance" in d4.compact_prompt


def test_round13_mcp_tool_call_recorded_in_atif(tmp_path):
    from songbox import SandboxPool

    pool = SandboxPool(WASM_PATH, cache_dir=tmp_path / "r13_mcp_atif", num_workers=1)
    env_id = pool.create_envs(1, base_seed=55, init_config={"scenario": "high_risk_aml"})[0]
    resp = pool.handle_mcp_rpc(
        SKILL_DIR,
        env_id,
        {
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": "lookup_customer", "arguments": {"user_id": "USR-1001"}},
        },
    )
    assert "result" in resp
    traj = pool.export_atif(env_id, agent_name="mcp-client")
    assert traj["schema_version"] == "ATIF-v1.6"
    assert len(traj["steps"]) == 2
    step = traj["steps"][1]
    assert step["source"] == "agent"
    assert step["tool_calls"][0]["function_name"] == "lookup_customer"
    assert step["observation"]["results"][0]["source_call_id"] == step["tool_calls"][0]["tool_call_id"]





