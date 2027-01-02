from __future__ import annotations

import argparse
import json
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Dict, List, Optional, Sequence

from . import _native
from .pool import SandboxPool

_DEFAULT_CAPS = ["clock", "rng", "memfs", "http_stub", "outbox"]


@dataclass
class BuiltEnvArtifact:
    """Metadata returned after compiling a declarative EnvSpec into a MoonBit .wasm module."""

    wasm_path: Path
    skill_md_path: Optional[Path]
    wasm_bytes_len: int
    spec_hash: str
    cache_hit: bool
    compile_ms: float

    @classmethod
    def from_json(cls, raw: str) -> "BuiltEnvArtifact":
        d = json.loads(raw)
        return cls(
            wasm_path=Path(d["wasm_path"]),
            skill_md_path=Path(d["skill_md_path"]) if d.get("skill_md_path") else None,
            wasm_bytes_len=int(d["wasm_bytes_len"]),
            spec_hash=str(d["spec_hash"]),
            cache_hit=bool(d["cache_hit"]),
            compile_ms=float(d["compile_ms"]),
        )


def build_wasm_from_yaml(
    yaml_or_json: str,
    output_wasm_path: str | Path,
    *,
    cache_dir: Optional[str | Path] = None,
    skill_dir: Optional[str | Path] = None,
    emit_adjacent_skill_md: bool = False,
    keep_build_dir: Optional[str | Path] = None,
    moon_bin: Optional[str] = None,
    moon_home: Optional[str | Path] = None,
    optimize: bool = True,
    compile_timeout_ms: Optional[int] = None,
) -> BuiltEnvArtifact:
    """Compile a declarative YAML or JSON environment spec into a native MoonBit .wasm module."""
    raw = _native.build_env_wasm(
        yaml_or_json,
        str(output_wasm_path),
        cache_dir=str(cache_dir) if cache_dir is not None else None,
        skill_dir=str(skill_dir) if skill_dir is not None else None,
        emit_adjacent_skill_md=bool(emit_adjacent_skill_md),
        keep_build_dir=str(keep_build_dir) if keep_build_dir is not None else None,
        moon_bin=moon_bin,
        moon_home=str(moon_home) if moon_home is not None else None,
        optimize=bool(optimize),
        compile_timeout_ms=compile_timeout_ms,
    )
    return BuiltEnvArtifact.from_json(raw)


def build_wasm_from_file(
    spec_path: str | Path,
    output_wasm_path: str | Path,
    *,
    cache_dir: Optional[str | Path] = None,
    skill_dir: Optional[str | Path] = None,
    emit_adjacent_skill_md: bool = False,
    keep_build_dir: Optional[str | Path] = None,
    moon_bin: Optional[str] = None,
    moon_home: Optional[str | Path] = None,
    optimize: bool = True,
    compile_timeout_ms: Optional[int] = None,
) -> BuiltEnvArtifact:
    """Load a YAML/JSON spec file and compile it into a native MoonBit .wasm module."""
    text = Path(spec_path).read_text(encoding="utf-8")
    return build_wasm_from_yaml(
        text,
        output_wasm_path,
        cache_dir=cache_dir,
        skill_dir=skill_dir,
        emit_adjacent_skill_md=emit_adjacent_skill_md,
        keep_build_dir=keep_build_dir,
        moon_bin=moon_bin,
        moon_home=moon_home,
        optimize=optimize,
        compile_timeout_ms=compile_timeout_ms,
    )


class EnvBuilder:
    """Fluent Python builder that compiles declarative specs into native MoonBit .wasm + SKILL.md."""

    def __init__(
        self,
        name: str,
        *,
        version: str = "0.1.0",
        description: str = "",
        capabilities: Optional[Sequence[str]] = None,
        memory_max_pages: int = 16,
    ) -> None:
        self._spec: Dict[str, Any] = {
            "name": name,
            "version": version,
            "description": description,
            "capabilities": list(_DEFAULT_CAPS if capabilities is None else capabilities),
            "memory_max_pages": int(memory_max_pages),
            "compliance_rules": [],
            "state": [],
            "tables": [],
            "scenarios": [],
            "tools": [],
        }

    @classmethod
    def from_yaml(cls, yaml_text_or_path: str | Path) -> "EnvBuilder":
        """Load a YAML/JSON environment spec from a file path or raw text string."""
        if isinstance(yaml_text_or_path, Path):
            raw = yaml_text_or_path.read_text(encoding="utf-8")
        else:
            raw = yaml_text_or_path
            if (
                "\n" not in yaml_text_or_path
                and not yaml_text_or_path.lstrip().startswith(("{", "["))
                and len(yaml_text_or_path.encode("utf-8")) <= 1024
            ):
                try:
                    p = Path(yaml_text_or_path)
                    if p.is_file():
                        raw = p.read_text(encoding="utf-8")
                except (OSError, ValueError):
                    pass
        parsed = json.loads(_native.parse_yaml_to_json(raw))
        if not isinstance(parsed, dict):
            raise ValueError("YAML/JSON EnvSpec root must be a mapping")
        raw_name = parsed.get("name")
        raw_ver = parsed.get("version")
        raw_desc = parsed.get("description")
        raw_pages = parsed.get("memory_max_pages")
        inst = cls(
            name="" if raw_name is None else str(raw_name),
            version="0.1.0" if raw_ver is None else str(raw_ver),
            description="" if raw_desc is None else str(raw_desc),
            capabilities=parsed.get("capabilities"),
            memory_max_pages=16 if raw_pages is None else int(raw_pages),
        )
        inst._spec["compliance_rules"] = list(parsed.get("compliance_rules") or [])
        inst._spec["state"] = list(parsed.get("state") or [])
        inst._spec["tables"] = list(parsed.get("tables") or [])
        inst._spec["scenarios"] = list(parsed.get("scenarios") or [])
        inst._spec["tools"] = list(parsed.get("tools") or [])
        if isinstance(parsed.get("eval_cases"), list):
            inst._spec["eval_cases"] = list(parsed["eval_cases"])
        if isinstance(parsed.get("fork_experiment"), dict):
            inst._spec["fork_experiment"] = dict(parsed["fork_experiment"])
        return inst

    def add_state(
        self,
        name: str,
        field_type: str,
        default: Any,
        *,
        enum_values: Optional[Sequence[str]] = None,
        protected: bool = False,
    ) -> "EnvBuilder":
        entry: Dict[str, Any] = {
            "name": name,
            "type": field_type,
            "default": default,
            "protected": bool(protected),
        }
        if enum_values is not None:
            entry["enum_values"] = list(enum_values)
        self._spec["state"].append(entry)
        return self

    def add_table(
        self,
        name: str,
        key_field: str,
        columns: Sequence[Dict[str, Any]],
        rows: Optional[Sequence[Dict[str, Any]]] = None,
    ) -> "EnvBuilder":
        self._spec["tables"].append(
            {
                "name": name,
                "key_field": key_field,
                "columns": [dict(c) for c in columns],
                "rows": [dict(r) for r in (rows or [])],
            }
        )
        return self

    def add_compliance_rule(self, rule_id: str, description: str) -> "EnvBuilder":
        self._spec["compliance_rules"].append({"id": rule_id, "description": description})
        return self

    def add_tool(
        self,
        name: str,
        *,
        description: str = "",
        params: Optional[Sequence[Dict[str, Any]]] = None,
        bind_rows: Optional[Sequence[Dict[str, Any]]] = None,
        require_milestones: Optional[Sequence[str | Dict[str, Any]]] = None,
        compliance_gates: Optional[Sequence[Dict[str, Any]]] = None,
        preconditions: Optional[Sequence[Dict[str, Any]]] = None,
        mutations: Optional[Sequence[Dict[str, Any]]] = None,
        set_milestones: Optional[Sequence[str]] = None,
        host_effects: Optional[Sequence[Dict[str, Any]]] = None,
        response: Optional[Dict[str, Any]] = None,
        custom_moonbit: Optional[str] = None,
    ) -> "EnvBuilder":
        tool: Dict[str, Any] = {
            "name": name,
            "description": description,
            "params": [dict(p) for p in (params or [])],
            "bind_rows": [dict(b) for b in (bind_rows or [])],
            "require_milestones": list(require_milestones or []),
            "compliance_gates": [dict(g) for g in (compliance_gates or [])],
            "preconditions": [dict(p) for p in (preconditions or [])],
            "mutations": [dict(m) for m in (mutations or [])],
            "set_milestones": list(set_milestones or []),
            "host_effects": [dict(e) for e in (host_effects or [])],
            "response": dict(response or {}),
        }
        if custom_moonbit is not None:
            tool["custom_moonbit"] = custom_moonbit
        self._spec["tools"].append(tool)
        return self

    def add_scenario(
        self,
        name: str,
        *,
        description: str = "",
        state_overrides: Optional[Dict[str, Any]] = None,
        table_rows: Optional[Dict[str, Sequence[Dict[str, Any]]]] = None,
        protected_keys: Optional[Dict[str, Sequence[str]]] = None,
        init_response: Optional[Dict[str, Any]] = None,
        goals: Optional[Sequence[Dict[str, Any]]] = None,
        anti_hallucination: Optional[Sequence[Dict[str, Any]]] = None,
    ) -> "EnvBuilder":
        self._spec["scenarios"].append(
            {
                "name": name,
                "description": description,
                "state_overrides": dict(state_overrides or {}),
                "table_rows": {k: [dict(r) for r in v] for k, v in (table_rows or {}).items()},
                "protected_keys": {k: list(v) for k, v in (protected_keys or {}).items()},
                "init_response": dict(init_response or {}),
                "goals": [dict(g) for g in (goals or [])],
                "anti_hallucination": [dict(h) for h in (anti_hallucination or [])],
            }
        )
        return self

    def add_eval_case(
        self,
        case_id: str,
        scenario: str,
        steps: Sequence[Dict[str, Any]],
        *,
        description: str = "",
        seed: Optional[int] = None,
        max_turns: Optional[int] = None,
        expected_business_pass: Optional[bool] = None,
        expected_failure_category: Optional[str] = None,
        expected_rule_id: Optional[str] = None,
        expected_first_violation_step: Optional[int] = None,
        expected_goal_passed: Optional[bool] = None,
        expected_failed_assertion: Optional[str] = None,
        fuel_budget: Optional[int] = None,
        epoch_deadline_ms: Optional[int] = None,
    ) -> "EnvBuilder":
        case: Dict[str, Any] = {
            "case_id": case_id,
            "scenario": scenario,
            "steps": [dict(s) for s in steps],
        }
        if description:
            case["description"] = description
        for k, v in (
            ("seed", seed),
            ("max_turns", max_turns),
            ("expected_business_pass", expected_business_pass),
            ("expected_failure_category", expected_failure_category),
            ("expected_rule_id", expected_rule_id),
            ("expected_first_violation_step", expected_first_violation_step),
            ("expected_goal_passed", expected_goal_passed),
            ("expected_failed_assertion", expected_failed_assertion),
            ("fuel_budget", fuel_budget),
            ("epoch_deadline_ms", epoch_deadline_ms),
        ):
            if v is not None:
                case[k] = v
        self._spec.setdefault("eval_cases", []).append(case)
        return self

    def set_fork_experiment(
        self,
        scenario: str,
        common_prefix: Sequence[Dict[str, Any]],
        branch_a: Sequence[Dict[str, Any]],
        branch_b: Sequence[Dict[str, Any]],
        *,
        branch_b_expected_rule_id: Optional[str] = None,
    ) -> "EnvBuilder":
        exp: Dict[str, Any] = {
            "scenario": scenario,
            "common_prefix": [dict(s) for s in common_prefix],
            "branch_a": [dict(s) for s in branch_a],
            "branch_b": [dict(s) for s in branch_b],
        }
        if branch_b_expected_rule_id is not None:
            exp["branch_b_expected_rule_id"] = branch_b_expected_rule_id
        self._spec["fork_experiment"] = exp
        return self

    def to_dict(self) -> Dict[str, Any]:
        return json.loads(json.dumps(self._spec))

    def to_json(self) -> str:
        return json.dumps(self._spec, indent=2)

    def render_sources(self) -> Dict[str, str]:
        return json.loads(_native.render_env_sources(self.to_json()))

    def build_wasm(
        self,
        output_wasm_path: str | Path,
        *,
        cache_dir: Optional[str | Path] = None,
        skill_dir: Optional[str | Path] = None,
        emit_adjacent_skill_md: bool = False,
        keep_build_dir: Optional[str | Path] = None,
        moon_bin: Optional[str] = None,
        moon_home: Optional[str | Path] = None,
        optimize: bool = True,
        compile_timeout_ms: Optional[int] = None,
    ) -> BuiltEnvArtifact:
        return build_wasm_from_yaml(
            self.to_json(),
            output_wasm_path,
            cache_dir=cache_dir,
            skill_dir=skill_dir,
            emit_adjacent_skill_md=emit_adjacent_skill_md,
            keep_build_dir=keep_build_dir,
            moon_bin=moon_bin,
            moon_home=moon_home,
            optimize=optimize,
            compile_timeout_ms=compile_timeout_ms,
        )

    def build_pool(
        self,
        output_wasm_path: str | Path,
        *,
        skill_dir: Optional[str | Path] = None,
        cache_dir: str | Path = ".songbox_cache",
        num_workers: Optional[int] = None,
        moon_bin: Optional[str] = None,
        moon_home: Optional[str | Path] = None,
        optimize: bool = True,
        compile_timeout_ms: Optional[int] = None,
        **pool_kwargs: Any,
    ) -> SandboxPool:
        """Compile this env to .wasm + SKILL.md and return a ready-to-use SandboxPool."""
        out_wasm = Path(output_wasm_path)
        eff_skill_dir = Path(skill_dir) if skill_dir is not None else out_wasm.parent
        self.build_wasm(
            out_wasm,
            cache_dir=Path(cache_dir) / "env_builder",
            skill_dir=eff_skill_dir,
            moon_bin=moon_bin,
            moon_home=moon_home,
            optimize=optimize,
            compile_timeout_ms=compile_timeout_ms,
        )
        return SandboxPool(
            out_wasm,
            cache_dir=cache_dir,
            num_workers=num_workers,
            skill_dir=eff_skill_dir,
            **pool_kwargs,
        )


def configure_build_parser(b: argparse.ArgumentParser) -> argparse.ArgumentParser:
    b.add_argument("spec", help="Path to YAML or JSON EnvSpec file")
    b.add_argument("-o", "--output", required=True, help="Output .wasm file path")
    b.add_argument("--skill-dir", default=None, help="Directory to write generated SKILL.md")
    b.add_argument("--export-src", default=None, help="Keep generated MoonBit workspace in DIR")
    b.add_argument("--cache-dir", default=None, help="Cache directory for compiled artifacts")
    b.add_argument("--moon-bin", default=None, help="Path to moon compiler binary")
    b.add_argument("--moon-home", default=None, help="MOON_HOME directory")
    b.add_argument("--no-opt", action="store_true", help="Skip wasm-opt -O3 optimization")
    b.add_argument("--timeout-ms", type=int, default=None, help="Compile timeout in milliseconds")
    return b


def run_build_from_args(args: argparse.Namespace) -> int:
    art = build_wasm_from_file(
        args.spec,
        args.output,
        cache_dir=args.cache_dir,
        skill_dir=args.skill_dir,
        emit_adjacent_skill_md=args.skill_dir is None,
        keep_build_dir=args.export_src,
        moon_bin=args.moon_bin,
        moon_home=args.moon_home,
        optimize=not args.no_opt,
        compile_timeout_ms=args.timeout_ms,
    )
    print(
        json.dumps(
            {
                "wasm_path": str(art.wasm_path),
                "skill_md_path": str(art.skill_md_path) if art.skill_md_path else None,
                "wasm_bytes_len": art.wasm_bytes_len,
                "spec_hash": art.spec_hash,
                "cache_hit": art.cache_hit,
                "compile_ms": round(art.compile_ms, 2),
            },
            indent=2,
        )
    )
    return 0


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(
        prog="python -m songbox.builder",
        description="Build native MoonBit Wasm environments from YAML or JSON specs.",
    )
    sub = parser.add_subparsers(dest="command", required=True)
    b = sub.add_parser("build", help="Compile a YAML/JSON spec file to .wasm")
    configure_build_parser(b)

    args = parser.parse_args(argv)
    if args.command == "build":
        return run_build_from_args(args)
    return 1


if __name__ == "__main__":
    sys.exit(main())
