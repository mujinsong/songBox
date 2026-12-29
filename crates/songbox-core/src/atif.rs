use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::VecDeque;
use std::sync::Arc;

pub const ATIF_SCHEMA_VERSION: &str = "ATIF-v1.6";
pub const DEFAULT_AGENT_NAME: &str = "songbox-agent";
pub const DEFAULT_AGENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Harbor ATIF-v1.6 root trajectory document.
/// Strictly omits non-standard keys to satisfy Pydantic `ConfigDict(extra="forbid")`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AtifTrajectory {
    pub schema_version: String,
    pub session_id: String,
    pub agent: AtifAgent,
    pub steps: Vec<AtifStep>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub final_metrics: Option<AtifFinalMetrics>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra: Option<Map<String, Value>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AtifAgent {
    pub name: String,
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra: Option<Map<String, Value>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AtifStep {
    pub step_id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<AtifToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observation: Option<AtifObservation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metrics: Option<AtifStepMetrics>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra: Option<Map<String, Value>>,
}

/// ATIF-v1.6 ToolCall: intentionally has no `extra` field (added in v1.7).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AtifToolCall {
    pub tool_call_id: String,
    pub function_name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AtifObservation {
    pub results: Vec<AtifObservationResult>,
}

/// ATIF-v1.6 ObservationResult: intentionally has no `extra` field (added in v1.7).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AtifObservationResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AtifStepMetrics {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completion_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra: Option<Map<String, Value>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AtifFinalMetrics {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_prompt_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_completion_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_cached_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_cost_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_steps: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra: Option<Map<String, Value>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AtifExportOptions {
    pub agent_name: Option<String>,
    pub agent_version: Option<String>,
    pub model_name: Option<String>,
    pub session_id_prefix: Option<String>,
    pub notes: Option<String>,
}

impl Default for AtifExportOptions {
    fn default() -> Self {
        Self {
            agent_name: None,
            agent_version: None,
            model_name: None,
            session_id_prefix: None,
            notes: None,
        }
    }
}

/// Internal CoW-shared initialization record captured when recording is enabled.
#[derive(Debug, Clone)]
pub(crate) struct AtifInitRecord {
    pub timestamp_ms: u64,
    pub seed: u64,
    pub init_config_json: Arc<str>,
    pub init_response_json: Arc<str>,
}

/// Internal CoW-shared per-turn record appended inside `Arc<Vec<Arc<AtifTurnRecord>>>`.
#[derive(Debug, Clone)]
pub(crate) struct AtifTurnRecord {
    pub step_idx: u64,
    pub timestamp_ms: u64,
    pub action_json: String,
    pub response_json: String,
    pub status: i32,
    pub fuel_consumed: u64,
    pub memory_bytes: usize,
    pub latency_us: u64,
    pub trap_kind: Option<String>,
    pub rolled_back: bool,
    pub prune_branch: bool,
    pub prev_state_hash: String,
    pub next_state_hash: String,
}

/// Internal summary of the latest `guest_verify` evaluation on an environment.
#[derive(Debug, Clone)]
pub(crate) struct AtifEvalSummary {
    pub status: i32,
    pub score: f64,
    pub hard_gate_passed: bool,
    pub report_json: String,
    pub state_hash_hex: String,
}

/// Formats Unix epoch milliseconds as an ISO-8601 UTC timestamp (`YYYY-MM-DDTHH:MM:SS.mmmZ`)
/// using Howard Hinnant's civil-from-days algorithm (zero external chrono dependency).
pub fn format_unix_ms_iso8601(ms: u64) -> String {
    let total_secs = ms / 1_000;
    let frac_ms = ms % 1_000;
    let days = (total_secs / 86_400) as i64;
    let secs_of_day = total_secs % 86_400;
    let hh = secs_of_day / 3_600;
    let mm = (secs_of_day % 3_600) / 60;
    let ss = secs_of_day % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}.{frac_ms:03}Z")
}

/// Parses a SongBox action JSON payload into `(function_name, arguments_object)`.
/// Guarantees `arguments` is always a JSON Object to satisfy ATIF-v1.6 validation.
pub fn parse_tool_call_name_and_args(action_json: &str) -> (String, Value) {
    match serde_json::from_str::<Value>(action_json) {
        Ok(Value::Object(mut map)) => {
            let name = map
                .remove("action")
                .and_then(|v| match v {
                    Value::String(s) if !s.is_empty() => Some(s),
                    Value::String(_) => None,
                    other => Some(other.to_string()),
                })
                .or_else(|| {
                    map.remove("name").and_then(|v| match v {
                        Value::String(s) if !s.is_empty() => Some(s),
                        _ => None,
                    })
                })
                .unwrap_or_else(|| "unknown".to_string());
            if map.len() == 1 {
                let unwrap_key = if matches!(map.get("args"), Some(Value::Object(_) | Value::Null)) {
                    Some("args")
                } else if matches!(map.get("arguments"), Some(Value::Object(_) | Value::Null)) {
                    Some("arguments")
                } else {
                    None
                };
                if let Some(key) = unwrap_key {
                    return match map.remove(key) {
                        Some(Value::Object(inner)) => (name, Value::Object(inner)),
                        _ => (name, Value::Object(Map::new())),
                    };
                }
            }
            (name, Value::Object(map))
        }
        _ => {
            let mut wrapper = Map::new();
            wrapper.insert("_raw".to_string(), Value::String(action_json.to_string()));
            ("unknown".to_string(), Value::Object(wrapper))
        }
    }
}

pub(crate) fn build_atif_trajectory(
    env_id: u64,
    parent_snapshot_id: Option<u64>,
    init: Option<&AtifInitRecord>,
    turns: &VecDeque<Arc<AtifTurnRecord>>,
    last_eval: Option<&AtifEvalSummary>,
    current_state_hash: Option<&str>,
    opts: &AtifExportOptions,
) -> AtifTrajectory {
    let agent_name = opts
        .agent_name
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_AGENT_NAME)
        .to_string();
    let agent_version = opts
        .agent_version
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_AGENT_VERSION)
        .to_string();
    let model_name = opts
        .model_name
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let session_prefix = opts
        .session_id_prefix
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("songbox-env");
    let session_id = format!("{session_prefix}-{env_id}");

    let mut steps: Vec<AtifStep> = Vec::with_capacity(turns.len() + 1);
    let mut next_step_id = 1u64;

    if let Some(init_rec) = init {
        let mut init_extra = Map::new();
        init_extra.insert("seed".to_string(), Value::from(init_rec.seed));
        init_extra.insert(
            "init_config_json".to_string(),
            Value::String(init_rec.init_config_json.to_string()),
        );
        if let Some(snap_id) = parent_snapshot_id {
            init_extra.insert("parent_snapshot_id".to_string(), Value::from(snap_id));
        }
        steps.push(AtifStep {
            step_id: next_step_id,
            timestamp: Some(format_unix_ms_iso8601(init_rec.timestamp_ms)),
            source: "system".to_string(),
            model_name: None,
            reasoning_content: None,
            message: init_rec.init_response_json.to_string(),
            tool_calls: None,
            observation: None,
            metrics: None,
            extra: Some(init_extra),
        });
        next_step_id += 1;
    } else if turns.is_empty() {
        let mut init_extra = Map::new();
        if let Some(snap_id) = parent_snapshot_id {
            init_extra.insert("parent_snapshot_id".to_string(), Value::from(snap_id));
        }
        steps.push(AtifStep {
            step_id: next_step_id,
            timestamp: None,
            source: "system".to_string(),
            model_name: None,
            reasoning_content: None,
            message: "Environment initialized without recorded init event".to_string(),
            tool_calls: None,
            observation: None,
            metrics: None,
            extra: if init_extra.is_empty() {
                None
            } else {
                Some(init_extra)
            },
        });
        next_step_id += 1;
    }

    let mut total_fuel = 0u64;
    let mut max_memory_bytes = 0usize;
    let mut total_latency_us = 0u64;
    let mut any_pruned = false;
    let mut any_rolled_back = false;

    for turn in turns {
        let (fn_name, args_obj) = parse_tool_call_name_and_args(&turn.action_json);
        let call_id = format!("call_{env_id}_{}", next_step_id);

        total_fuel = total_fuel.saturating_add(turn.fuel_consumed);
        max_memory_bytes = max_memory_bytes.max(turn.memory_bytes);
        total_latency_us = total_latency_us.saturating_add(turn.latency_us);
        any_pruned |= turn.prune_branch;
        any_rolled_back |= turn.rolled_back;

        let mut step_extra = Map::new();
        step_extra.insert("env_step_idx".to_string(), Value::from(turn.step_idx));
        step_extra.insert("status".to_string(), Value::from(turn.status));
        step_extra.insert("fuel_consumed".to_string(), Value::from(turn.fuel_consumed));
        step_extra.insert("memory_bytes".to_string(), Value::from(turn.memory_bytes));
        step_extra.insert("latency_us".to_string(), Value::from(turn.latency_us));
        step_extra.insert("rolled_back".to_string(), Value::Bool(turn.rolled_back));
        step_extra.insert("prune_branch".to_string(), Value::Bool(turn.prune_branch));
        if let Some(ref trap) = turn.trap_kind {
            step_extra.insert("trap_kind".to_string(), Value::String(trap.clone()));
        }
        if !turn.prev_state_hash.is_empty() {
            step_extra.insert(
                "prev_state_hash".to_string(),
                Value::String(turn.prev_state_hash.clone()),
            );
        }
        if !turn.next_state_hash.is_empty() {
            step_extra.insert(
                "next_state_hash".to_string(),
                Value::String(turn.next_state_hash.clone()),
            );
        }

        steps.push(AtifStep {
            step_id: next_step_id,
            timestamp: Some(format_unix_ms_iso8601(turn.timestamp_ms)),
            source: "agent".to_string(),
            model_name: model_name.clone(),
            reasoning_content: None,
            message: format!("Call tool {fn_name}"),
            tool_calls: Some(vec![AtifToolCall {
                tool_call_id: call_id.clone(),
                function_name: fn_name,
                arguments: args_obj,
            }]),
            observation: Some(AtifObservation {
                results: vec![AtifObservationResult {
                    source_call_id: Some(call_id),
                    content: Some(turn.response_json.clone()),
                }],
            }),
            metrics: None,
            extra: Some(step_extra),
        });
        next_step_id += 1;
    }

    let mut final_extra = Map::new();
    final_extra.insert("total_fuel_consumed".to_string(), Value::from(total_fuel));
    final_extra.insert("max_memory_bytes".to_string(), Value::from(max_memory_bytes));
    final_extra.insert(
        "total_latency_us".to_string(),
        Value::from(total_latency_us),
    );
    final_extra.insert("any_pruned".to_string(), Value::Bool(any_pruned));
    final_extra.insert("any_rolled_back".to_string(), Value::Bool(any_rolled_back));
    if let Some(snap_id) = parent_snapshot_id {
        final_extra.insert("parent_snapshot_id".to_string(), Value::from(snap_id));
    }
    if let Some(ev) = last_eval {
        final_extra.insert("eval_status".to_string(), Value::from(ev.status));
        final_extra.insert("eval_score".to_string(), Value::from(ev.score));
        final_extra.insert(
            "hard_gate_passed".to_string(),
            Value::Bool(ev.hard_gate_passed),
        );
        final_extra.insert(
            "eval_report".to_string(),
            serde_json::from_str::<Value>(&ev.report_json)
                .unwrap_or_else(|_| Value::String(ev.report_json.clone())),
        );
        if !ev.state_hash_hex.is_empty() {
            final_extra.insert(
                "state_hash_hex".to_string(),
                Value::String(ev.state_hash_hex.clone()),
            );
        }
    } else if let Some(hash) = current_state_hash.filter(|s| !s.is_empty()) {
        final_extra.insert("state_hash_hex".to_string(), Value::String(hash.to_string()));
    }

    let mut root_extra = Map::new();
    root_extra.insert("env_id".to_string(), Value::from(env_id));
    root_extra.insert("runtime".to_string(), Value::String("songbox".to_string()));
    if let Some(snap_id) = parent_snapshot_id {
        root_extra.insert("parent_snapshot_id".to_string(), Value::from(snap_id));
    }

    AtifTrajectory {
        schema_version: ATIF_SCHEMA_VERSION.to_string(),
        session_id,
        agent: AtifAgent {
            name: agent_name,
            version: agent_version,
            model_name,
            extra: None,
        },
        final_metrics: Some(AtifFinalMetrics {
            total_prompt_tokens: None,
            total_completion_tokens: None,
            total_cached_tokens: None,
            total_cost_usd: None,
            total_steps: Some(steps.len() as u64),
            extra: Some(final_extra),
        }),
        steps,
        notes: opts
            .notes
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
        extra: Some(root_extra),
    }
}
