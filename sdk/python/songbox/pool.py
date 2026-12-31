from __future__ import annotations

import hashlib
import json
import os
import tempfile
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Dict, List, Optional, Sequence, Tuple

from . import _native

StepOutcome = _native.StepOutcome
EvalOutcome = _native.EvalOutcome
ATIF_SCHEMA_VERSION = "ATIF-v1.6"


def _ensure_seq(val: Any, name: str) -> None:
    if isinstance(val, (str, bytes, bytearray, dict)):
        raise TypeError(f"{name} must be a sequence, not {type(val).__name__}")


@dataclass(frozen=True)
class BuiltinEnvAsset:
    """Bundled precompiled Wasm environment shipped inside the SongBox Python wheel."""

    name: str
    wasm_path: Path
    skill_dir: Path
    skill_md_path: Path
    version: str
    wasm_sha256: str


_BUILTIN_ASSETS_ROOT = Path(__file__).resolve().parent / "assets"


def _default_user_cache_dir(env_name: str = "default") -> Path:
    uid_fn = getattr(os, "getuid", None)
    uid_tag = str(uid_fn()) if callable(uid_fn) else "default"
    return Path(tempfile.gettempdir()) / f"songbox_cache_{uid_tag}" / env_name


def _parse_skill_version(skill_md: Path) -> str:
    try:
        for line in skill_md.read_text(encoding="utf-8").splitlines():
            stripped = line.strip()
            if stripped.startswith("version:"):
                val = stripped.split(":", 1)[1].strip().strip('"').strip("'")
                if val:
                    return val
    except OSError:
        pass
    return "0.1.0"


def resolve_builtin_env(name: str = "finrisk") -> BuiltinEnvAsset:
    """Resolve a bundled precompiled environment asset without any source-tree dependency."""
    normalized = name.strip().lower()
    if normalized in ("finrisk", "finrisk-env", "finrisk_env"):
        skill_dir = _BUILTIN_ASSETS_ROOT / "finrisk"
        wasm_path = skill_dir / "finrisk_env.wasm"
        skill_md_path = skill_dir / "SKILL.md"
        if not wasm_path.is_file() or not skill_md_path.is_file():
            raise FileNotFoundError(
                f"Bundled built-in environment 'finrisk' is missing under {skill_dir}. "
                "Reinstall the SongBox wheel built with bundled assets."
            )
        digest = hashlib.sha256(wasm_path.read_bytes()).hexdigest()
        return BuiltinEnvAsset(
            name="finrisk",
            wasm_path=wasm_path,
            skill_dir=skill_dir,
            skill_md_path=skill_md_path,
            version=_parse_skill_version(skill_md_path),
            wasm_sha256=digest,
        )
    raise ValueError(
        f"Unknown built-in precompiled environment '{name}'. Available built-ins: finrisk."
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
        allow_clock: Optional[bool] = None,
        allow_rng: Optional[bool] = None,
        allow_memfs: Optional[bool] = None,
        allow_http: Optional[bool] = None,
        allow_outbox: Optional[bool] = None,
        skill_dir: Optional[str | Path] = None,
        max_trajectory_records: int = 8_192,
        eager_state_hash: bool = False,
    ) -> None:
        if skill_dir is not None:
            pol = json.loads(
                _native.NativeSkillPackage.from_dir(str(skill_dir)).capability_policy_json()
            )
            eff_clock = bool(pol["allow_clock"]) if allow_clock is None else bool(allow_clock)
            eff_rng = bool(pol["allow_rng"]) if allow_rng is None else bool(allow_rng)
            eff_memfs = bool(pol["allow_memfs"]) if allow_memfs is None else bool(allow_memfs)
            eff_http = bool(pol["allowed_http_prefixes"]) if allow_http is None else bool(allow_http)
            eff_outbox = bool(pol["allow_outbox"]) if allow_outbox is None else bool(allow_outbox)
        else:
            eff_clock = True if allow_clock is None else bool(allow_clock)
            eff_rng = True if allow_rng is None else bool(allow_rng)
            eff_memfs = True if allow_memfs is None else bool(allow_memfs)
            eff_http = True if allow_http is None else bool(allow_http)
            eff_outbox = True if allow_outbox is None else bool(allow_outbox)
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
            allow_clock=eff_clock,
            allow_rng=eff_rng,
            allow_memfs=eff_memfs,
            allow_http=eff_http,
            allow_outbox=eff_outbox,
            max_trajectory_records=max_trajectory_records,
            eager_state_hash=eager_state_hash,
        )

    @classmethod
    def from_builtin(
        cls,
        name: str = "finrisk",
        *,
        cache_dir: Optional[str | Path] = None,
        skill_dir: Optional[str | Path] = None,
        **kwargs: Any,
    ) -> "SandboxPool":
        """Open a `SandboxPool` directly from a bundled precompiled environment asset."""
        asset = resolve_builtin_env(name)
        eff_cache = (
            Path(cache_dir)
            if cache_dir is not None
            else _default_user_cache_dir(f"{asset.name}_{asset.wasm_sha256[:12]}")
        )
        eff_skill = asset.skill_dir if skill_dir is None else skill_dir
        return cls(
            asset.wasm_path,
            cache_dir=eff_cache,
            skill_dir=eff_skill,
            **kwargs,
        )

    def create_envs(
        self,
        count: int,
        *,
        base_seed: int = 42,
        init_config: Optional[str | Dict[str, Any]] = None,
    ) -> List[int]:
        if init_config is None:
            cfg_arg: Any = "{}"
        elif isinstance(init_config, (str, dict)):
            cfg_arg = init_config
        else:
            cfg_arg = json.dumps(init_config, separators=(",", ":"))
        return list(self._inner.create_envs(count, base_seed, cfg_arg))

    def reset_batch(
        self,
        env_ids: Sequence[int],
        seeds: Optional[Sequence[int]] = None,
        configs: Optional[Sequence[str | Dict[str, Any]]] = None,
    ) -> List[StepOutcome]:
        _ensure_seq(env_ids, "env_ids")
        if seeds is not None:
            _ensure_seq(seeds, "seeds")
        if configs is not None:
            _ensure_seq(configs, "configs")
        id_list = [int(i) for i in env_ids]
        if seeds is not None:
            seed_list = [int(s) for s in seeds]
            if len(seed_list) != len(id_list):
                raise RuntimeError(
                    f"reset_batch seeds length ({len(seed_list)}) must match env_ids length ({len(id_list)})"
                )
        else:
            seed_list = []
        if configs is not None:
            cfg_seq = configs if isinstance(configs, (list, tuple)) else list(configs)
            if len(cfg_seq) != len(id_list):
                raise RuntimeError(
                    f"reset_batch config_jsons length ({len(cfg_seq)}) must match env_ids length ({len(id_list)})"
                )
        else:
            cfg_seq = []
        return self._inner.reset_batch(id_list, seed_list, cfg_seq)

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
        return self._inner.step(
            int(env_id),
            action if isinstance(action, (str, dict)) else self._encode_action(action),
            fuel_budget,
            epoch_deadline_ms,
        )

    def step_transactional(
        self,
        env_id: int,
        action: str | Dict[str, Any],
        *,
        fuel_budget: Optional[int] = None,
        epoch_deadline_ms: Optional[int] = None,
    ) -> StepOutcome:
        return self._inner.step_transactional(
            int(env_id),
            action if isinstance(action, (str, dict)) else self._encode_action(action),
            fuel_budget,
            epoch_deadline_ms,
        )

    def step_batch(
        self,
        env_ids: Sequence[int],
        actions: Sequence[str | Dict[str, Any]],
        *,
        transactional: bool = True,
        fuel_budget: Optional[int] = None,
        epoch_deadline_ms: Optional[int] = None,
    ) -> List[StepOutcome]:
        _ensure_seq(env_ids, "env_ids")
        _ensure_seq(actions, "actions")
        id_list = env_ids if isinstance(env_ids, list) else [int(i) for i in env_ids]
        return self._inner.step_batch(
            id_list, actions, transactional, fuel_budget, epoch_deadline_ms
        )

    def step_batch_same_action(
        self,
        env_ids: Sequence[int],
        action: str | Dict[str, Any],
        *,
        transactional: bool = True,
        fuel_budget: Optional[int] = None,
        epoch_deadline_ms: Optional[int] = None,
    ) -> List[StepOutcome]:
        _ensure_seq(env_ids, "env_ids")
        id_list = env_ids if isinstance(env_ids, list) else [int(i) for i in env_ids]
        return self._inner.step_batch_same_action(
            id_list,
            action if isinstance(action, (str, dict)) else self._encode_action(action),
            transactional,
            fuel_budget,
            epoch_deadline_ms,
        )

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

    def state_hash_batch(self, env_ids: Sequence[int]) -> List[str]:
        _ensure_seq(env_ids, "env_ids")
        id_list = env_ids if isinstance(env_ids, list) else [int(i) for i in env_ids]
        return list(self._inner.state_hash_batch(id_list))

    def memory_hash(self, env_id: int) -> str:
        return str(self._inner.memory_hash(int(env_id)))

    def evaluate(self, env_id: int) -> EvalOutcome:
        return self._inner.evaluate(int(env_id))

    def evaluate_batch(self, env_ids: Sequence[int]) -> List[EvalOutcome]:
        _ensure_seq(env_ids, "env_ids")
        id_list = env_ids if isinstance(env_ids, list) else [int(i) for i in env_ids]
        return self._inner.evaluate_batch(id_list)

    def register_http_stub(
        self, endpoint: str, query: str | Dict[str, Any], response: str | Dict[str, Any]
    ) -> None:
        q_str = query if isinstance(query, str) else json.dumps(query, separators=(",", ":"))
        r_str = response if isinstance(response, str) else json.dumps(response, separators=(",", ":"))
        self._inner.register_http_stub(endpoint, q_str, r_str)

    def read_memfs(self, env_id: int, path: str) -> Optional[bytes]:
        return self._inner.read_memfs(int(env_id), path)

    def write_memfs(
        self, env_id: int, path: str, data: bytes | bytearray | memoryview | str
    ) -> bool:
        if isinstance(data, str):
            raw = data.encode("utf-8")
        elif isinstance(data, bytes):
            raw = data
        else:
            raw = bytes(data)
        return bool(self._inner.write_memfs(int(env_id), path, raw))

    def drain_outbox(self, env_id: int) -> List[Dict[str, Any]]:
        return json.loads(self._inner.drain_outbox(int(env_id)))

    def snapshot_stats(self, snapshot_id: int) -> Tuple[int, int, int, bool]:
        """Returns `(logical_bytes, stored_bytes, reused_cow_blocks, is_large_cow_tier)`."""
        return self._inner.snapshot_stats(int(snapshot_id))

    def pool_metrics(self) -> Dict[str, Any]:
        return json.loads(self._inner.pool_metrics())

    def telemetry_snapshot(self) -> Dict[str, Any]:
        return json.loads(self._inner.telemetry_snapshot())

    def drain_trajectories(self) -> List[Dict[str, Any]]:
        return json.loads(self._inner.drain_trajectories())

    def export_trajectories_jsonl(self, path: str | Path) -> int:
        return int(self._inner.export_trajectories_jsonl(str(path)))

    def export_atif(
        self,
        env_id: int,
        *,
        agent_name: Optional[str] = None,
        agent_version: Optional[str] = None,
        model_name: Optional[str] = None,
        session_id_prefix: Optional[str] = None,
        notes: Optional[str] = None,
    ) -> Dict[str, Any]:
        """Exports one environment's full episode history as a Harbor ATIF-v1.6 dict."""
        raw = self._inner.export_atif_json(
            int(env_id),
            agent_name=agent_name,
            agent_version=agent_version,
            model_name=model_name,
            session_id_prefix=session_id_prefix,
            notes=notes,
        )
        return json.loads(raw)

    def export_atif_batch(
        self,
        env_ids: Sequence[int],
        *,
        agent_name: Optional[str] = None,
        agent_version: Optional[str] = None,
        model_name: Optional[str] = None,
        session_id_prefix: Optional[str] = None,
        notes: Optional[str] = None,
    ) -> List[Dict[str, Any]]:
        """Exports multiple environments' episode histories as Harbor ATIF-v1.6 dicts."""
        _ensure_seq(env_ids, "env_ids")
        id_list = env_ids if isinstance(env_ids, list) else [int(i) for i in env_ids]
        raw = self._inner.export_atif_batch_json(
            id_list,
            agent_name=agent_name,
            agent_version=agent_version,
            model_name=model_name,
            session_id_prefix=session_id_prefix,
            notes=notes,
        )
        return json.loads(raw)

    def save_atif(
        self,
        env_id: int,
        path: str | Path,
        *,
        agent_name: Optional[str] = None,
        agent_version: Optional[str] = None,
        model_name: Optional[str] = None,
        session_id_prefix: Optional[str] = None,
        notes: Optional[str] = None,
    ) -> int:
        """Writes one environment's Harbor ATIF-v1.6 trajectory as pretty JSON; returns step count."""
        return int(
            self._inner.write_atif_file(
                int(env_id),
                str(path),
                agent_name=agent_name,
                agent_version=agent_version,
                model_name=model_name,
                session_id_prefix=session_id_prefix,
                notes=notes,
            )
        )

    def export_atif_jsonl(
        self,
        env_ids: Sequence[int],
        path: str | Path,
        *,
        agent_name: Optional[str] = None,
        agent_version: Optional[str] = None,
        model_name: Optional[str] = None,
        session_id_prefix: Optional[str] = None,
        notes: Optional[str] = None,
    ) -> int:
        """Writes multiple environments' Harbor ATIF-v1.6 trajectories as JSONL; returns count written."""
        _ensure_seq(env_ids, "env_ids")
        id_list = env_ids if isinstance(env_ids, list) else [int(i) for i in env_ids]
        return int(
            self._inner.export_atif_jsonl(
                id_list,
                str(path),
                agent_name=agent_name,
                agent_version=agent_version,
                model_name=model_name,
                session_id_prefix=session_id_prefix,
                notes=notes,
            )
        )

    def remove_env(self, env_id: int) -> bool:
        return bool(self._inner.remove_env(int(env_id)))

    def remove_envs(self, env_ids: Sequence[int]) -> int:
        _ensure_seq(env_ids, "env_ids")
        id_list = env_ids if isinstance(env_ids, list) else [int(i) for i in env_ids]
        return int(self._inner.remove_envs(id_list))

    def remove_snapshot(self, snapshot_id: int) -> bool:
        return bool(self._inner.remove_snapshot(int(snapshot_id)))

    def export_snapshot(self, snapshot_id: int) -> bytes:
        return bytes(self._inner.export_snapshot(int(snapshot_id)))

    def import_snapshot(self, blob: bytes | bytearray | memoryview) -> int:
        return int(self._inner.import_snapshot(bytes(blob)))

    def handle_mcp_rpc(
        self,
        skill_dir: str | Path,
        env_id: int,
        request: str | Dict[str, Any] | List[Dict[str, Any]],
        *,
        fuel_budget: Optional[int] = None,
        epoch_deadline_ms: Optional[int] = None,
    ) -> Any:
        req_str = request if isinstance(request, str) else json.dumps(request)
        raw = self._inner.handle_mcp_rpc(
            str(skill_dir), int(env_id), req_str, fuel_budget, epoch_deadline_ms
        )
        return json.loads(raw)

    @property
    def closed(self) -> bool:
        return bool(self._inner.closed)

    def close(self) -> None:
        self._inner.close()

    def __enter__(self) -> "SandboxPool":
        return self

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        self.close()
