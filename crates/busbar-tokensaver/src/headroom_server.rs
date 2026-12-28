use std::sync::{Arc, Mutex};

use busbar_db::repo::Repo;
use serde_json::{Value, json};

use crate::{
    RTKConfig,
    headroom::{BuiltinCompressResult, compress_messages},
    headroom_mcp::{self, Request, Response},
    headroom_memory::{HeadroomMemory, MemoryStore},
};

pub struct McpServer {
    repo: Option<Arc<Repo>>,
    memory: Arc<MemoryStore>,
    stats: Mutex<(u64, u64)>,
}

impl McpServer {
    pub fn new(repo: Option<Arc<Repo>>, memory: Arc<MemoryStore>) -> Self {
        Self {
            repo,
            memory,
            stats: Mutex::new((0, 0)),
        }
    }

    pub fn handle(&self, method: &str, body: &[u8]) -> Response {
        let request: Request = match serde_json::from_slice(body) {
            Ok(request) => request,
            Err(_) => return headroom_mcp::parse_error(),
        };
        if method != "POST" {
            return headroom_mcp::error(
                request.id,
                headroom_mcp::INVALID_REQUEST,
                "Invalid Request",
            );
        }
        if let Err(response) = headroom_mcp::validate_request(&request) {
            return response;
        }
        let id = request.id.clone();
        match request.method.as_str() {
            "initialize" => headroom_mcp::success(
                id,
                json!({"protocolVersion":headroom_mcp::PROTOCOL_VERSION,"capabilities":{"tools":{},"resources":{}},"serverInfo":{"name":"headroom","version":"1"}}),
            ),
            "tools/list" => headroom_mcp::success(id, json!({"tools":self.tools()})),
            "tools/call" => self.call_tool(id, request.params.unwrap_or(Value::Null)),
            "resources/read" => self.read_resource(id, request.params.unwrap_or(Value::Null)),
            _ => headroom_mcp::error(id, headroom_mcp::METHOD_NOT_FOUND, "Method not found"),
        }
    }

    fn tools(&self) -> Vec<Value> {
        let mut tools = vec![
            json!({"name":"headroom_compress","description":"Compress conversation messages","inputSchema":{"type":"object","properties":{"messages":{"type":"array"},"session_id":{"type":"string"}},"required":["messages"]}}),
            json!({"name":"headroom_stats","description":"Compression statistics","inputSchema":{"type":"object","properties":{}}}),
        ];
        if self.repo.is_some() {
            tools.extend([
                json!({"name":"gateway_list_combos","inputSchema":{"type":"object","properties":{}}}),
                json!({"name":"gateway_list_providers","inputSchema":{"type":"object","properties":{}}}),
                json!({"name":"gateway_usage_summary","inputSchema":{"type":"object","properties":{"since":{"type":"string"}}}}),
                json!({"name":"gateway_health","inputSchema":{"type":"object","properties":{}}}),
            ]);
        }
        tools
    }

    fn call_tool(&self, id: Option<Value>, params: Value) -> Response {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return headroom_mcp::error(id, headroom_mcp::INVALID_PARAMS, "tool name required");
        };
        let args = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let result = match name {
            "headroom_compress" => self.compress(&args),
            "headroom_stats" => {
                let stats = self.stats.lock().expect("stats lock poisoned");
                Ok(json!({"compressions":stats.0,"tokens_saved":stats.1}))
            }
            "gateway_list_combos" => self.list_combos(),
            "gateway_list_providers" => self.list_providers(),
            "gateway_usage_summary" => self.usage(&args),
            "gateway_health" => self.health(),
            _ => return headroom_mcp::error(id, headroom_mcp::INVALID_PARAMS, "unknown tool"),
        };
        match result {
            Ok(value) => headroom_mcp::success(id, headroom_mcp::text_result(&value)),
            Err(message) => headroom_mcp::error(id, headroom_mcp::INTERNAL_ERROR, message),
        }
    }

    fn compress(&self, args: &Value) -> Result<Value, String> {
        let Some(messages) = args.get("messages").and_then(Value::as_array) else {
            return Err("messages must be an array".into());
        };
        let session = args.get("session_id").and_then(Value::as_str).unwrap_or("");
        let mut outcome = compress_messages(messages, &RTKConfig::default());
        if !session.is_empty()
            && let Some(entry) = self.memory.lookup(session, messages)
            && entry.length == messages.len()
        {
            outcome = Some(BuiltinCompressResult {
                messages: entry.compressed_messages,
                tokens_saved: entry.tokens_saved.max(0) as usize,
                compressed: true,
            });
        }
        if let Some(result) = outcome {
            if !session.is_empty() {
                self.memory.store(
                    session,
                    messages,
                    &result.messages,
                    result.tokens_saved as i64,
                );
            }
            let mut stats = self.stats.lock().expect("stats lock poisoned");
            stats.0 += 1;
            stats.1 += result.tokens_saved as u64;
            serde_json::to_value(result).map_err(|e| e.to_string())
        } else {
            Ok(json!({"messages":messages,"compressed":false,"tokens_saved":0}))
        }
    }

    fn list_combos(&self) -> Result<Value, String> {
        let repo = self
            .repo
            .as_ref()
            .ok_or_else(|| "gateway database not configured".to_owned())?;
        let entries = repo
            .get_combos()
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|combo| {
                let members = Repo::parse_combo_models(&combo.models)
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|value| {
                        value
                            .get("model")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .collect::<Vec<_>>();
                json!({"name":combo.name,"strategy":combo.strategy,"members":members})
            })
            .collect::<Vec<_>>();
        Ok(json!(entries))
    }

    fn list_providers(&self) -> Result<Value, String> {
        let repo = self
            .repo
            .as_ref()
            .ok_or_else(|| "gateway database not configured".to_owned())?;
        let mut providers = repo
            .provider_active_status()
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter(|(_, active)| *active)
            .map(|(provider, _)| json!({"provider":provider,"active":true}))
            .collect::<Vec<_>>();
        providers.sort_by(|a, b| a["provider"].as_str().cmp(&b["provider"].as_str()));
        Ok(json!(providers))
    }

    fn usage(&self, args: &Value) -> Result<Value, String> {
        let repo = self
            .repo
            .as_ref()
            .ok_or_else(|| "gateway database not configured".to_owned())?;
        let since = args.get("since").and_then(Value::as_str).unwrap_or("");
        let since = if since.is_empty() {
            chrono::Utc::now()
                .checked_sub_signed(chrono::Duration::hours(24))
                .unwrap_or_else(chrono::Utc::now)
                .to_rfc3339()
        } else {
            crate::headroom_detect::normalize_since(since)?
        };
        Ok(json!(
            repo.get_usage_group_by_provider_since(&since)
                .map_err(|e| e.to_string())?
        ))
    }

    fn health(&self) -> Result<Value, String> {
        let (compressions, tokens_saved) = *self.stats.lock().expect("stats lock poisoned");
        let (providers, combos) = if let Some(repo) = &self.repo {
            (
                repo.provider_active_status()
                    .map(|p| p.values().filter(|active| **active).count())
                    .unwrap_or_default(),
                repo.get_combos().map(|v| v.len()).unwrap_or_default(),
            )
        } else {
            (0, 0)
        };
        Ok(
            json!({"status":"ok","connected_providers":providers,"combos":combos,"compressions":compressions,"tokens_saved":tokens_saved}),
        )
    }

    fn read_resource(&self, id: Option<Value>, params: Value) -> Response {
        if params.get("uri").and_then(Value::as_str) != Some("headroom://stats") {
            return headroom_mcp::error(id, -32002, "resource not found");
        }
        let stats = self.stats.lock().expect("stats lock poisoned");
        let payload = json!({"compressions":stats.0,"tokens_saved":stats.1});
        headroom_mcp::success(
            id,
            json!({"contents":[{"uri":"headroom://stats","mimeType":"application/json","text":payload.to_string()}]}),
        )
    }
}
