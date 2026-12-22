from __future__ import annotations

import math
from dataclasses import dataclass
from typing import Any, Callable, Dict, List, Optional, Sequence, Tuple

from .pool import EvalOutcome, SandboxPool, StepOutcome

PolicyAction = Optional[str | Dict[str, Any]]
GroupPolicyFn = Callable[[int, int, Optional[StepOutcome]], PolicyAction]
RewardFn = Callable[[EvalOutcome], float]


def _default_reward_fn(ev: EvalOutcome) -> float:
    report = ev.report
    if isinstance(report, dict) and "score" in report:
        return float(report["score"])
    return 1.0 if ev.status == 0 else 0.0


@dataclass
class GRPOGroupResult:
    """Summary of one GRPO / MCTS group rollout forked from a shared `TripletSnapshot`."""

    parent_snapshot_id: int
    branch_ids: List[int]
    rewards: List[float]
    advantages: List[float]
    pruned_mask: List[bool]
    trap_kinds: List[Optional[str]]
    eval_outcomes: List[Optional[EvalOutcome]]
    terminal_hashes: List[str]
    unique_terminal_states: int
    steps_executed: int
    steps_saved_by_pruning: int


class GRPOGroupRunner:
    """Turnkey GRPO / tree-search group runner with ComplianceDFA short-circuit pruning."""

    def __init__(
        self,
        pool: SandboxPool,
        *,
        reward_fn: Optional[RewardFn] = None,
        pruned_reward: float = -1.0,
    ) -> None:
        self.pool = pool
        self.reward_fn: RewardFn = reward_fn or _default_reward_fn
        self.pruned_reward = float(pruned_reward)

    def branch_from_env(
        self,
        env_id: int,
        group_size: int,
        *,
        branch_seed_offset: Optional[int] = 1_000,
    ) -> Tuple[int, List[int]]:
        """Capture an atomic `TripletSnapshot` of `env_id` and fork `group_size` sibling branches."""
        if group_size <= 0:
            raise ValueError("group_size must be positive")
        snap_id = self.pool.snapshot(env_id)
        branch_ids = self.pool.fork_n(
            snap_id, group_size, branch_seed_offset=branch_seed_offset
        )
        return snap_id, branch_ids

    def cleanup_group(self, result: GRPOGroupResult) -> Tuple[int, bool]:
        """Reclaim all forked branch handles and the parent snapshot for flat-memory RL loops."""
        removed_envs = self.pool.remove_envs(result.branch_ids)
        removed_snap = self.pool.remove_snapshot(result.parent_snapshot_id)
        return removed_envs, removed_snap

    def rollout_group(
        self,
        env_id: int,
        group_size: int,
        policy_fn: GroupPolicyFn,
        *,
        max_turns: int = 8,
        branch_seed_offset: Optional[int] = 1_000,
        transactional: bool = True,
        fuel_budget: Optional[int] = None,
        cleanup_branches: bool = False,
    ) -> GRPOGroupResult:
        """Fork `group_size` branches from `env_id`, step active survivors in parallel,
        prune compliance-violating/trapped branches immediately, score survivors in-memory,
        and return group-normalized GRPO advantages plus BLAKE3 terminal-state dedup stats."""
        parent_snap, branch_ids = self.branch_from_env(
            env_id, group_size, branch_seed_offset=branch_seed_offset
        )
        active: List[int] = list(range(group_size))
        last_outcomes: List[Optional[StepOutcome]] = [None] * group_size
        pruned_mask: List[bool] = [False] * group_size
        trap_kinds: List[Optional[str]] = [None] * group_size
        steps_executed = 0
        steps_saved_by_pruning = 0

        for turn in range(max_turns):
            if not active:
                break
            step_indices: List[int] = []
            step_env_ids: List[int] = []
            step_actions: List[str | Dict[str, Any]] = []
            next_active: List[int] = []

            for idx in active:
                action = policy_fn(idx, turn, last_outcomes[idx])
                if action is None:
                    continue
                step_indices.append(idx)
                step_env_ids.append(branch_ids[idx])
                step_actions.append(action)

            if not step_env_ids:
                break

            outcomes = self.pool.step_batch(
                step_env_ids,
                step_actions,
                transactional=transactional,
                fuel_budget=fuel_budget,
            )
            steps_executed += len(outcomes)

            for idx, out in zip(step_indices, outcomes):
                last_outcomes[idx] = out
                if out.prune_branch or out.trap_kind is not None:
                    pruned_mask[idx] = True
                    trap_kinds[idx] = out.trap_kind
                    steps_saved_by_pruning += max(0, max_turns - turn - 1)
                else:
                    next_active.append(idx)

            active = next_active

        survivor_indices = [i for i in range(group_size) if not pruned_mask[i]]
        eval_outcomes: List[Optional[EvalOutcome]] = [None] * group_size
        rewards: List[float] = [self.pruned_reward] * group_size

        if survivor_indices:
            survivor_env_ids = [branch_ids[i] for i in survivor_indices]
            survivor_evals = self.pool.evaluate_batch(survivor_env_ids)
            for idx, ev in zip(survivor_indices, survivor_evals):
                eval_outcomes[idx] = ev
                rewards[idx] = float(self.reward_fn(ev))

        mean_r = sum(rewards) / len(rewards)
        var_r = sum((r - mean_r) ** 2 for r in rewards) / len(rewards)
        std_r = math.sqrt(var_r)
        advantages = [(r - mean_r) / (std_r + 1e-8) for r in rewards]

        terminal_hashes = self.pool.state_hash_batch(branch_ids)
        unique_terminal_states = len(set(terminal_hashes))

        result = GRPOGroupResult(
            parent_snapshot_id=parent_snap,
            branch_ids=branch_ids,
            rewards=rewards,
            advantages=advantages,
            pruned_mask=pruned_mask,
            trap_kinds=trap_kinds,
            eval_outcomes=eval_outcomes,
            terminal_hashes=terminal_hashes,
            unique_terminal_states=unique_terminal_states,
            steps_executed=steps_executed,
            steps_saved_by_pruning=steps_saved_by_pruning,
        )
        if cleanup_branches:
            self.cleanup_group(result)
        return result


def _extract_action_name(action: str | Dict[str, Any]) -> str:
    if isinstance(action, dict):
        return str(action.get("action", ""))
    import json

    try:
        obj = json.loads(action)
        return str(obj.get("action", "")) if isinstance(obj, dict) else ""
    except ValueError:
        return ""


class VectorSandboxEnv:
    """Gymnasium/veRL-style synchronous vectorized environment adapter over `SandboxPool`."""

    def __init__(
        self,
        pool: SandboxPool,
        num_envs: int,
        *,
        base_seed: int = 42,
        init_config: Optional[Dict[str, Any]] = None,
        max_turns: int = 12,
        terminal_actions: Sequence[str] = ("submit_resolution",),
        reward_fn: Optional[RewardFn] = None,
        pruned_reward: float = -1.0,
        transactional: bool = True,
        fuel_budget: Optional[int] = None,
    ) -> None:
        if num_envs <= 0:
            raise ValueError("num_envs must be positive")
        self.pool = pool
        self.num_envs = int(num_envs)
        self.base_seed = int(base_seed)
        self.init_config = init_config or {}
        self.max_turns = int(max_turns)
        self.terminal_actions = set(terminal_actions)
        self.reward_fn: RewardFn = reward_fn or _default_reward_fn
        self.pruned_reward = float(pruned_reward)
        self.transactional = transactional
        self.fuel_budget = fuel_budget
        self.env_ids: List[int] = self.pool.create_envs(
            self.num_envs, base_seed=self.base_seed, init_config=self.init_config
        )
        self._turns: List[int] = [0] * self.num_envs

    def reset(
        self,
        *,
        seeds: Optional[Sequence[int]] = None,
        configs: Optional[Sequence[Dict[str, Any]]] = None,
    ) -> Tuple[List[Dict[str, Any]], Dict[str, Any]]:
        seed_list = (
            list(seeds)
            if seeds is not None
            else [self.base_seed + i for i in range(self.num_envs)]
        )
        cfg_list = (
            list(configs)
            if configs is not None
            else [self.init_config for _ in range(self.num_envs)]
        )
        outcomes = self.pool.reset_batch(self.env_ids, seeds=seed_list, configs=cfg_list)
        self._turns = [0] * self.num_envs
        obs = [o.response for o in outcomes]
        return obs, {"env_ids": list(self.env_ids), "outcomes": outcomes}

    def step(
        self,
        actions: Sequence[str | Dict[str, Any]],
    ) -> Tuple[List[Dict[str, Any]], List[float], List[bool], List[bool], Dict[str, Any]]:
        if len(actions) != self.num_envs:
            raise ValueError(
                f"expected {self.num_envs} actions, got {len(actions)}"
            )
        outcomes = self.pool.step_batch(
            self.env_ids,
            actions,
            transactional=self.transactional,
            fuel_budget=self.fuel_budget,
        )
        obs: List[Dict[str, Any]] = []
        rewards: List[float] = [0.0] * self.num_envs
        terminated: List[bool] = [False] * self.num_envs
        truncated: List[bool] = [False] * self.num_envs
        to_eval_indices: List[int] = []
        to_eval_env_ids: List[int] = []

        for i, (act, out) in enumerate(zip(actions, outcomes)):
            self._turns[i] += 1
            obs.append(out.response)
            act_name = _extract_action_name(act)
            if out.prune_branch:
                terminated[i] = True
                rewards[i] = self.pruned_reward
            elif out.trap_kind is not None:
                truncated[i] = True
                rewards[i] = self.pruned_reward
            else:
                if act_name in self.terminal_actions:
                    terminated[i] = True
                elif self._turns[i] >= self.max_turns:
                    truncated[i] = True
                if terminated[i] or truncated[i]:
                    to_eval_indices.append(i)
                    to_eval_env_ids.append(self.env_ids[i])

        eval_map: Dict[int, EvalOutcome] = {}
        if to_eval_env_ids:
            evals = self.pool.evaluate_batch(to_eval_env_ids)
            for idx, ev in zip(to_eval_indices, evals):
                rewards[idx] = float(self.reward_fn(ev))
                eval_map[idx] = ev

        return obs, rewards, terminated, truncated, {
            "outcomes": outcomes,
            "eval_outcomes": eval_map,
            "turns": list(self._turns),
        }

    def close(self) -> int:
        if not self.env_ids:
            return 0
        removed = self.pool.remove_envs(self.env_ids)
        self.env_ids = []
        self._turns = []
        return removed
