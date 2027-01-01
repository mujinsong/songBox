from __future__ import annotations

import json
import os
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable, Dict, List, Optional, Tuple

from . import _native


@dataclass
class DistilledDiagnostics:
    ok: bool
    check_latency_ms: float
    error_count: int
    compact_prompt: str
    estimated_tokens: int
    items: List[Dict[str, Any]]

    @classmethod
    def from_dict(cls, d: Dict[str, Any]) -> "DistilledDiagnostics":
        return cls(
            ok=bool(d["ok"]),
            check_latency_ms=float(d["check_latency_ms"]),
            error_count=int(d["error_count"]),
            compact_prompt=str(d["compact_prompt"]),
            estimated_tokens=int(d["estimated_tokens"]),
            items=list(d["items"]),
        )


@dataclass
class CodeModeExecResult:
    ok: bool
    cache_hit: bool
    compile_ms: float
    exec_us: int
    return_value: int
    fuel_consumed: int
    skill_hash: str
    diagnostics: Optional[DistilledDiagnostics]
    trap_kind: Optional[str] = None

    @classmethod
    def from_dict(cls, d: Dict[str, Any]) -> "CodeModeExecResult":
        diag = DistilledDiagnostics.from_dict(d["diagnostics"]) if d.get("diagnostics") else None
        return cls(
            ok=bool(d["ok"]),
            cache_hit=bool(d["cache_hit"]),
            compile_ms=float(d["compile_ms"]),
            exec_us=int(d["exec_us"]),
            return_value=int(d["return_value"]),
            fuel_consumed=int(d["fuel_consumed"]),
            skill_hash=str(d["skill_hash"]),
            diagnostics=diag,
            trap_kind=d.get("trap_kind"),
        )


class CodeModeEngine:
    """4-step MoonBit static self-healing pipeline + JIT `.cwasm` skill promotion cache."""

    def __init__(
        self,
        workspace_dir: str | Path,
        *,
        cache_dir: str | Path = ".songbox_cache/codemode",
        moon_bin: str = "moon",
        moon_home: Optional[str | Path] = None,
        max_script_bytes: int = 131_072,
        compile_timeout_ms: int = 15_000,
    ) -> None:
        resolved_home = str(moon_home) if moon_home is not None else os.environ.get("MOON_HOME")
        self._inner = _native.NativeCodeModeEngine(
            str(workspace_dir),
            cache_dir=str(cache_dir),
            moon_bin=str(moon_bin),
            moon_home=resolved_home,
            max_script_bytes=int(max_script_bytes),
            compile_timeout_ms=int(compile_timeout_ms),
        )

    @staticmethod
    def schema_to_mbti(pkg_name: str, tools: List[Dict[str, Any]]) -> Dict[str, Any]:
        return json.loads(_native.NativeCodeModeEngine.schema_to_mbti(pkg_name, json.dumps(tools)))

    def register_symbols(self, symbols: List[str]) -> None:
        self._inner.register_symbols(symbols)

    def check_and_distill(self, script_src: str) -> DistilledDiagnostics:
        return DistilledDiagnostics.from_dict(json.loads(self._inner.check_and_distill(script_src)))

    def run_script_jit(
        self,
        script_src: str,
        *,
        param: int = 0,
        fuel_budget: int = 2_000_000,
        epoch_deadline_ms: Optional[int] = None,
    ) -> CodeModeExecResult:
        if int(fuel_budget) <= 0:
            raise ValueError("fuel_budget must be positive")
        if epoch_deadline_ms is not None and int(epoch_deadline_ms) <= 0:
            raise ValueError("epoch_deadline_ms must be positive")
        return CodeModeExecResult.from_dict(
            json.loads(
                self._inner.run_script_jit(
                    script_src,
                    int(param),
                    int(fuel_budget),
                    int(epoch_deadline_ms) if epoch_deadline_ms is not None else None,
                )
            )
        )

    def self_heal_loop(
        self,
        initial_src: str,
        fix_fn: Callable[[str, DistilledDiagnostics], str],
        *,
        param: int = 0,
        max_rounds: int = 3,
        fuel_budget: int = 2_000_000,
        epoch_deadline_ms: Optional[int] = None,
    ) -> Tuple[CodeModeExecResult, List[DistilledDiagnostics]]:
        if max_rounds <= 0:
            raise ValueError("max_rounds must be positive")
        if int(fuel_budget) <= 0:
            raise ValueError("fuel_budget must be positive")
        if epoch_deadline_ms is not None and int(epoch_deadline_ms) <= 0:
            raise ValueError("epoch_deadline_ms must be positive")
        history: List[DistilledDiagnostics] = []
        src = initial_src
        last_checked_src: Optional[str] = None
        for _ in range(max_rounds):
            last_checked_src = src
            diag = self.check_and_distill(src)
            history.append(diag)
            if diag.ok:
                return (
                    self.run_script_jit(
                        src,
                        param=param,
                        fuel_budget=fuel_budget,
                        epoch_deadline_ms=epoch_deadline_ms,
                    ),
                    history,
                )
            src = fix_fn(src, diag)
        if history and src == last_checked_src and not history[-1].ok:
            return (
                CodeModeExecResult(
                    ok=False,
                    cache_hit=False,
                    compile_ms=history[-1].check_latency_ms,
                    exec_us=0,
                    return_value=0,
                    fuel_consumed=0,
                    skill_hash="",
                    diagnostics=history[-1],
                    trap_kind=None,
                ),
                history,
            )
        return (
            self.run_script_jit(
                src,
                param=param,
                fuel_budget=fuel_budget,
                epoch_deadline_ms=epoch_deadline_ms,
            ),
            history,
        )

    def cached_skill_count(self) -> int:
        return int(self._inner.cached_skill_count())

    def run_atomic_workflow(
        self,
        pool: Any,
        env_id: int,
        script_src: str,
        actions_builder: Callable[[CodeModeExecResult], List[Dict[str, Any]]],
        *,
        param: int = 0,
        fuel_budget: int = 2_000_000,
        epoch_deadline_ms: Optional[int] = None,
    ) -> Dict[str, Any]:
        """Step 3 of Code Mode: JIT cache/compile check -> snapshot -> execute -> atomic rollback on fault."""
        if int(fuel_budget) <= 0:
            raise ValueError("fuel_budget must be positive")
        if epoch_deadline_ms is not None and int(epoch_deadline_ms) <= 0:
            raise ValueError("epoch_deadline_ms must be positive")
        exec_res = self.run_script_jit(
            script_src,
            param=param,
            fuel_budget=fuel_budget,
            epoch_deadline_ms=epoch_deadline_ms,
        )
        if not exec_res.ok:
            if exec_res.diagnostics is not None:
                return {
                    "ok": False,
                    "stage": "static_check",
                    "rolled_back": False,
                    "trap_kind": None,
                    "diagnostics": exec_res.diagnostics,
                    "exec": None,
                    "steps": [],
                }
            pre_snap = pool.snapshot(env_id)
            try:
                pool.rollback(env_id, pre_snap)
            finally:
                pool.remove_snapshot(pre_snap)
            return {
                "ok": False,
                "stage": "jit_exec",
                "rolled_back": True,
                "trap_kind": exec_res.trap_kind,
                "diagnostics": None,
                "exec": exec_res,
                "steps": [],
            }
        diag = DistilledDiagnostics(
            ok=True,
            check_latency_ms=exec_res.compile_ms,
            error_count=0,
            compact_prompt="OK",
            estimated_tokens=1,
            items=[],
        )
        pre_snap = pool.snapshot(env_id)
        try:
            steps = []
            try:
                for action in actions_builder(exec_res):
                    out = pool.step_transactional(
                        env_id,
                        action,
                        fuel_budget=fuel_budget,
                        epoch_deadline_ms=epoch_deadline_ms,
                    )
                    steps.append(out)
                    if out.status != 0 or out.trap_kind is not None:
                        pool.rollback(env_id, pre_snap)
                        return {
                            "ok": False,
                            "stage": "tool_step",
                            "rolled_back": True,
                            "trap_kind": out.trap_kind,
                            "diagnostics": None,
                            "exec": exec_res,
                            "steps": steps,
                        }
            except Exception:
                pool.rollback(env_id, pre_snap)
                raise
            return {
                "ok": True,
                "stage": "committed",
                "rolled_back": False,
                "trap_kind": None,
                "diagnostics": diag,
                "exec": exec_res,
                "steps": steps,
            }
        finally:
            pool.remove_snapshot(pre_snap)

    @property
    def closed(self) -> bool:
        return bool(self._inner.closed)

    def close(self) -> None:
        self._inner.close()

    def __enter__(self) -> "CodeModeEngine":
        return self

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        self.close()
