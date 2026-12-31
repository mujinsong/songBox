from __future__ import annotations

from typing import Any, List, Optional, Tuple

class StepOutcome:
    env_id: int
    status: int
    response_json: str
    prune_branch: bool
    fuel_consumed: int
    memory_bytes: int
    latency_us: int
    trap_kind: Optional[str]
    rolled_back: bool
    state_hash_hex: str
    memory_hash_hex: str

    @property
    def response(self) -> Any: ...
    def __repr__(self) -> str: ...

class EvalOutcome:
    env_id: int
    status: int
    report_json: str
    fuel_consumed: int
    latency_us: int
    state_hash_hex: str
    score: float
    hard_gate_passed: bool

    @property
    def report(self) -> Any: ...
    def __repr__(self) -> str: ...

class NativeSandboxPool:
    def __init__(
        self,
        wasm_path: str,
        cache_dir: str = ".songbox_cache",
        num_workers: Optional[int] = None,
        max_memory_bytes: int = 2097152,
        keep_resident_bytes: int = 262144,
        default_fuel_budget: int = 2000000,
        default_epoch_deadline_ms: int = 200,
        base_clock_ms: int = 1700000000000,
        clock_step_delta_ms: int = 1000,
        codec: str = "json",
        allow_clock: bool = True,
        allow_rng: bool = True,
        allow_memfs: bool = True,
        allow_http: bool = True,
        allow_outbox: bool = True,
        max_trajectory_records: int = 8192,
        eager_state_hash: bool = False,
    ) -> None: ...
    def create_envs(
        self,
        count: int,
        base_seed: int = 42,
        init_config_json: Any = "{}",
    ) -> List[int]: ...
    def reset_batch(
        self,
        env_ids: List[int],
        seeds: List[int],
        config_jsons: Any,
    ) -> List[StepOutcome]: ...
    def step(
        self,
        env_id: int,
        action: Any,
        fuel_budget: Optional[int] = None,
        epoch_deadline_ms: Optional[int] = None,
    ) -> StepOutcome: ...
    def step_transactional(
        self,
        env_id: int,
        action: Any,
        fuel_budget: Optional[int] = None,
        epoch_deadline_ms: Optional[int] = None,
    ) -> StepOutcome: ...
    def step_batch(
        self,
        env_ids: List[int],
        actions: Any,
        transactional: bool = True,
        fuel_budget: Optional[int] = None,
        epoch_deadline_ms: Optional[int] = None,
    ) -> List[StepOutcome]: ...
    def step_batch_same_action(
        self,
        env_ids: List[int],
        action: Any,
        transactional: bool = True,
        fuel_budget: Optional[int] = None,
        epoch_deadline_ms: Optional[int] = None,
    ) -> List[StepOutcome]: ...
    def snapshot(self, env_id: int) -> int: ...
    def fork(
        self, snapshot_id: int, branch_seed_offset: Optional[int] = None
    ) -> int: ...
    def fork_n(
        self,
        snapshot_id: int,
        count: int,
        branch_seed_offset: Optional[int] = None,
    ) -> List[int]: ...
    def rollback(self, env_id: int, snapshot_id: int) -> None: ...
    def state_hash(self, env_id: int) -> str: ...
    def state_hash_batch(self, env_ids: List[int]) -> List[str]: ...
    def memory_hash(self, env_id: int) -> str: ...
    def evaluate(self, env_id: int) -> EvalOutcome: ...
    def evaluate_batch(self, env_ids: List[int]) -> List[EvalOutcome]: ...
    def register_http_stub(
        self, endpoint: str, query_json: str, response_json: str
    ) -> None: ...
    def read_memfs(self, env_id: int, path: str) -> Optional[bytes]: ...
    def write_memfs(self, env_id: int, path: str, data: bytes | bytearray | memoryview) -> bool: ...
    def drain_outbox(self, env_id: int) -> str: ...
    def snapshot_stats(self, snapshot_id: int) -> Tuple[int, int, int, bool]: ...
    def pool_metrics(self) -> str: ...
    def telemetry_snapshot(self) -> str: ...
    def drain_trajectories(self) -> str: ...
    def export_trajectories_jsonl(self, path: str) -> int: ...
    def export_atif_json(
        self,
        env_id: int,
        agent_name: Optional[str] = None,
        agent_version: Optional[str] = None,
        model_name: Optional[str] = None,
        session_id_prefix: Optional[str] = None,
        notes: Optional[str] = None,
    ) -> str: ...
    def export_atif_batch_json(
        self,
        env_ids: List[int],
        agent_name: Optional[str] = None,
        agent_version: Optional[str] = None,
        model_name: Optional[str] = None,
        session_id_prefix: Optional[str] = None,
        notes: Optional[str] = None,
    ) -> str: ...
    def write_atif_file(
        self,
        env_id: int,
        path: str,
        agent_name: Optional[str] = None,
        agent_version: Optional[str] = None,
        model_name: Optional[str] = None,
        session_id_prefix: Optional[str] = None,
        notes: Optional[str] = None,
    ) -> int: ...
    def export_atif_jsonl(
        self,
        env_ids: List[int],
        path: str,
        agent_name: Optional[str] = None,
        agent_version: Optional[str] = None,
        model_name: Optional[str] = None,
        session_id_prefix: Optional[str] = None,
        notes: Optional[str] = None,
    ) -> int: ...
    def remove_env(self, env_id: int) -> bool: ...
    def remove_envs(self, env_ids: List[int]) -> int: ...
    def remove_snapshot(self, snapshot_id: int) -> bool: ...
    def export_snapshot(self, snapshot_id: int) -> bytes: ...
    def import_snapshot(self, blob: bytes | bytearray | memoryview) -> int: ...
    def handle_mcp_rpc(
        self,
        skill_dir: str,
        env_id: int,
        request_json: str,
        fuel_budget: Optional[int] = None,
        epoch_deadline_ms: Optional[int] = None,
    ) -> str: ...
    @property
    def closed(self) -> bool: ...
    def close(self) -> None: ...

class NativeCodeModeEngine:
    def __init__(
        self,
        workspace_dir: str,
        cache_dir: str = ".songbox_cache/codemode",
        moon_bin: str = "moon",
        moon_home: Optional[str] = None,
        max_script_bytes: int = 131072,
        compile_timeout_ms: int = 15000,
    ) -> None: ...
    @staticmethod
    def schema_to_mbti(pkg_name: str, tools_json: str) -> str: ...
    def register_symbols(self, symbols: List[str]) -> None: ...
    def check_and_distill(self, script_src: str) -> str: ...
    def run_script_jit(
        self,
        script_src: str,
        param: int = 0,
        fuel_budget: int = 2000000,
        epoch_deadline_ms: Optional[int] = None,
    ) -> str: ...
    def cached_skill_count(self) -> int: ...
    @property
    def closed(self) -> bool: ...
    def close(self) -> None: ...

class NativeSkillPackage:
    @staticmethod
    def from_dir(dir: str) -> NativeSkillPackage: ...
    def to_openai_tools_json(self) -> str: ...
    def to_mcp_tools_json(self) -> str: ...
    def to_mbti_json(self, pkg_name: str) -> str: ...
    def capability_policy_json(self) -> str: ...
    def metadata_json(self) -> str: ...

def build_env_wasm(
    spec_str: str,
    output_wasm_path: str,
    cache_dir: Optional[str] = None,
    skill_dir: Optional[str] = None,
    emit_adjacent_skill_md: bool = False,
    keep_build_dir: Optional[str] = None,
    moon_bin: Optional[str] = None,
    moon_home: Optional[str] = None,
    optimize: bool = True,
    compile_timeout_ms: Optional[int] = None,
) -> str: ...

def parse_yaml_to_json(spec_str: str) -> str: ...

def render_env_sources(spec_str: str) -> str: ...
