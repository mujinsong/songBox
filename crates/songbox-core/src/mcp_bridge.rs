use crate::error::{Result, SongBoxError};
use crate::pool::SandboxPool;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillToolSpec {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillPackage {
    pub name: String,
    pub version: String,
    pub description: String,
    pub capabilities: Vec<String>,
    pub tools: Vec<SkillToolSpec>,
    #[serde(skip)]
    cached_openai_json: String,
    #[serde(skip)]
    cached_mcp_json: String,
}

impl SkillPackage {
    /// Parses a `SKILL.md` manifest directory (YAML-subset frontmatter + Markdown `## Tools` bullets).
    pub fn load_from_dir(dir: impl AsRef<Path>) -> Result<Self> {
        let skill_md_path = dir.as_ref().join("SKILL.md");
        let text = fs::read_to_string(&skill_md_path)?;
        Self::parse_skill_md(&text)
    }

    pub fn parse_skill_md(text: &str) -> Result<Self> {
        let mut name = "unknown".to_string();
        let mut version = "0.1.0".to_string();
        let mut description = String::new();
        let mut capabilities = Vec::new();
        let mut tools = Vec::new();

        let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
        let normalized: std::borrow::Cow<'_, str> = if text.contains("\r\n") {
            std::borrow::Cow::Owned(text.replace("\r\n", "\n"))
        } else {
            std::borrow::Cow::Borrowed(text)
        };
        let body = if let Some(rest) = normalized.strip_prefix("---\n") {
            let fm_end = rest.find("\n---\n").map(|idx| (idx, idx + 5)).or_else(|| {
                rest.strip_suffix("\n---")
                    .map(|prefix| (prefix.len(), rest.len()))
            });
            if let Some((end_idx, body_start)) = fm_end {
                let fm = &rest[..end_idx];
                let mut in_caps = false;
                for line in fm.lines() {
                    let is_indented = line.starts_with(' ') || line.starts_with('\t');
                    let t = line.trim();
                    if t.is_empty() || t.starts_with('#') {
                        continue;
                    }
                    if is_indented {
                        if in_caps {
                            if let Some(cap) = t.strip_prefix("- ") {
                                let c = unquote_yaml_scalar(cap);
                                if !c.is_empty() {
                                    capabilities.push(c);
                                }
                            }
                        }
                        continue;
                    }
                    if in_caps && t.starts_with("- ") {
                        let c = unquote_yaml_scalar(&t[2..]);
                        if !c.is_empty() {
                            capabilities.push(c);
                        }
                        continue;
                    }
                    in_caps = false;
                    if let Some(v) = t.strip_prefix("name:") {
                        name = unquote_yaml_scalar(v);
                    } else if let Some(v) = t.strip_prefix("version:") {
                        version = unquote_yaml_scalar(v);
                    } else if let Some(v) = t.strip_prefix("description:") {
                        description = unquote_yaml_scalar(v);
                    } else if let Some(v) = t.strip_prefix("capabilities:") {
                        let vt = strip_yaml_inline_comment(v).trim();
                        if vt.is_empty() {
                            in_caps = true;
                        } else if let Some(inner) =
                            vt.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
                        {
                            for item in split_top_level_commas(inner) {
                                let cap = unquote_yaml_scalar(item);
                                if !cap.is_empty() {
                                    capabilities.push(cap);
                                }
                            }
                        }
                    }
                }
                &rest[body_start..]
            } else {
                normalized.as_ref()
            }
        } else {
            normalized.as_ref()
        };

        // Parse tool bullets of form:
        // - `tool_name`: `{"arg": string}` — Description
        let mut in_tools = false;
        for line in body.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("## Tools") {
                in_tools = true;
                continue;
            }
            if in_tools && trimmed.starts_with("## ") {
                break;
            }
            if in_tools && trimmed.starts_with("- `") {
                if let Some(spec) = parse_tool_line(trimmed) {
                    tools.push(spec);
                }
            }
        }

        if tools.is_empty() {
            return Err(SongBoxError::InvalidArgument(
                "SKILL.md contains no parseable tool definitions".into(),
            ));
        }

        let mut pkg = Self {
            name,
            version,
            description,
            capabilities,
            tools,
            cached_openai_json: String::new(),
            cached_mcp_json: String::new(),
        };
        pkg.cached_openai_json = pkg.to_openai_tools().to_string();
        pkg.cached_mcp_json = pkg.to_mcp_tools().to_string();
        Ok(pkg)
    }

    pub fn to_openai_tools_json(&self) -> &str {
        &self.cached_openai_json
    }

    pub fn to_mcp_tools_json(&self) -> &str {
        &self.cached_mcp_json
    }

    /// Derives a least-privilege `CapabilityPolicy` strictly from `SKILL.md` frontmatter.
    pub fn to_capability_policy(&self) -> crate::host_bus::CapabilityPolicy {
        let has = |cap: &str| self.capabilities.iter().any(|c| c == cap);
        let allow_memfs = has("memfs");
        let allow_outbox = has("outbox");
        let allow_http = has("http_stub") || has("http");
        crate::host_bus::CapabilityPolicy {
            allow_clock: has("clock"),
            allow_rng: has("rng"),
            allow_memfs,
            allowed_http_prefixes: if allow_http {
                vec!["/".to_string()]
            } else {
                Vec::new()
            },
            allow_outbox,
            max_memfs_bytes: if allow_memfs { 512 * 1024 } else { 0 },
            max_outbox_entries: if allow_outbox { 128 } else { 0 },
        }
    }

    pub fn to_tool_contracts(&self) -> Vec<crate::codemode::ToolContract> {
        self.tools
            .iter()
            .map(|t| crate::codemode::ToolContract {
                name: t.name.clone(),
                description: t.description.clone(),
                input_schema: t.input_schema.clone(),
                returns: None,
            })
            .collect()
    }

    pub fn to_mbti(&self, pkg_name: &str) -> crate::codemode::GeneratedContract {
        crate::codemode::schema_to_mbti(pkg_name, &self.to_tool_contracts())
    }

    pub fn to_openai_tools(&self) -> Value {
        let arr: Vec<Value> = self
            .tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.input_schema,
                    }
                })
            })
            .collect();
        Value::Array(arr)
    }

    pub fn to_mcp_tools(&self) -> Value {
        let arr: Vec<Value> = self
            .tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "inputSchema": t.input_schema,
                })
            })
            .collect();
        json!({ "tools": arr })
    }

    /// Handles MCP JSON-RPC 2.0 requests (including `initialize`, `ping`,
    /// `notifications/*`, `tools/list`, `tools/call`, and JSON-RPC batch arrays)
    /// directly inside `SandboxPool::step_transactional` with tenant Fuel & memory caps.
    pub fn handle_mcp_rpc(
        &self,
        pool: &SandboxPool,
        env_id: u64,
        request_json: &str,
        fuel_budget: Option<u64>,
    ) -> String {
        self.handle_mcp_rpc_with_options(pool, env_id, request_json, fuel_budget, None)
    }

    /// Handles MCP JSON-RPC 2.0 requests with explicit per-call Fuel and wall-clock epoch fuses.
    pub fn handle_mcp_rpc_with_options(
        &self,
        pool: &SandboxPool,
        env_id: u64,
        request_json: &str,
        fuel_budget: Option<u64>,
        epoch_deadline_ms: Option<u64>,
    ) -> String {
        let req: Value = match serde_json::from_str(request_json) {
            Ok(v) => v,
            Err(e) => {
                return json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": e.to_string() }
                })
                .to_string();
            }
        };
        if let Value::Array(items) = req {
            if items.is_empty() {
                return json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32600, "message": "Invalid Request: empty batch" }
                })
                .to_string();
            }
            let out: Vec<Value> = items
                .iter()
                .filter_map(|item| {
                    self.handle_single_rpc_value(
                        pool,
                        env_id,
                        item,
                        fuel_budget,
                        epoch_deadline_ms,
                        true,
                    )
                })
                .collect();
            return Value::Array(out).to_string();
        }
        self.handle_single_rpc_value(pool, env_id, &req, fuel_budget, epoch_deadline_ms, false)
            .unwrap_or_else(|| json!({ "jsonrpc": "2.0", "result": { "ack": true } }))
            .to_string()
    }

    fn handle_single_rpc_value(
        &self,
        pool: &SandboxPool,
        env_id: u64,
        req: &Value,
        fuel_budget: Option<u64>,
        epoch_deadline_ms: Option<u64>,
        is_batch: bool,
    ) -> Option<Value> {
        if !req.is_object() {
            return Some(json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": { "code": -32600, "message": "Invalid Request: expected JSON object" }
            }));
        }
        let has_id = req.get("id").is_some();
        if let Some(raw_id) = req.get("id") {
            if !(raw_id.is_string() || raw_id.is_number() || raw_id.is_null()) {
                return Some(json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32600, "message": "Invalid Request: id must be string, number, or null" }
                }));
            }
        }
        let id = req.get("id").cloned().unwrap_or(Value::Null);
        if req.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32600, "message": "Invalid Request: jsonrpc must be '2.0'" }
            }));
        }
        let Some(method) = req.get("method").and_then(Value::as_str).filter(|m| !m.is_empty())
        else {
            return Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32600, "message": "Invalid Request: missing method" }
            }));
        };
        if let Some(p) = req.get("params") {
            if !(p.is_object() || p.is_array() || p.is_null()) {
                return if !has_id && is_batch {
                    None
                } else {
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32602, "message": "Invalid params: expected object or array" }
                    }))
                };
            }
        }
        let params = req.get("params").cloned().unwrap_or(json!({}));

        let resp = match method {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": self.name, "version": self.version }
                }
            }),
            "ping" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {},
            }),
            m if m.starts_with("notifications/") || m.starts_with("$/") || m == "initialized" => {
                if !has_id {
                    if is_batch {
                        return None;
                    }
                    return Some(json!({ "jsonrpc": "2.0", "result": { "ack": true } }));
                }
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {},
                })
            }
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": self.to_mcp_tools(),
            }),
            "tools/call" => {
                if let Some(p) = req.get("params") {
                    if !p.is_null() && !p.is_object() {
                        return if !has_id && is_batch {
                            None
                        } else {
                            Some(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": { "code": -32602, "message": "Invalid params: expected JSON object" }
                            }))
                        };
                    }
                }
                let tool_name = params.get("name").and_then(Value::as_str);
                let Some(valid_name) = tool_name
                    .filter(|n| !n.is_empty() && self.tools.iter().any(|t| t.name == *n))
                else {
                    return if !has_id && is_batch {
                        None
                    } else {
                        Some(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": {
                                "code": -32602,
                                "message": format!(
                                    "Invalid params: tool '{}' is not declared in SKILL.md",
                                    tool_name.unwrap_or("")
                                )
                            }
                        }))
                    };
                };
                if let Some(a) = params.get("arguments") {
                    if !a.is_null() && !a.is_object() {
                        return if !has_id && is_batch {
                            None
                        } else {
                            Some(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": { "code": -32602, "message": "Invalid params: arguments must be a JSON object" }
                            }))
                        };
                    }
                }
                let args = params
                    .get("arguments")
                    .filter(|a| a.is_object())
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let action_json = json!({
                    "action": valid_name,
                    "args": args,
                })
                .to_string();
                match pool.step_transactional(env_id, &action_json, fuel_budget, epoch_deadline_ms) {
                    Ok(out) => {
                        let state_hash = if out.state_hash_hex.is_empty() {
                            pool.state_hash_hex(env_id).unwrap_or_default()
                        } else {
                            out.state_hash_hex
                        };
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "content": [{ "type": "text", "text": out.response_json }],
                                "isError": out.status != 0 || out.trap_kind.is_some(),
                                "meta": {
                                    "fuel_consumed": out.fuel_consumed,
                                    "memory_bytes": out.memory_bytes,
                                    "latency_us": out.latency_us,
                                    "rolled_back": out.rolled_back,
                                    "prune_branch": out.prune_branch,
                                    "trap_kind": out.trap_kind,
                                    "state_hash": state_hash,
                                }
                            }
                        })
                    }
                    Err(e) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32000, "message": e.to_string() }
                    }),
                }
            }
            other => {
                if !has_id {
                    if is_batch {
                        return None;
                    }
                    return Some(json!({ "jsonrpc": "2.0", "result": { "ack": true } }));
                }
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32601, "message": format!("Method not found: {other}") }
                })
            }
        };
        if is_batch && !has_id {
            None
        } else {
            Some(resp)
        }
    }
}

fn parse_tool_line(line: &str) -> Option<SkillToolSpec> {
    let rest = line.strip_prefix("- `")?;
    let name_end = rest.find('`')?;
    let name = rest[..name_end].to_string();
    let after_name = rest[name_end + 1..].trim_start_matches(':').trim();

    let (schema_str, desc) = if let Some(s_rest) = after_name.strip_prefix('`') {
        let s_end = find_closing_backtick(s_rest)?;
        let s = &s_rest[..s_end];
        let d = s_rest[s_end + 1..]
            .trim()
            .trim_start_matches('—')
            .trim_start_matches('-')
            .trim()
            .to_string();
        (s, d)
    } else {
        (
            "{}",
            after_name
                .trim_start_matches('—')
                .trim_start_matches('-')
                .trim()
                .to_string(),
        )
    };

    if let Ok(mut schema_val) = serde_json::from_str::<Value>(schema_str) {
        if let Some(obj) = schema_val.as_object_mut() {
            if obj.get("type").and_then(Value::as_str) == Some("object")
                && obj.get("properties").is_some_and(Value::is_object)
            {
                obj.entry("required".to_string())
                    .or_insert_with(|| Value::Array(Vec::new()));
                return Some(SkillToolSpec {
                    name,
                    description: desc,
                    input_schema: schema_val,
                });
            }
        }
    }

    let mut properties = Map::new();
    let mut required = Vec::new();
    let inner = schema_str
        .trim()
        .trim_start_matches('{')
        .trim_end_matches('}');
    for pair in split_top_level_commas(inner) {
        let p = pair.trim();
        if p.is_empty() {
            continue;
        }
        if let Some((k, v)) = p.split_once(':') {
            let raw_key = k.trim();
            let (key_clean, key_opt) = match raw_key.strip_suffix('?') {
                Some(stripped) => (unquote_yaml_scalar(stripped), true),
                None => {
                    let unquoted = unquote_yaml_scalar(raw_key);
                    match unquoted.strip_suffix('?') {
                        Some(inner) => (inner.trim().to_string(), true),
                        None => (unquoted, false),
                    }
                }
            };
            let raw_val = v.trim();
            let (val_clean, val_opt) = match raw_val.strip_suffix('?') {
                Some(stripped) => (unquote_yaml_scalar(stripped), true),
                None => {
                    let unquoted = unquote_yaml_scalar(raw_val);
                    match unquoted.strip_suffix('?') {
                        Some(inner) => (inner.trim().to_string(), true),
                        None => (unquoted, false),
                    }
                }
            };
            let key = key_clean;
            let json_ty = match val_clean.as_str() {
                "string" | "integer" | "number" | "boolean" | "array" | "object" => {
                    val_clean.as_str()
                }
                "int" | "i64" | "i32" => "integer",
                "float" | "f64" | "f32" | "double" => "number",
                "bool" => "boolean",
                "list" => "array",
                s if s.starts_with('[') => "array",
                s if s.starts_with('{') => "object",
                _ => "string",
            };
            properties.insert(key.clone(), json!({ "type": json_ty }));
            if !(key_opt || val_opt) {
                required.push(Value::String(key));
            }
        }
    }

    Some(SkillToolSpec {
        name,
        description: desc,
        input_schema: json!({
            "type": "object",
            "properties": properties,
            "required": required,
        }),
    })
}

fn find_closing_backtick(s: &str) -> Option<usize> {
    if !s.trim_start().starts_with('{') {
        return s.find('`');
    }
    let mut in_double_quote = false;
    let mut escaped = false;
    for (idx, ch) in s.char_indices() {
        if in_double_quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double_quote = false;
            }
            continue;
        }
        match ch {
            '"' => in_double_quote = true,
            '`' => return Some(idx),
            _ => {}
        }
    }
    None
}

fn strip_yaml_inline_comment(s: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut prev_ws = true;
    let mut it = s.char_indices().peekable();
    while let Some((idx, ch)) = it.next() {
        if let Some(q) = quote {
            if q == '"' {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    quote = None;
                }
            } else if ch == '\'' {
                if matches!(it.peek(), Some(&(_, '\''))) {
                    it.next();
                } else {
                    quote = None;
                }
            }
            prev_ws = false;
            continue;
        }
        match ch {
            '"' | '\'' => {
                quote = Some(ch);
                prev_ws = false;
            }
            '#' if prev_ws => return s[..idx].trim_end(),
            c if c.is_whitespace() => prev_ws = true,
            _ => prev_ws = false,
        }
    }
    s.trim_end()
}

fn unquote_yaml_scalar(s: &str) -> String {
    let t = strip_yaml_inline_comment(s).trim();
    if t.len() >= 2 {
        if let Some(inner) = t.strip_prefix('"').and_then(|x| x.strip_suffix('"')) {
            if let Ok(unescaped) = serde_json::from_str::<String>(t) {
                return unescaped;
            }
            return inner.to_string();
        }
        if let Some(inner) = t.strip_prefix('\'').and_then(|x| x.strip_suffix('\'')) {
            return inner.replace("''", "'");
        }
    }
    t.to_string()
}

fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut it = s.char_indices().peekable();
    while let Some((idx, ch)) = it.next() {
        if let Some(q) = quote {
            if q == '"' {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    quote = None;
                }
            } else if ch == '\'' {
                if matches!(it.peek(), Some(&(_, '\''))) {
                    it.next();
                } else {
                    quote = None;
                }
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '{' | '[' | '(' => depth += 1,
            '}' | ']' | ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(&s[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    if start <= s.len() {
        parts.push(&s[start..]);
    }
    parts
}
