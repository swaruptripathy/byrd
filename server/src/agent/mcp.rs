use crate::config::McpServerConfig;
use crate::providers::ToolSpec;
use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tracing::{debug, info};

const MAX_MCP_OUTPUT_CHARS: usize = 8_000;
const MCP_INIT_TIMEOUT_SECS: u64 = 90;
const MCP_CALL_TIMEOUT_SECS: u64 = 25;

/// Unified MCP (Model Context Protocol) JSON-RPC 2.0 client supporting:
/// - **Remote Streamable HTTP / SSE MCP** (paste 1 URL + optional Bearer token — Zapier, Pipedream, Notion, Linear, Composio, etc.)
/// - **Local stdio MCP** (Node.js `npx`, Python `uvx`, or Rust local binaries)
pub struct McpClient {
    pub server_name: String,
    pub default_risk: String,
    transport: McpTransport,
    next_id: AtomicU64,
}

enum McpTransport {
    Stdio {
        _child: Child,
        io: Mutex<McpIo>,
        stderr_tail: Arc<Mutex<Vec<String>>>,
    },
    Http {
        http: reqwest::Client,
        url: String,
        headers: HashMap<String, String>,
        session_id: Mutex<Option<String>>,
    },
}

struct McpIo {
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl McpClient {
    pub async fn connect(cfg: &McpServerConfig) -> Result<Self> {
        let client = if cfg.is_http() {
            let url = cfg
                .url
                .as_deref()
                .map(str::trim)
                .filter(|u| !u.is_empty())
                .ok_or_else(|| anyhow!("Remote MCP '{}' is missing a URL", cfg.name))?
                .to_string();

            let http = reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .connect_timeout(Duration::from_secs(10))
                .build()
                .context("failed to build HTTP client for remote MCP")?;

            Self {
                server_name: cfg.name.clone(),
                default_risk: cfg.risk.clone(),
                transport: McpTransport::Http {
                    http,
                    url,
                    headers: cfg.headers.clone(),
                    session_id: Mutex::new(None),
                },
                next_id: AtomicU64::new(1),
            }
        } else {
            let mut child = Command::new(&cfg.command)
                .args(&cfg.args)
                .env("NPM_CONFIG_UPDATE_NOTIFIER", "false")
                .env("NO_UPDATE_NOTIFIER", "1")
                .envs(&cfg.env)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .with_context(|| format!("failed to spawn '{}' ({})", cfg.name, cfg.command))?;

            let stdin = child.stdin.take().ok_or_else(|| anyhow!("missing MCP stdin"))?;
            let stdout = child
                .stdout
                .take()
                .ok_or_else(|| anyhow!("missing MCP stdout"))?;

            let stderr_tail: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

            // Drain stderr continuously in the background while retaining meaningful error lines.
            if let Some(stderr) = child.stderr.take() {
                let server_name = cfg.name.clone();
                let tail = stderr_tail.clone();
                tokio::spawn(async move {
                    let mut reader = BufReader::new(stderr);
                    let mut line = String::new();
                    while let Ok(n) = reader.read_line(&mut line).await {
                        if n == 0 {
                            break;
                        }
                        let trimmed = line.trim().to_string();
                        if !trimmed.is_empty() {
                            debug!(mcp_server = %server_name, stderr = %trimmed, "mcp stderr");
                            let lower = trimmed.to_lowercase();
                            let is_npm_noise = lower.starts_with("npm notice")
                                || lower.starts_with("npm warn");
                            if !is_npm_noise {
                                let mut guard = tail.lock().await;
                                if guard.len() >= 10 {
                                    guard.remove(0);
                                }
                                guard.push(trimmed);
                            }
                        }
                        line.clear();
                    }
                });
            }

            Self {
                server_name: cfg.name.clone(),
                default_risk: cfg.risk.clone(),
                transport: McpTransport::Stdio {
                    _child: child,
                    io: Mutex::new(McpIo {
                        stdin,
                        stdout: BufReader::new(stdout),
                    }),
                    stderr_tail,
                },
                next_id: AtomicU64::new(1),
            }
        };

        client
            .request_with_timeout(
                "initialize",
                json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": { "name": "byrd", "version": "0.1.0" }
                }),
                Duration::from_secs(MCP_INIT_TIMEOUT_SECS),
            )
            .await?;

        // Best-effort initialized notification (some hosted HTTP MCP proxies return 202/204/405).
        let _ = client
            .notify("notifications/initialized", json!({}))
            .await;

        info!(
            server = %cfg.name,
            transport = if cfg.is_http() { "http" } else { "stdio" },
            "connected to MCP server"
        );
        Ok(client)
    }

    pub async fn list_tools(&self) -> Result<Vec<ToolSpec>> {
        let res = self
            .request_with_timeout("tools/list", json!({}), Duration::from_secs(20))
            .await?;
        let mut out = Vec::new();
        if let Some(arr) = res.get("tools").and_then(|v| v.as_array()) {
            for item in arr {
                let raw_name = item["name"].as_str().unwrap_or_default();
                if raw_name.is_empty() {
                    continue;
                }
                out.push(ToolSpec {
                    name: format!("mcp__{}__{}", self.server_name, raw_name),
                    description: item["description"]
                        .as_str()
                        .unwrap_or("MCP tool")
                        .to_string(),
                    parameters: item
                        .get("inputSchema")
                        .cloned()
                        .unwrap_or_else(|| json!({"type": "object", "properties": {}})),
                });
            }
        }
        Ok(out)
    }

    pub async fn call_tool(&self, raw_tool_name: &str, arguments: Value) -> Result<String> {
        let res = self
            .request_with_timeout(
                "tools/call",
                json!({
                    "name": raw_tool_name,
                    "arguments": arguments
                }),
                Duration::from_secs(MCP_CALL_TIMEOUT_SECS),
            )
            .await?;

        let rendered = if let Some(blocks) = res.get("content").and_then(|v| v.as_array()) {
            let texts: Vec<&str> = blocks
                .iter()
                .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
                .collect();
            if texts.is_empty() {
                res.to_string()
            } else {
                texts.join("\n")
            }
        } else {
            res.to_string()
        };

        if rendered.chars().count() > MAX_MCP_OUTPUT_CHARS {
            let truncated: String = rendered.chars().take(MAX_MCP_OUTPUT_CHARS).collect();
            Ok(format!("{truncated}\n...[truncated]"))
        } else {
            Ok(rendered)
        }
    }

    async fn notify(&self, method: &str, params: Value) -> Result<()> {
        let msg = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        match &self.transport {
            McpTransport::Stdio { io, .. } => {
                let mut io = io.lock().await;
                io.stdin
                    .write_all(format!("{}\n", msg).as_bytes())
                    .await?;
                io.stdin.flush().await?;
                Ok(())
            }
            McpTransport::Http {
                http,
                url,
                headers,
                session_id,
            } => {
                let mut req = http
                    .post(url)
                    .header("Content-Type", "application/json")
                    .header("Accept", "application/json, text/event-stream");
                for (k, v) in headers {
                    req = req.header(k, v);
                }
                if let Some(sid) = session_id.lock().await.as_deref() {
                    req = req.header("Mcp-Session-Id", sid);
                }
                let _ = req.json(&msg).send().await;
                Ok(())
            }
        }
    }

    async fn request_with_timeout(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let msg = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });

        match &self.transport {
            McpTransport::Stdio {
                io, stderr_tail, ..
            } => {
                let mut io = io.lock().await;
                io.stdin
                    .write_all(format!("{}\n", msg).as_bytes())
                    .await?;
                io.stdin.flush().await?;

                let fut = async {
                    let mut line = String::new();
                    loop {
                        line.clear();
                        let n = io.stdout.read_line(&mut line).await?;
                        if n == 0 {
                            let hint = read_stderr_hint(stderr_tail).await;
                            return match hint {
                                Some(h) => Err(anyhow!("{h}")),
                                None => Err(anyhow!(
                                    "MCP server '{}' exited before replying",
                                    self.server_name
                                )),
                            };
                        }
                        let val: Value = match serde_json::from_str(line.trim()) {
                            Ok(v) => v,
                            Err(_) => continue,
                        };
                        if val.get("id").and_then(|v| v.as_u64()) == Some(id) {
                            if let Some(err) = val.get("error") {
                                return Err(anyhow!("MCP error: {err}"));
                            }
                            return Ok(val.get("result").cloned().unwrap_or(Value::Null));
                        }
                    }
                };

                match tokio::time::timeout(timeout, fut).await {
                    Ok(res) => res,
                    Err(_) => {
                        let hint = read_stderr_hint(stderr_tail).await;
                        match hint {
                            Some(h) => Err(anyhow!("Timed out ({h})")),
                            None => Err(anyhow!(
                                "MCP '{method}' timed out after {}s",
                                timeout.as_secs()
                            )),
                        }
                    }
                }
            }
            McpTransport::Http {
                http,
                url,
                headers,
                session_id,
            } => {
                let mut req = http
                    .post(url)
                    .timeout(timeout)
                    .header("Content-Type", "application/json")
                    .header("Accept", "application/json, text/event-stream");
                for (k, v) in headers {
                    req = req.header(k, v);
                }
                if let Some(sid) = session_id.lock().await.as_deref() {
                    req = req.header("Mcp-Session-Id", sid);
                }

                let resp = req
                    .json(&msg)
                    .send()
                    .await
                    .with_context(|| format!("HTTP request to '{}' failed", self.server_name))?;

                if let Some(sid) = resp
                    .headers()
                    .get("mcp-session-id")
                    .and_then(|v| v.to_str().ok())
                {
                    *session_id.lock().await = Some(sid.to_string());
                }

                let status = resp.status();
                let content_type = resp
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_lowercase();
                let body = resp.text().await.unwrap_or_default();

                if !status.is_success() {
                    let snippet: String = body.trim().chars().take(160).collect();
                    return Err(anyhow!("HTTP {status}: {snippet}"));
                }

                parse_http_mcp_body(&body, &content_type, id)
            }
        }
    }
}

async fn read_stderr_hint(stderr_tail: &Mutex<Vec<String>>) -> Option<String> {
    tokio::time::sleep(Duration::from_millis(120)).await;
    let guard = stderr_tail.lock().await;
    if guard.is_empty() {
        return None;
    }
    let joined = guard
        .iter()
        .rev()
        .take(3)
        .cloned()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join(" | ");
    Some(joined)
}

/// Parses either a direct JSON-RPC response or a Streamable HTTP `text/event-stream` (SSE) payload.
pub fn parse_http_mcp_body(body: &str, content_type: &str, expected_id: u64) -> Result<Value> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Ok(Value::Null);
    }

    if content_type.contains("text/event-stream") || trimmed.starts_with("event:") || trimmed.starts_with("data:") {
        let mut fallback: Option<Value> = None;
        for line in trimmed.lines() {
            let line = line.trim();
            let Some(payload) = line.strip_prefix("data:") else {
                continue;
            };
            let payload = payload.trim();
            if payload.is_empty() || payload == "[DONE]" {
                continue;
            }
            if let Ok(val) = serde_json::from_str::<Value>(payload) {
                if val.get("id").and_then(|v| v.as_u64()) == Some(expected_id) {
                    if let Some(err) = val.get("error") {
                        return Err(anyhow!("MCP error: {err}"));
                    }
                    return Ok(val.get("result").cloned().unwrap_or(Value::Null));
                }
                if val.get("result").is_some() || val.get("error").is_some() {
                    fallback = Some(val);
                }
            }
        }
        if let Some(val) = fallback {
            if let Some(err) = val.get("error") {
                return Err(anyhow!("MCP error: {err}"));
            }
            return Ok(val.get("result").cloned().unwrap_or(Value::Null));
        }
        return Err(anyhow!("Remote MCP SSE response contained no JSON-RPC result"));
    }

    let val: Value = serde_json::from_str(trimmed)
        .with_context(|| format!("Invalid JSON from remote MCP: {}", &trimmed[..trimmed.len().min(120)]))?;
    if let Some(err) = val.get("error") {
        return Err(anyhow!("MCP error: {err}"));
    }
    Ok(val.get("result").cloned().unwrap_or(Value::Null))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_streamable_http_sse_response() {
        let sse = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"tools\":[{\"name\":\"list_emails\"}]}}\n\n";
        let res = parse_http_mcp_body(sse, "text/event-stream", 1).unwrap();
        assert_eq!(res["tools"][0]["name"], "list_emails");
    }

    #[test]
    fn parses_plain_json_http_response() {
        let body = "{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"ok\"}]}}";
        let res = parse_http_mcp_body(body, "application/json", 2).unwrap();
        assert_eq!(res["content"][0]["text"], "ok");
    }
}
