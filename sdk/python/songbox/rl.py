from __future__ import annotations

import json
import math
from dataclasses import dataclass
from typing import Any, Callable, Dict, List, Optional, Sequence, Tuple

from .pool import EvalOutcome, SandboxPool, StepOutcome, _ensure_seq

PolicyAction = Optional[str | Dict[str, Any]]
GroupPolicyFn = Callable[[int, int, Optional[StepOutcome]], PolicyAction]
RewardFn = Callable[[EvalOutcome], float]


def _default_reward_fn(ev: EvalOutcome) -> float:
    return float(ev.score)


def _compute_grpo_advantages(rewards: Sequence[float]) -> List[float]:
    if not rewards:
        return []
    first = rewards[0]
    if all(r == first for r in rewards):
        return [0.0] * len(rewards)
    mean_r = sum(rewards) / len(rewards)
    var_r = sum((r - mean_r) ** 2 for r in rewards) / len(rewards)
    std_r = math.sqrt(var_r)
    return [(r - mean_r) / (std_r + 1e-8) for r in rewards]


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
    atif_trajectories: Optional[List[Dict[str, Any]]] = None


def _attach_grpo_atif_extras(
    trajs: List[Dict[str, Any]],
    rewards: Sequence[float],
    advantages: Sequence[float],
    pruned_mask: Sequence[bool],
) -> List[Dict[str, Any]]:
    for traj, reward, adv, pruned in zip(trajs, rewards, advantages, pruned_mask):
        fm = traj.setdefault("final_metrics", {})
        extra = fm.setdefault("extra", {})
        extra["grpo_reward"] = float(reward)
        extra["grpo_advantage"] = float(adv)
        extra["pruned"] = bool(pruned)
    return trajs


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
        epoch_deadline_ms: Optional[int] = None,
        cleanup_branches: bool = False,
        record_atif: bool = False,
        agent_name: Optional[str] = None,
        model_name: Optional[str] = None,
        initial_last_outcome: Optional[StepOutcome] = None,
    ) -> GRPOGroupResult:
        """Fork `group_size` branches from `env_id`, step active survivors in parallel,
        prune compliance-violating/trapped branches immediately, score survivors in-memory,
        and return group-normalized GRPO advantages plus BLAKE3 terminal-state dedup stats."""
        if max_turns <= 0:
            raise ValueError("max_turns must be positive")
        parent_snap, branch_ids = self.branch_from_env(
            env_id, group_size, branch_seed_offset=branch_seed_offset
        )
        completed = False
        try:
            active: List[int] = list(range(group_size))
            last_outcomes: List[Optional[StepOutcome]] = [initial_last_outcome] * group_size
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
                    epoch_deadline_ms=epoch_deadline_ms,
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

            advantages = _compute_grpo_advantages(rewards)

            terminal_hashes = self.pool.state_hash_batch(branch_ids)
            unique_terminal_states = len(set(terminal_hashes))

            atif_trajectories: Optional[List[Dict[str, Any]]] = None
            if record_atif:
                raw_trajs = self.pool.export_atif_batch(
                    branch_ids,
                    agent_name=agent_name,
                    model_name=model_name,
                )
                atif_trajectories = _attach_grpo_atif_extras(
                    raw_trajs, rewards, advantages, pruned_mask
                )

            completed = True
            return GRPOGroupResult(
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
                atif_trajectories=atif_trajectories,
            )
        finally:
            if cleanup_branches or not completed:
                self.pool.remove_envs(branch_ids)
                self.pool.remove_snapshot(parent_snap)

    def rollout_batch_groups(
        self,
        init_configs: Sequence[str | Dict[str, Any]],
        group_size: int,
        policy_fn: Callable[[int, int, int, Optional[StepOutcome]], PolicyAction],
        *,
        prefix_actions_fn: Optional[Callable[[int, str | Dict[str, Any]], Sequence[str | Dict[str, Any]]]] = None,
        max_turns: int = 8,
        base_seed: int = 42,
        branch_seed_offset: Optional[int] = 1_000,
        transactional: bool = True,
        fuel_budget: Optional[int] = None,
        epoch_deadline_ms: Optional[int] = None,
        cleanup_branches: bool = True,
        record_atif: bool = False,
        agent_name: Optional[str] = None,
        model_name: Optional[str] = None,
    ) -> List[GRPOGroupResult]:
        """Step B prompts x G branches in one mega-batch `step_batch` per turn and evaluate
        all surviving branches in one `evaluate_batch` call."""
        _ensure_seq(init_configs, "init_configs")
        num_prompts = len(init_configs)
        if num_prompts == 0 or group_size <= 0:
            raise ValueError("init_configs must be non-empty and group_size must be positive")
        if max_turns <= 0:
            raise ValueError("max_turns must be positive")

        root_ids: List[int] = []
        parent_snaps: List[int] = []
        all_branch_ids: List[int] = []
        completed = False
        try:
            root_ids = self.pool.create_envs(
                num_prompts, base_seed=base_seed, init_config=init_configs[0]
            )
            diff_idx = [i for i in range(1, num_prompts) if init_configs[i] != init_configs[0]]
            if diff_idx:
                reset_outs = self.pool.reset_batch(
                    [root_ids[i] for i in diff_idx],
                    seeds=[base_seed + i for i in diff_idx],
                    configs=[init_configs[i] for i in diff_idx],
                )
                for o in reset_outs:
                    if o.status != 0 or o.trap_kind is not None:
                        raise RuntimeError(
                            f"reset_batch failed for env {o.env_id} "
                            f"(status={o.status}, trap={o.trap_kind}): {o.response_json}"
                        )

            last_prefix_per_prompt: List[Optional[StepOutcome]] = [None] * num_prompts
            if prefix_actions_fn is not None:
                per_prompt_prefixes = [
                    list(prefix_actions_fn(p_idx, cfg)) for p_idx, cfg in enumerate(init_configs)
                ]
                max_prefix = max((len(px) for px in per_prompt_prefixes), default=0)
                for t in range(max_prefix):
                    p_indices: List[int] = []
                    p_env_ids: List[int] = []
                    p_acts: List[str | Dict[str, Any]] = []
                    for p_idx, px in enumerate(per_prompt_prefixes):
                        if t < len(px):
                            p_indices.append(p_idx)
                            p_env_ids.append(root_ids[p_idx])
                            p_acts.append(px[t])
                    if p_env_ids:
                        prefix_outs = self.pool.step_batch(
                            p_env_ids,
                            p_acts,
                            transactional=transactional,
                            fuel_budget=fuel_budget,
                            epoch_deadline_ms=epoch_deadline_ms,
                        )
                        for p_idx, o in zip(p_indices, prefix_outs):
                            if o.status != 0 or o.trap_kind is not None:
                                raise RuntimeError(
                                    f"prefix step failed for env {o.env_id} "
                                    f"(status={o.status}, trap={o.trap_kind}): {o.response_json}"
                                )
                            last_prefix_per_prompt[p_idx] = o

            branch_matrix: List[List[int]] = []
            for p_idx, root_id in enumerate(root_ids):
                snap_id = self.pool.snapshot(root_id)
                parent_snaps.append(snap_id)
                offset = (
                    None
                    if branch_seed_offset is None
                    else branch_seed_offset + p_idx * group_size
                )
                bids = self.pool.fork_n(snap_id, group_size, branch_seed_offset=offset)
                branch_matrix.append(bids)
                all_branch_ids.extend(bids)

            # Staging roots are no longer needed once parent snapshots are captured.
            if root_ids:
                staging_roots = root_ids
                root_ids = []
                self.pool.remove_envs(staging_roots)

            total_branches = num_prompts * group_size
            active: List[int] = list(range(total_branches))
            last_outcomes: List[Optional[StepOutcome]] = [
                last_prefix_per_prompt[flat // group_size] for flat in range(total_branches)
            ]
            pruned_mask: List[bool] = [False] * total_branches
            trap_kinds: List[Optional[str]] = [None] * total_branches
            steps_executed_per_group: List[int] = [0] * num_prompts
            steps_saved_per_group: List[int] = [0] * num_prompts

            for turn in range(max_turns):
                if not active:
                    break
                step_flat_idx: List[int] = []
                step_env_ids: List[int] = []
                step_actions: List[str | Dict[str, Any]] = []
                next_active: List[int] = []

                for flat in active:
                    p_idx = flat // group_size
                    b_idx = flat % group_size
                    action = policy_fn(p_idx, b_idx, turn, last_outcomes[flat])
                    if action is None:
                        continue
                    step_flat_idx.append(flat)
                    step_env_ids.append(all_branch_ids[flat])
                    step_actions.append(action)

                if not step_env_ids:
                    break

                outcomes = self.pool.step_batch(
                    step_env_ids,
                    step_actions,
                    transactional=transactional,
                    fuel_budget=fuel_budget,
                    epoch_deadline_ms=epoch_deadline_ms,
                )
                for flat, out in zip(step_flat_idx, outcomes):
                    p_idx = flat // group_size
                    steps_executed_per_group[p_idx] += 1
                    last_outcomes[flat] = out
                    if out.prune_branch or out.trap_kind is not None:
                        pruned_mask[flat] = True
                        trap_kinds[flat] = out.trap_kind
                        steps_saved_per_group[p_idx] += max(0, max_turns - turn - 1)
                    else:
                        next_active.append(flat)
                active = next_active

            survivor_flats = [i for i in range(total_branches) if not pruned_mask[i]]
            eval_outcomes: List[Optional[EvalOutcome]] = [None] * total_branches
            rewards: List[float] = [self.pruned_reward] * total_branches
            if survivor_flats:
                survivor_evals = self.pool.evaluate_batch([all_branch_ids[i] for i in survivor_flats])
                for flat, ev in zip(survivor_flats, survivor_evals):
                    eval_outcomes[flat] = ev
                    rewards[flat] = float(self.reward_fn(ev))

            all_hashes = self.pool.state_hash_batch(all_branch_ids)
            all_atif: Optional[List[Dict[str, Any]]] = None
            if record_atif:
                all_atif = self.pool.export_atif_batch(
                    all_branch_ids,
                    agent_name=agent_name,
                    model_name=model_name,
                )

            results: List[GRPOGroupResult] = []
            for p_idx in range(num_prompts):
                lo = p_idx * group_size
                hi = lo + group_size
                g_rewards = rewards[lo:hi]
                g_adv = _compute_grpo_advantages(g_rewards)
                g_hashes = all_hashes[lo:hi]
                g_pruned = pruned_mask[lo:hi]
                g_atif = (
                    _attach_grpo_atif_extras(all_atif[lo:hi], g_rewards, g_adv, g_pruned)
                    if all_atif is not None
                    else None
                )
                results.append(
                    GRPOGroupResult(
                        parent_snapshot_id=parent_snaps[p_idx],
                        branch_ids=branch_matrix[p_idx],
                        rewards=g_rewards,
                        advantages=g_adv,
                        pruned_mask=g_pruned,
                        trap_kinds=trap_kinds[lo:hi],
                        eval_outcomes=eval_outcomes[lo:hi],
                        terminal_hashes=g_hashes,
                        unique_terminal_states=len(set(g_hashes)),
                        steps_executed=steps_executed_per_group[p_idx],
                        steps_saved_by_pruning=steps_saved_per_group[p_idx],
                        atif_trajectories=g_atif,
                    )
                )

            completed = True
            return results
        finally:
            if root_ids:
                self.pool.remove_envs(root_ids)
            if cleanup_branches or not completed:
                if all_branch_ids:
                    self.pool.remove_envs(all_branch_ids)
                for snap_id in parent_snaps:
                    self.pool.remove_snapshot(snap_id)


def _extract_action_name(
    action: str | Dict[str, Any], terminal_actions: Optional[set[str]] = None
) -> str:
    if isinstance(action, dict):
        return str(action.get("action", ""))
    if (
        terminal_actions is not None
        and "\\" not in action
        and not any(ta in action for ta in terminal_actions)
    ):
        return ""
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
        init_config: Optional[str | Dict[str, Any]] = None,
        max_turns: int = 12,
        terminal_actions: Sequence[str] = ("submit_resolution",),
        reward_fn: Optional[RewardFn] = None,
        pruned_reward: float = -1.0,
        transactional: bool = True,
        fuel_budget: Optional[int] = None,
        epoch_deadline_ms: Optional[int] = None,
        autoreset: bool = False,
        record_atif: bool = False,
        agent_name: Optional[str] = None,
        model_name: Optional[str] = None,
    ) -> None:
        if num_envs <= 0:
            raise ValueError("num_envs must be positive")
        if max_turns <= 0:
            raise ValueError("max_turns must be positive")
        self.pool = pool
        self.num_envs = int(num_envs)
        self.base_seed = int(base_seed)
        self.init_config: str | Dict[str, Any] = (
            init_config if init_config is not None else {}
        )
        self.max_turns = int(max_turns)
        self.terminal_actions = set(terminal_actions)
        self.reward_fn: RewardFn = reward_fn or _default_reward_fn
        self.pruned_reward = float(pruned_reward)
        self.transactional = transactional
        self.fuel_budget = fuel_budget
        self.epoch_deadline_ms = epoch_deadline_ms
        self.autoreset = bool(autoreset)
        self.record_atif = bool(record_atif)
        self.agent_name = agent_name
        self.model_name = model_name
        self._next_seed = self.base_seed + self.num_envs
        self._closed: bool = False
        self.env_ids: List[int] = self.pool.create_envs(
            self.num_envs, base_seed=self.base_seed, init_config=self.init_config
        )
        self._turns: List[int] = [0] * self.num_envs
        self._terminated: List[bool] = [False] * self.num_envs
        self._truncated: List[bool] = [False] * self.num_envs
        self._last_obs: List[Dict[str, Any]] = [{} for _ in range(self.num_envs)]
        self._env_configs: List[str | Dict[str, Any]] = [
            self.init_config for _ in range(self.num_envs)
        ]

    def reset(
        self,
        *,
        seeds: Optional[Sequence[int]] = None,
        configs: Optional[Sequence[str | Dict[str, Any]]] = None,
    ) -> Tuple[List[Dict[str, Any]], Dict[str, Any]]:
        if self._closed:
            raise RuntimeError("VectorSandboxEnv is closed")
        if seeds is not None:
            _ensure_seq(seeds, "seeds")
        if configs is not None:
            _ensure_seq(configs, "configs")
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
        for o in outcomes:
            if o.status != 0 or o.trap_kind is not None:
                raise RuntimeError(
                    f"reset_batch failed for env {o.env_id} "
                    f"(status={o.status}, trap={o.trap_kind}): {o.response_json}"
                )
        if seeds is not None and seed_list:
            self._next_seed = max(self._next_seed, max(int(s) for s in seed_list) + 1)
        else:
            self._next_seed = self.base_seed + self.num_envs
        self._turns = [0] * self.num_envs
        self._terminated = [False] * self.num_envs
        self._truncated = [False] * self.num_envs
        self._env_configs = list(cfg_list)
        obs = [o.response for o in outcomes]
        self._last_obs = list(obs)
        return obs, {"env_ids": list(self.env_ids), "outcomes": outcomes}

    def step(
        self,
        actions: Sequence[str | Dict[str, Any]],
    ) -> Tuple[List[Dict[str, Any]], List[float], List[bool], List[bool], Dict[str, Any]]:
        if self._closed:
            raise RuntimeError("VectorSandboxEnv is closed")
        _ensure_seq(actions, "actions")
        if len(actions) != self.num_envs:
            raise ValueError(
                f"expected {self.num_envs} actions, got {len(actions)}"
            )
        if self.autoreset:
            active_idx = list(range(self.num_envs))
        else:
            active_idx = [
                i
                for i in range(self.num_envs)
                if not (self._terminated[i] or self._truncated[i])
            ]

        full_batch = len(active_idx) == self.num_envs
        obs: List[Dict[str, Any]] = list(self._last_obs)
        rewards: List[float] = [0.0] * self.num_envs
        terminated: List[bool] = list(self._terminated)
        truncated: List[bool] = list(self._truncated)
        outcomes_full: List[Optional[StepOutcome]] = [None] * self.num_envs
        to_eval_indices: List[int] = []
        to_eval_env_ids: List[int] = []

        if active_idx:
            if full_batch:
                step_env_ids = self.env_ids
                step_actions = actions
            else:
                step_env_ids = [self.env_ids[i] for i in active_idx]
                step_actions = [actions[i] for i in active_idx]

            active_outcomes = self.pool.step_batch(
                step_env_ids,
                step_actions,
                transactional=self.transactional,
                fuel_budget=self.fuel_budget,
                epoch_deadline_ms=self.epoch_deadline_ms,
            )

            for i, out in zip(active_idx, active_outcomes):
                act = actions[i]
                outcomes_full[i] = out
                self._turns[i] += 1
                resp = out.response
                obs[i] = resp
                self._last_obs[i] = resp
                act_name = _extract_action_name(act, self.terminal_actions)
                if out.prune_branch:
                    terminated[i] = True
                    rewards[i] = self.pruned_reward
                elif out.trap_kind is not None:
                    truncated[i] = True
                    rewards[i] = self.pruned_reward
                else:
                    if out.status == 0 and act_name in self.terminal_actions:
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

        self._terminated = list(terminated)
        self._truncated = list(truncated)

        info: Dict[str, Any] = {
            "outcomes": outcomes_full,
            "eval_outcomes": eval_map,
            "turns": list(self._turns),
        }
        if self.record_atif:
            newly_done = [i for i in active_idx if terminated[i] or truncated[i]]
            if newly_done:
                done_trajs = self.pool.export_atif_batch(
                    [self.env_ids[i] for i in newly_done],
                    agent_name=self.agent_name,
                    model_name=self.model_name,
                )
                info["final_atif"] = {i: t for i, t in zip(newly_done, done_trajs)}
        if self.autoreset:
            done_indices = [
                i for i in range(self.num_envs) if terminated[i] or truncated[i]
            ]
            if done_indices:
                info["final_observation"] = {i: obs[i] for i in done_indices}
                info["final_eval"] = {i: eval_map[i] for i in done_indices if i in eval_map}
                info["final_turns"] = {i: self._turns[i] for i in done_indices}
                reset_seeds = [self._next_seed + k for k in range(len(done_indices))]
                self._next_seed += len(done_indices)
                reset_outs = self.pool.reset_batch(
                    [self.env_ids[i] for i in done_indices],
                    seeds=reset_seeds,
                    configs=[self._env_configs[i] for i in done_indices],
                )
                for o in reset_outs:
                    if o.status != 0 or o.trap_kind is not None:
                        raise RuntimeError(
                            f"reset_batch failed for env {o.env_id} "
                            f"(status={o.status}, trap={o.trap_kind}): {o.response_json}"
                        )
                for idx, ro in zip(done_indices, reset_outs):
                    ro_resp = ro.response
                    obs[idx] = ro_resp
                    self._last_obs[idx] = ro_resp
                    self._turns[idx] = 0
                    self._terminated[idx] = False
                    self._truncated[idx] = False
                info["turns"] = list(self._turns)

        return obs, rewards, terminated, truncated, info

    def export_atif(
        self,
        indices: Optional[Sequence[int]] = None,
        *,
        agent_name: Optional[str] = None,
        agent_version: Optional[str] = None,
        model_name: Optional[str] = None,
        session_id_prefix: Optional[str] = None,
        notes: Optional[str] = None,
    ) -> List[Dict[str, Any]]:
        """Exports Harbor ATIF-v1.6 trajectories for the selected vector environment slots."""
        if self._closed:
            raise RuntimeError("VectorSandboxEnv is closed")
        if indices is None:
            ids = self.env_ids
        else:
            _ensure_seq(indices, "indices")
            ids = [self.env_ids[int(i)] for i in indices]
        return self.pool.export_atif_batch(
            ids,
            agent_name=self.agent_name if agent_name is None else agent_name,
            agent_version=agent_version,
            model_name=self.model_name if model_name is None else model_name,
            session_id_prefix=session_id_prefix,
            notes=notes,
        )

    def __enter__(self) -> "VectorSandboxEnv":
        return self

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        self.close()

    def close(self) -> int:
        if self._closed or not self.env_ids:
            self._closed = True
            return 0
        removed = self.pool.remove_envs(self.env_ids)
        self._closed = True
        self.env_ids = []
        self._turns = []
        self._terminated = []
        self._truncated = []
        self._last_obs = []
        self._env_configs = []
        return removed
