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

        let body = if let Some(rest) = text.strip_prefix("---\n") {
            if let Some(end_idx) = rest.find("\n---") {
                let fm = &rest[..end_idx];
                let mut in_caps = false;
                for line in fm.lines() {
                    let t = line.trim();
                    if let Some(v) = t.strip_prefix("name:") {
                        name = v.trim().to_string();
                        in_caps = false;
                    } else if let Some(v) = t.strip_prefix("version:") {
                        version = v.trim().to_string();
                        in_caps = false;
                    } else if let Some(v) = t.strip_prefix("description:") {
                        description = v.trim().to_string();
                        in_caps = false;
                    } else if t == "capabilities:" {
                        in_caps = true;
                    } else if in_caps {
                        if let Some(cap) = t.strip_prefix("- ") {
                            capabilities.push(cap.trim().to_string());
                        } else if !t.is_empty() && !line.starts_with(' ') {
                            in_caps = false;
                        }
                    }
                }
                &rest[end_idx + 4..]
            } else {
                text
            }
        } else {
            text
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

        Ok(Self {
            name,
            version,
            description,
            capabilities,
            tools,
        })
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

    /// Handles a standard MCP JSON-RPC 2.0 request (`initialize`, `tools/list`, `tools/call`)
    /// directly inside `SandboxPool::step_transactional` with tenant Fuel & memory caps.
    pub fn handle_mcp_rpc(
        &self,
        pool: &SandboxPool,
        env_id: u64,
        request_json: &str,
        fuel_budget: Option<u64>,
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
        let id = req.get("id").cloned().unwrap_or(Value::Null);
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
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
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": self.to_mcp_tools(),
            }),
            "tools/call" => {
                let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                let action_json = json!({
                    "action": tool_name,
                    "args": args,
                })
                .to_string();
                match pool.step_transactional(env_id, &action_json, fuel_budget, None) {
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
            other => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("Method not found: {other}") }
            }),
        };
        resp.to_string()
    }
}

fn parse_tool_line(line: &str) -> Option<SkillToolSpec> {
    let rest = line.strip_prefix("- `")?;
    let name_end = rest.find('`')?;
    let name = rest[..name_end].to_string();
    let after_name = rest[name_end + 1..].trim_start_matches(':').trim();

    let (schema_str, desc) = if let Some(s_rest) = after_name.strip_prefix('`') {
        let s_end = s_rest.find('`')?;
        let s = &s_rest[..s_end];
        let d = s_rest[s_end + 1..]
            .trim()
            .trim_start_matches('—')
            .trim_start_matches('-')
            .trim()
            .to_string();
        (s, d)
    } else {
        ("{}", after_name.to_string())
    };

    let mut properties = Map::new();
    let mut required = Vec::new();
    let inner = schema_str
        .trim()
        .trim_start_matches('{')
        .trim_end_matches('}');
    for pair in inner.split(',') {
        let p = pair.trim();
        if p.is_empty() {
            continue;
        }
        if let Some((k, v)) = p.split_once(':') {
            let key = k.trim().trim_matches('"').to_string();
            let raw_ty = v.trim().trim_matches('"');
            let json_ty = match raw_ty {
                "string" | "integer" | "number" | "boolean" | "array" | "object" => raw_ty,
                "int" | "i64" | "i32" => "integer",
                "bool" => "boolean",
                _ => "string",
            };
            properties.insert(key.clone(), json!({ "type": json_ty }));
            required.push(Value::String(key));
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
