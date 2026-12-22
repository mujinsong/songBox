from __future__ import annotations

import json
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Dict, List, Optional, Sequence, Tuple

from . import _native


@dataclass
class StepOutcome:
    env_id: int
    status: int
    response: Dict[str, Any]
    response_json: str
    prune_branch: bool
    fuel_consumed: int
    memory_bytes: int
    latency_us: int
    trap_kind: Optional[str]
    rolled_back: bool
    state_hash_hex: str
    memory_hash_hex: str

    @classmethod
    def from_dict(cls, d: Dict[str, Any]) -> "StepOutcome":
        raw = d["response_json"]
        try:
            parsed = json.loads(raw)
        except Exception:
            parsed = {"raw": raw}
        return cls(
            env_id=int(d["env_id"]),
            status=int(d["status"]),
            response=parsed,
            response_json=raw,
            prune_branch=bool(d["prune_branch"]),
            fuel_consumed=int(d["fuel_consumed"]),
            memory_bytes=int(d["memory_bytes"]),
            latency_us=int(d["latency_us"]),
            trap_kind=d.get("trap_kind"),
            rolled_back=bool(d["rolled_back"]),
            state_hash_hex=str(d["state_hash_hex"]),
            memory_hash_hex=str(d["memory_hash_hex"]),
        )


@dataclass
class EvalOutcome:
    env_id: int
    status: int
    report: Dict[str, Any]
    report_json: str
    fuel_consumed: int
    latency_us: int
    state_hash_hex: str

    @classmethod
    def from_dict(cls, d: Dict[str, Any]) -> "EvalOutcome":
        raw = d["report_json"]
        try:
            parsed = json.loads(raw)
        except Exception:
            parsed = {"raw": raw}
        return cls(
            env_id=int(d["env_id"]),
            status=int(d["status"]),
            report=parsed,
            report_json=raw,
            fuel_consumed=int(d["fuel_consumed"]),
            latency_us=int(d["latency_us"]),
            state_hash_hex=str(d["state_hash_hex"]),
        )


class SandboxPool:
    """Gymnasium-style high-concurrency vectorized Wasm sandbox pool backed by Rust + Wasmtime."""

    def __init__(
        self,
        wasm_path: str | Path,
        *,
        cache_dir: str | Path = ".songbox_cache",
        num_workers: Optional[int] = None,
        max_memory_bytes: int = 2 * 1024 * 1024,
        keep_resident_bytes: int = 256 * 1024,
        default_fuel_budget: int = 2_000_000,
        default_epoch_deadline_ms: int = 200,
        base_clock_ms: int = 1_700_000_000_000,
        clock_step_delta_ms: int = 1_000,
        codec: str = "json",
        allow_clock: bool = True,
        allow_rng: bool = True,
        allow_memfs: bool = True,
        allow_outbox: bool = True,
        max_trajectory_records: int = 8_192,
    ) -> None:
        self.wasm_path = str(wasm_path)
        self._inner = _native.NativeSandboxPool(
            self.wasm_path,
            cache_dir=str(cache_dir),
            num_workers=num_workers,
            max_memory_bytes=max_memory_bytes,
            keep_resident_bytes=keep_resident_bytes,
            default_fuel_budget=default_fuel_budget,
            default_epoch_deadline_ms=default_epoch_deadline_ms,
            base_clock_ms=base_clock_ms,
            clock_step_delta_ms=clock_step_delta_ms,
            codec=codec,
            allow_clock=allow_clock,
            allow_rng=allow_rng,
            allow_memfs=allow_memfs,
            allow_outbox=allow_outbox,
            max_trajectory_records=max_trajectory_records,
        )

    def create_envs(
        self,
        count: int,
        *,
        base_seed: int = 42,
        init_config: Optional[Dict[str, Any]] = None,
    ) -> List[int]:
        cfg_json = json.dumps(init_config or {}, separators=(",", ":"))
        return list(self._inner.create_envs(count, base_seed, cfg_json))

    def reset_batch(
        self,
        env_ids: Sequence[int],
        seeds: Optional[Sequence[int]] = None,
        configs: Optional[Sequence[Dict[str, Any]]] = None,
    ) -> List[StepOutcome]:
        id_list = [int(i) for i in env_ids]
        seed_list = [int(s) for s in seeds] if seeds is not None else list(range(len(id_list)))
        cfg_list = (
            [json.dumps(c, separators=(",", ":")) for c in configs]
            if configs is not None
            else ["{}" for _ in id_list]
        )
        raw = json.loads(self._inner.reset_batch(id_list, seed_list, cfg_list))
        return [StepOutcome.from_dict(d) for d in raw]

    @staticmethod
    def _encode_action(action: str | Dict[str, Any]) -> str:
        return action if isinstance(action, str) else json.dumps(action, separators=(",", ":"))

    def step(
        self,
        env_id: int,
        action: str | Dict[str, Any],
        *,
        fuel_budget: Optional[int] = None,
        epoch_deadline_ms: Optional[int] = None,
    ) -> StepOutcome:
        raw = json.loads(
            self._inner.step(
                int(env_id),
                self._encode_action(action),
                fuel_budget,
                epoch_deadline_ms,
            )
        )
        return StepOutcome.from_dict(raw)

    def step_transactional(
        self,
        env_id: int,
        action: str | Dict[str, Any],
        *,
        fuel_budget: Optional[int] = None,
        epoch_deadline_ms: Optional[int] = None,
    ) -> StepOutcome:
        raw = json.loads(
            self._inner.step_transactional(
                int(env_id),
                self._encode_action(action),
                fuel_budget,
                epoch_deadline_ms,
            )
        )
        return StepOutcome.from_dict(raw)

    def step_batch(
        self,
        env_ids: Sequence[int],
        actions: Sequence[str | Dict[str, Any]],
        *,
        transactional: bool = True,
        fuel_budget: Optional[int] = None,
        epoch_deadline_ms: Optional[int] = None,
    ) -> List[StepOutcome]:
        id_list = [int(i) for i in env_ids]
        act_list = [self._encode_action(a) for a in actions]
        raw = json.loads(
            self._inner.step_batch(
                id_list, act_list, transactional, fuel_budget, epoch_deadline_ms
            )
        )
        return [StepOutcome.from_dict(d) for d in raw]

    def snapshot(self, env_id: int) -> int:
        return int(self._inner.snapshot(int(env_id)))

    def fork(self, snapshot_id: int, *, branch_seed_offset: Optional[int] = None) -> int:
        return int(self._inner.fork(int(snapshot_id), branch_seed_offset))

    def fork_n(
        self,
        snapshot_id: int,
        count: int,
        *,
        branch_seed_offset: Optional[int] = None,
    ) -> List[int]:
        return list(self._inner.fork_n(int(snapshot_id), int(count), branch_seed_offset))

    def rollback(self, env_id: int, snapshot_id: int) -> None:
        self._inner.rollback(int(env_id), int(snapshot_id))

    def state_hash(self, env_id: int) -> str:
        return str(self._inner.state_hash(int(env_id)))

    def memory_hash(self, env_id: int) -> str:
        return str(self._inner.memory_hash(int(env_id)))

    def evaluate(self, env_id: int) -> EvalOutcome:
        raw = json.loads(self._inner.evaluate(int(env_id)))
        return EvalOutcome.from_dict(raw)

    def evaluate_batch(self, env_ids: Sequence[int]) -> List[EvalOutcome]:
        raw = json.loads(self._inner.evaluate_batch([int(i) for i in env_ids]))
        return [EvalOutcome.from_dict(d) for d in raw]

    def register_http_stub(
        self, endpoint: str, query: str | Dict[str, Any], response: str | Dict[str, Any]
    ) -> None:
        q_str = query if isinstance(query, str) else json.dumps(query, separators=(",", ":"))
        r_str = response if isinstance(response, str) else json.dumps(response, separators=(",", ":"))
        self._inner.register_http_stub(endpoint, q_str, r_str)

    def read_memfs(self, env_id: int, path: str) -> Optional[bytes]:
        data = self._inner.read_memfs(int(env_id), path)
        return bytes(data) if data is not None else None

    def write_memfs(self, env_id: int, path: str, data: bytes | str) -> bool:
        raw = data.encode("utf-8") if isinstance(data, str) else data
        return bool(self._inner.write_memfs(int(env_id), path, list(raw)))

    def drain_outbox(self, env_id: int) -> List[Dict[str, Any]]:
        return json.loads(self._inner.drain_outbox(int(env_id)))

    def snapshot_stats(self, snapshot_id: int) -> Tuple[int, int, int, bool]:
        """Returns `(logical_bytes, stored_bytes, reused_cow_pages, is_cow_tier)`."""
        return self._inner.snapshot_stats(int(snapshot_id))

    def pool_metrics(self) -> Dict[str, Any]:
        return json.loads(self._inner.pool_metrics())

    def telemetry_snapshot(self) -> Dict[str, Any]:
        return json.loads(self._inner.telemetry_snapshot())

    def drain_trajectories(self) -> List[Dict[str, Any]]:
        return json.loads(self._inner.drain_trajectories())

    def export_trajectories_jsonl(self, path: str | Path) -> int:
        return int(self._inner.export_trajectories_jsonl(str(path)))

    def remove_env(self, env_id: int) -> bool:
        return bool(self._inner.remove_env(int(env_id)))

    def handle_mcp_rpc(
        self,
        skill_dir: str | Path,
        env_id: int,
        request: str | Dict[str, Any],
        *,
        fuel_budget: Optional[int] = None,
    ) -> Dict[str, Any]:
        req_str = request if isinstance(request, str) else json.dumps(request)
        raw = self._inner.handle_mcp_rpc(str(skill_dir), int(env_id), req_str, fuel_budget)
        return json.loads(raw)
