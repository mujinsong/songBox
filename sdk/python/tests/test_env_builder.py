import json
import subprocess
import sys
from pathlib import Path

import pytest

from songbox import (
    EnvBuilder,
    GRPOGroupRunner,
    McpSandboxServer,
    SandboxPool,
    build_wasm_from_file,
)

ROOT = Path(__file__).resolve().parents[3]
EXAMPLE_YAML = ROOT / "examples" / "ecommerce_refund_env.yaml"


def test_round14_python_env_builder_grpo_and_mcp(tmp_path):
    builder = (
        EnvBuilder(
            "counter-env",
            description="Fluent Python counter environment",
            capabilities=["clock", "outbox"],
        )
        .add_state("count", "int", 0)
        .add_state("unlocked", "bool", False)
        .add_state("protected_tag", "str", "keep", protected=True)
        .add_compliance_rule("R1", "Must unlock before incrementing.")
        .add_tool(
            "unlock",
            description="Unlock the counter.",
            set_milestones=["unlocked"],
            mutations=[{"target": "$state.unlocked", "op": "set", "value": True}],
            response={"unlocked": "$state.unlocked"},
        )
        .add_tool(
            "increment",
            description="Increment counter by delta.",
            params=[{"name": "delta", "type": "int", "required": True}],
            require_milestones=[{"milestone": "unlocked", "rule_id": "R1"}],
            preconditions=[
                {
                    "error": "delta_positive",
                    "require": {"left": "$arg.delta", "op": ">", "right": 0},
                }
            ],
            mutations=[{"target": "$state.count", "op": "+=", "value": "$arg.delta"}],
            host_effects=[
                {
                    "kind": "emit_outbox",
                    "topic": "counter.inc",
                    "fields": {"count": "$state.count"},
                }
            ],
            response={"count": "$state.count"},
        )
        .add_scenario(
            "reach_five",
            goals=[{"name": "count_eq_5", "left": "$state.count", "op": "==", "right": 5}],
        )
    )

    out_wasm = tmp_path / "counter.wasm"
    skill_dir = tmp_path / "counter_skill"
    pool = builder.build_pool(
        out_wasm,
        skill_dir=skill_dir,
        cache_dir=tmp_path / "cache",
        num_workers=2,
    )
    assert out_wasm.exists()
    assert (skill_dir / "SKILL.md").exists()

    # GRPO rollout with R1 early pruning + ATIF-v1.6 export.
    [root_env] = pool.create_envs(1, base_seed=7, init_config={"scenario": "reach_five"})
    runner = GRPOGroupRunner(pool, pruned_reward=-1.0)

    def policy(branch_idx, turn, _last):
        if branch_idx == 0 and turn == 0:
            return {"action": "increment", "args": {"delta": 5}}  # R1 violation
        if turn == 0:
            return {"action": "unlock", "args": {}}
        if turn == 1:
            return {"action": "increment", "args": {"delta": 5}}
        return None

    res = runner.rollout_group(
        root_env,
        2,
        policy,
        max_turns=3,
        cleanup_branches=True,
        record_atif=True,
        agent_name="builder-grpo",
    )
    assert res.pruned_mask == [True, False]
    assert res.rewards == [-1.0, 1.0]
    assert res.atif_trajectories is not None and len(res.atif_trajectories) == 2
    assert res.atif_trajectories[1]["schema_version"] == "ATIF-v1.6"

    # MCP server integration over generated SKILL.md.
    mcp = McpSandboxServer(pool, skill_dir, root_env)
    tools_resp = mcp.handle_request({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})
    names = {t["name"] for t in tools_resp["result"]["tools"]}
    assert names == {"unlock", "increment"}
    call_resp = mcp.handle_request(
        {
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {"name": "unlock", "arguments": {}},
        }
    )
    assert call_resp["result"]["isError"] is False


def test_round14_yaml_file_and_cli_build(tmp_path):
    out_wasm = tmp_path / "ecom.wasm"
    skill_dir = tmp_path / "ecom_skill"
    art = build_wasm_from_file(
        EXAMPLE_YAML,
        out_wasm,
        cache_dir=tmp_path / "bc",
        skill_dir=skill_dir,
    )
    assert art.wasm_path.exists()
    assert art.skill_md_path == skill_dir / "SKILL.md"
    assert not art.cache_hit

    # CLI builds from cache on second invocation.
    cli_out = tmp_path / "ecom_cli.wasm"
    proc = subprocess.run(
        [
            sys.executable,
            "-m",
            "songbox.builder",
            "build",
            str(EXAMPLE_YAML),
            "-o",
            str(cli_out),
            "--cache-dir",
            str(tmp_path / "bc"),
        ],
        check=True,
        capture_output=True,
        text=True,
    )
    meta = json.loads(proc.stdout)
    assert meta["cache_hit"] is True
    assert cli_out.exists()
    assert (tmp_path / "SKILL.md").exists()

    pool = SandboxPool(cli_out, skill_dir=skill_dir, cache_dir=tmp_path / "pc", num_workers=1)
    [env_id] = pool.create_envs(1, base_seed=1, init_config={"scenario": "standard_refund"})
    pool.step_transactional(env_id, {"action": "verify_identity", "args": {"user_id": "USR-1", "pin": "2468"}})
    pool.step_transactional(env_id, {"action": "issue_refund", "args": {"order_id": "ORD-100", "amount_cents": 12000}})
    pool.step_transactional(env_id, {"action": "submit_ticket", "args": {"claimed_refund_cents": 12000}})
    ev = pool.evaluate(env_id)
    assert ev.hard_gate_passed and ev.score == 1.0


def test_round14_builder_static_validation_errors(tmp_path):
    bad_state = (
        EnvBuilder("bad-state")
        .add_tool("noop")
        .add_scenario(
            "s1",
            goals=[{"left": "$state.does_not_exist", "op": "==", "right": 1}],
        )
    )
    with pytest.raises(RuntimeError, match="does_not_exist"):
        bad_state.build_wasm(tmp_path / "bad1.wasm", cache_dir=tmp_path / "c1")

    bad_type = (
        EnvBuilder("bad-type")
        .add_state("flag", "bool", False)
        .add_tool("noop")
        .add_scenario(
            "s1",
            goals=[{"left": "$state.flag", "op": "==", "right": 42}],
        )
    )
    with pytest.raises(RuntimeError, match="type mismatch"):
        bad_type.build_wasm(tmp_path / "bad2.wasm", cache_dir=tmp_path / "c2")


def test_round15_from_yaml_chaining_and_non_autoreset_final_atif(tmp_path):
    from songbox import EnvBuilder, VectorSandboxEnv

    builder = EnvBuilder.from_yaml(EXAMPLE_YAML)
    spec = builder.to_dict()
    assert spec["name"] == "ecommerce-refund-env"
    assert len(spec["tools"]) == 5

    # Chaining .add_tool on top of from_yaml MUST preserve the loaded YAML and append the new tool.
    builder.add_tool(
        "ping_status",
        description="Return current ticket submission status.",
        response={"ticket_submitted": "$state.ticket_submitted"},
    )
    assert len(builder.to_dict()["tools"]) == 6

    out_wasm = tmp_path / "chained.wasm"
    skill_dir = tmp_path / "chained_skill"
    pool = builder.build_pool(
        out_wasm,
        skill_dir=skill_dir,
        cache_dir=tmp_path / "r15_cache",
        num_workers=2,
    )
    [eid] = pool.create_envs(1, base_seed=1, init_config={"scenario": "standard_refund"})
    ping = pool.step_transactional(eid, {"action": "ping_status", "args": {}})
    assert ping.status == 0 and ping.response["ticket_submitted"] is False

    # VectorSandboxEnv(autoreset=False, record_atif=True) must also populate info["final_atif"].
    with VectorSandboxEnv(
        pool,
        num_envs=2,
        base_seed=15,
        init_config={"scenario": "standard_refund"},
        terminal_actions=("submit_ticket",),
        max_turns=4,
        autoreset=False,
        record_atif=True,
        agent_name="r15-vec",
    ) as vec:
        vec.reset()
        _obs, _rew, term, _trunc, info = vec.step(
            [
                {"action": "issue_refund", "args": {"order_id": "ORD-100", "amount_cents": 100}},
                {"action": "lookup_order", "args": {"order_id": "ORD-100"}},
            ]
        )
        assert term == [True, False]
        assert "final_atif" in info and 0 in info["final_atif"] and 1 not in info["final_atif"]
        assert info["final_atif"][0]["schema_version"] == "ATIF-v1.6"
        assert info["final_atif"][0]["agent"]["name"] == "r15-vec"


def test_round16_http_stub_json_memfs_clock_atif_args_and_short_generator(tmp_path):
    from songbox import VectorSandboxEnv

    builder = (
        EnvBuilder(
            "r16-py-env",
            capabilities=["clock", "memfs", "http_stub", "outbox"],
        )
        .add_state("done", "bool", False)
        .add_tool(
            "fetch_quote",
            params=[{"name": "pair", "type": "str", "required": True}],
            host_effects=[
                {
                    "kind": "http_stub",
                    "endpoint": "/fx/quote",
                    "query": {"pair": "$arg.pair"},
                    "response_key": "quote",
                },
                {
                    "kind": "memfs_write",
                    "path": "/audit/last_pair.txt",
                    "content": "$arg.pair",
                },
            ],
            mutations=[{"target": "$state.done", "op": "set", "value": True}],
            response={"pair": "$arg.pair", "saved": "$memfs./audit/last_pair.txt"},
        )
        .add_scenario(
            "default",
            init_response={"portal": "https://self.portal.local", "ts": "$clock_ms"},
            goals=[
                {"name": "memfs_pair", "left": "$memfs./audit/last_pair.txt", "op": "==", "right": "USD/CNY"},
                {"name": "clock_pos", "left": "$clock_ms", "op": ">", "right": 0},
            ],
        )
    )
    pool = builder.build_pool(
        tmp_path / "r16_py.wasm",
        skill_dir=tmp_path / "r16_py_skill",
        cache_dir=tmp_path / "r16_py_cache",
        num_workers=2,
    )
    pool.register_http_stub("/fx/quote", {"pair": "USD/CNY"}, {"rate": 725, "ok": True})

    eids = pool.create_envs(2, base_seed=42)
    res_init = pool.reset_batch([eids[0]], seeds=[42], configs=["{}"])[0]
    assert res_init.response["portal"] == "https://self.portal.local"
    assert res_init.response["ts"] > 0

    step_out = pool.step_transactional(
        eids[0], {"action": "fetch_quote", "args": {"pair": "USD/CNY"}}
    )
    assert step_out.status == 0
    assert step_out.response["quote"] == {"rate": 725, "ok": True}
    assert step_out.response["saved"] == "USD/CNY"
    ev = pool.evaluate(eids[0])
    assert ev.hard_gate_passed and ev.score == 1.0

    # ATIF tool call arguments are unwrapped directly to {"pair": "USD/CNY"}.
    atif = pool.export_atif(eids[0], agent_name="r16-agent")
    assert atif["steps"][1]["tool_calls"][0]["arguments"] == {"pair": "USD/CNY"}

    # Short generator passed to step_batch must raise RuntimeError.
    act1 = {"action": "fetch_quote", "args": {"pair": "USD/CNY"}}
    with pytest.raises(RuntimeError, match="lengths must match"):
        pool.step_batch(eids, (a for a in [act1]))

    # VectorSandboxEnv(autoreset=True) captures info["final_turns"] before reset.
    with VectorSandboxEnv(
        pool,
        num_envs=2,
        base_seed=16,
        terminal_actions=("fetch_quote",),
        max_turns=4,
        autoreset=True,
        record_atif=True,
    ) as vec:
        vec.reset()
        _obs, _rew, term, _trunc, info = vec.step([act1, {"action": "unknown_noop", "args": {}}])
        assert term == [True, False]
        assert info["final_turns"] == {0: 1}
        assert info["turns"] == [0, 1]
        assert info["final_atif"][0]["steps"][1]["tool_calls"][0]["arguments"] == {"pair": "USD/CNY"}


def test_round17_long_inline_yaml_dotted_keys_rng_and_pool_context_manager(tmp_path):
    from songbox import CodeModeEngine

    # 1. Long (> 400-byte) single-line flow YAML must not trigger OSError [Errno 36].
    long_desc = "d" * 420
    inline_flow = f'{{name: long-inline, description: "{long_desc}", scenarios: [{{name: s1}}], tools: [{{name: noop}}]}}'
    b = EnvBuilder.from_yaml(inline_flow)
    assert b.to_dict()["name"] == "long-inline"
    assert len(b.to_dict()["description"]) == 420

    # Directory path matching tmp_path name must NOT fail as IsADirectoryError.
    dir_name_str = str(tmp_path)
    with pytest.raises((RuntimeError, ValueError)):
        EnvBuilder.from_yaml(dir_name_str)

    # 2. Dotted email table keys + $random_range.<N> determinism + SandboxPool context manager.
    spec = (
        EnvBuilder("r17-py", capabilities=["clock", "rng"])
        .add_state("otp", "int", -1)
        .add_table(
            "users",
            "email",
            [
                {"name": "email", "type": "str", "default": ""},
                {"name": "verified", "type": "bool", "default": False},
            ],
            rows=[
                {"email": "alice@example.com", "verified": False},
                {"email": "bob@example.com", "verified": False},
            ],
        )
        .add_tool(
            "gen_otp",
            mutations=[{"target": "$state.otp", "op": "set", "value": "$random_range.100000"}],
            response={"otp": "$state.otp"},
        )
        .add_tool(
            "verify_alice",
            mutations=[{"target": "$table.users.alice@example.com.verified", "op": "set", "value": True}],
            response={"ok": "$table.users.alice@example.com.verified"},
        )
        .add_scenario(
            "default",
            protected_keys={"users": ["bob@example.com"]},
            goals=[
                {
                    "name": "alice_ok",
                    "left": "$table.users.alice@example.com.verified",
                    "op": "==",
                    "right": True,
                }
            ],
        )
    )
    out_wasm = tmp_path / "r17_py.wasm"
    skill_dir = tmp_path / "r17_py_skill"
    spec.build_wasm(out_wasm, skill_dir=skill_dir, cache_dir=tmp_path / "r17_bc")

    with SandboxPool(out_wasm, skill_dir=skill_dir, cache_dir=tmp_path / "r17_pc", num_workers=2) as pool:
        assert pool.closed is False
        eids = pool.create_envs(2, base_seed=777)
        # Default reset_batch(eids) passes empty lists cleanly.
        r_outs = pool.reset_batch(eids)
        assert len(r_outs) == 2 and all(o.status == 0 for o in r_outs)
        o1 = pool.step_transactional(eids[0], {"action": "gen_otp", "args": {}})
        o2 = pool.step_transactional(eids[1], {"action": "gen_otp", "args": {}})
        assert 0 <= o1.response["otp"] < 100000
        assert o1.response["otp"] != -1
        # Reset both to same seed -> identical deterministic RNG stream.
        pool.reset_batch(eids, seeds=[123, 123])
        s1 = pool.step_transactional(eids[0], {"action": "gen_otp", "args": {}})
        s2 = pool.step_transactional(eids[1], {"action": "gen_otp", "args": {}})
        assert s1.response["otp"] == s2.response["otp"]
        pool.step_transactional(eids[0], {"action": "verify_alice", "args": {}})
        assert pool.evaluate(eids[0]).hard_gate_passed is True

    # Idempotent close() and post-close RuntimeError.
    assert pool.closed is True
    pool.close()
    assert pool.closed is True
    with pytest.raises(RuntimeError, match="closed"):
        pool.create_envs(1)

    ws = ROOT / "moonbit/codemode-workspace"
    with CodeModeEngine(ws, cache_dir=tmp_path / "r17_cm") as cm:
        assert cm.closed is False
        assert cm.cached_skill_count() == 0
    assert cm.closed is True
    cm.close()
    with pytest.raises(RuntimeError, match="closed"):
        cm.cached_skill_count()

