from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any, Dict, List, Optional

from . import _native
from .pool import SandboxPool


class SkillPackage:
    """Loads a MoonBit skill directory (`SKILL.md`) and exports OpenAI / MCP schemas."""

    def __init__(self, skill_dir: str | Path, inner: Any) -> None:
        self.skill_dir = Path(skill_dir)
        self._inner = inner

    @classmethod
    def from_dir(cls, skill_dir: str | Path) -> "SkillPackage":
        inner = _native.NativeSkillPackage.from_dir(str(skill_dir))
        return cls(skill_dir, inner)

    def metadata(self) -> Dict[str, Any]:
        return json.loads(self._inner.metadata_json())

    def to_openai_tools(self) -> List[Dict[str, Any]]:
        return json.loads(self._inner.to_openai_tools_json())

    def to_mcp_tools(self) -> Dict[str, Any]:
        return json.loads(self._inner.to_mcp_tools_json())

    def to_mbti(self, pkg_name: str = "songbox/skill") -> Dict[str, Any]:
        return json.loads(self._inner.to_mbti_json(pkg_name))

    def capability_policy(self) -> Dict[str, Any]:
        return json.loads(self._inner.capability_policy_json())


class McpSandboxServer:
    """Serves a MoonBit Wasm skill package over MCP JSON-RPC 2.0 with transactional Fuel caps."""

    def __init__(
        self,
        pool: SandboxPool,
        skill_dir: str | Path,
        env_id: int,
        *,
        fuel_budget: Optional[int] = None,
        epoch_deadline_ms: Optional[int] = None,
    ) -> None:
        self.pool = pool
        self.skill_dir = Path(skill_dir)
        self.env_id = env_id
        self.fuel_budget = fuel_budget
        self.epoch_deadline_ms = epoch_deadline_ms
        self.package = SkillPackage.from_dir(self.skill_dir)

    def handle_request(
        self,
        request: str | Dict[str, Any] | List[Dict[str, Any]],
        *,
        fuel_budget: Optional[int] = None,
        epoch_deadline_ms: Optional[int] = None,
    ) -> Any:
        return self.pool.handle_mcp_rpc(
            self.skill_dir,
            self.env_id,
            request,
            fuel_budget=self.fuel_budget if fuel_budget is None else fuel_budget,
            epoch_deadline_ms=(
                self.epoch_deadline_ms if epoch_deadline_ms is None else epoch_deadline_ms
            ),
        )

    def serve_stdio(self) -> None:
        for line in sys.stdin:
            line = line.strip()
            if not line:
                continue
            try:
                parsed = json.loads(line)
            except ValueError:
                parsed = None
            is_notification = (
                isinstance(parsed, dict)
                and parsed.get("jsonrpc") == "2.0"
                and isinstance(parsed.get("method"), str)
                and bool(parsed.get("method"))
                and "id" not in parsed
            )
            resp = self.handle_request(line)
            if (
                resp is not None
                and not is_notification
                and not (isinstance(resp, list) and len(resp) == 0)
            ):
                sys.stdout.write(json.dumps(resp) + "\n")
                sys.stdout.flush()
