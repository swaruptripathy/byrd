use crate::agent::mac_apps;
use crate::agent::mcp::McpClient;
use crate::config::{IntegrationsFile, McpServerConfig};
use crate::memory::{MemoryStore, NewMemoryInput, RELEVANT_RECALL_TOKEN_BUDGET};
use crate::protocol::IntegrationItem;
use crate::providers::ToolSpec;
use anyhow::{anyhow, Context, Result};
use chrono::Local;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, Mutex};
use tracing::{info, warn};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RiskLevel {
    ReadOnly,
    Medium,
    High,
}

impl RiskLevel {
    pub fn as_str(&self) -> &'static str {
        match self {
            RiskLevel::ReadOnly => "read_only",
            RiskLevel::Medium => "medium",
            RiskLevel::High => "high",
        }
    }

    pub fn from_policy(policy: &str, raw_tool_name: &str) -> Self {
        match policy.to_lowercase().as_str() {
            "read_only" | "low" => RiskLevel::ReadOnly,
            "high" => RiskLevel::High,
            "medium" => RiskLevel::Medium,
            _ => infer_tool_risk(raw_tool_name),
        }
    }
}

/// Smart automatic risk classifier for MCP tools when server risk is set to "auto".
/// Fail-safe: unrecognized tools default to Medium (requires wrist approval).
pub fn infer_tool_risk(raw_tool_name: &str) -> RiskLevel {
    let lower = raw_tool_name.to_lowercase();

    let high_keywords = [
        "send", "delete", "remove", "trash", "purge", "pay", "purchase", "buy", "book",
        "transfer", "exec", "shell", "command", "drop", "destroy", "cancel_order",
    ];
    if high_keywords.iter().any(|k| contains_word_part(&lower, k)) {
        return RiskLevel::High;
    }

    let write_keywords = [
        "create", "update", "edit", "write", "modify", "move", "draft", "reply", "schedule",
        "post", "publish", "insert", "append", "set", "add", "assign", "archive", "mark",
        "toggle", "turn_",
    ];
    if write_keywords.iter().any(|k| contains_word_part(&lower, k)) {
        return RiskLevel::Medium;
    }

    let read_prefixes = [
        "get_", "list_", "search_", "read_", "find_", "fetch_", "show_", "view_", "check_",
        "query_", "count_", "describe_", "lookup_", "weather", "forecast", "status",
    ];
    if read_prefixes
        .iter()
        .any(|p| lower.starts_with(p) || lower == p.trim_end_matches('_'))
    {
        return RiskLevel::ReadOnly;
    }

    RiskLevel::Medium
}

fn contains_word_part(text: &str, keyword: &str) -> bool {
    text == keyword
        || text.starts_with(&format!("{keyword}_"))
        || text.starts_with(&format!("{keyword}-"))
        || text.contains(&format!("_{keyword}"))
        || text.contains(&format!("-{keyword}"))
        || text.ends_with(&format!("_{keyword}"))
}

#[derive(Debug, Clone, Serialize)]
pub struct FullMcpIntegration {
    pub name: String,
    pub display_name: String,
    pub enabled: bool,
    pub connected: bool,
    pub tool_count: usize,
    pub transport: String,
    pub url: Option<String>,
    pub headers: HashMap<String, String>,
    pub command: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub risk: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FullIntegrationsSnapshot {
    pub builtins: Vec<IntegrationItem>,
    pub mac_apps: Vec<IntegrationItem>,
    pub mcp_servers: Vec<FullMcpIntegration>,
    pub is_macos: bool,
    pub companion_voices: HashMap<String, String>,
}

struct LiveMcpEntry {
    client: Arc<McpClient>,
    tools: Vec<ToolSpec>,
}

struct DynamicIntegrations {
    weather_enabled: bool,
    web_search_enabled: bool,
    notes_enabled: bool,
    mac_calendar_enabled: bool,
    mac_reminders_enabled: bool,
    mac_mail_enabled: bool,
    mac_notes_enabled: bool,
    configs: Vec<McpServerConfig>,
    live: HashMap<String, LiveMcpEntry>,
    errors: HashMap<String, String>,
    companion_voices: HashMap<String, String>,
    integrations_file: Option<String>,
}

impl DynamicIntegrations {
    fn builtins_map(&self) -> HashMap<String, bool> {
        let mut m = HashMap::new();
        m.insert("weather".to_string(), self.weather_enabled);
        m.insert("web_search".to_string(), self.web_search_enabled);
        m.insert("notes".to_string(), self.notes_enabled);
        m.insert("mac_calendar".to_string(), self.mac_calendar_enabled);
        m.insert("mac_reminders".to_string(), self.mac_reminders_enabled);
        m.insert("mac_mail".to_string(), self.mac_mail_enabled);
        m.insert("mac_notes".to_string(), self.mac_notes_enabled);
        m
    }
}

pub struct ToolRegistry {
    memory: Arc<MemoryStore>,
    http: reqwest::Client,
    state: Mutex<DynamicIntegrations>,
    enable_demo_tools: bool,
    changes_tx: broadcast::Sender<()>,
}

impl ToolRegistry {
    #[cfg(test)]
    pub async fn new(
        configs: Vec<McpServerConfig>,
        integrations_file: Option<String>,
        enable_demo_tools: bool,
    ) -> Self {
        let memory = Arc::new(MemoryStore::open_in_memory().expect("in-memory sqlite"));
        Self::new_with_builtins(
            configs,
            HashMap::new(),
            HashMap::new(),
            integrations_file,
            memory,
            enable_demo_tools,
        )
        .await
    }

    pub async fn new_with_builtins(
        configs: Vec<McpServerConfig>,
        builtin_overrides: HashMap<String, bool>,
        companion_voices: HashMap<String, String>,
        integrations_file: Option<String>,
        memory: Arc<MemoryStore>,
        enable_demo_tools: bool,
    ) -> Self {
        let mut live = HashMap::new();
        let mut errors = HashMap::new();

        for cfg in &configs {
            if !cfg.enabled {
                continue;
            }
            match McpClient::connect(cfg).await {
                Ok(client) => {
                    let tools = client.list_tools().await.unwrap_or_default();
                    info!(server = %cfg.name, tools = tools.len(), "loaded MCP integration");
                    live.insert(
                        cfg.name.clone(),
                        LiveMcpEntry {
                            client: Arc::new(client),
                            tools,
                        },
                    );
                }
                Err(err) => {
                    warn!(server = %cfg.name, error = %err, "MCP integration unavailable");
                    errors.insert(cfg.name.clone(), short_error(&err));
                }
            }
        }

        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(12))
            .connect_timeout(Duration::from_secs(5))
            .user_agent("ByrdWatchCompanion/0.1 (https://github.com/byrd)")
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let (changes_tx, _) = broadcast::channel(32);

        Self {
            memory,
            http,
            state: Mutex::new(DynamicIntegrations {
                weather_enabled: *builtin_overrides.get("weather").unwrap_or(&true),
                web_search_enabled: *builtin_overrides.get("web_search").unwrap_or(&true),
                notes_enabled: *builtin_overrides.get("notes").unwrap_or(&true),
                mac_calendar_enabled: *builtin_overrides.get("mac_calendar").unwrap_or(&false),
                mac_reminders_enabled: *builtin_overrides.get("mac_reminders").unwrap_or(&false),
                mac_mail_enabled: *builtin_overrides.get("mac_mail").unwrap_or(&false),
                mac_notes_enabled: *builtin_overrides.get("mac_notes").unwrap_or(&false),
                configs,
                live,
                errors,
                companion_voices,
                integrations_file,
            }),
            enable_demo_tools,
            changes_tx,
        }
    }

    /// Subscribe to live integration changes so connected watches auto-sync immediately.
    pub fn subscribe_changes(&self) -> broadcast::Receiver<()> {
        self.changes_tx.subscribe()
    }

    fn notify_changed(&self) {
        let _ = self.changes_tx.send(());
    }

    /// Resolves the active voice for a companion: user override from `/setup` -> companion default -> global default.
    pub async fn voice_for_companion(&self, companion_id: &str, global_default: &str) -> String {
        let key = companion_id.trim().to_lowercase();
        let st = self.state.lock().await;
        if let Some(custom) = st.companion_voices.get(&key) {
            if super::is_supported_voice(custom) {
                return custom.trim().to_lowercase();
            }
        }
        drop(st);
        let spec = super::companion_spec(&key, &[]);
        spec.voice_override
            .map(String::from)
            .unwrap_or_else(|| global_default.to_string())
    }

    /// Updates a companion's voice preference persistently and notifies live sessions.
    pub async fn set_companion_voice(
        &self,
        companion_id: &str,
        voice: &str,
    ) -> Result<HashMap<String, String>> {
        let comp = match companion_id.trim().to_lowercase().as_str() {
            "nori" => "nori",
            "pip" => "pip",
            "oona" => "oona",
            other => return Err(anyhow!("Unknown companion '{other}'")),
        };
        let clean_voice = voice.trim().to_lowercase();
        if !super::is_supported_voice(&clean_voice) {
            return Err(anyhow!(
                "Unsupported voice '{clean_voice}'. Supported: {}",
                super::SUPPORTED_REALTIME_VOICES.join(", ")
            ));
        }
        let result = {
            let mut st = self.state.lock().await;
            st.companion_voices.insert(comp.to_string(), clean_voice);
            persist_integrations(&st);
            resolved_voices_map(&st.companion_voices)
        };
        self.notify_changed();
        Ok(result)
    }

    pub async fn list_integrations(&self) -> Vec<IntegrationItem> {
        let st = self.state.lock().await;
        let mut items = vec![
            IntegrationItem {
                id: "weather".to_string(),
                name: "Weather".to_string(),
                kind: "builtin".to_string(),
                enabled: st.weather_enabled,
                connected: st.weather_enabled,
                tool_count: if st.weather_enabled { 1 } else { 0 },
                detail: if st.weather_enabled {
                    "Live · Worldwide forecasts".to_string()
                } else {
                    "Off".to_string()
                },
            },
            IntegrationItem {
                id: "web_search".to_string(),
                name: "Web Search".to_string(),
                kind: "builtin".to_string(),
                enabled: st.web_search_enabled,
                connected: st.web_search_enabled,
                tool_count: if st.web_search_enabled { 1 } else { 0 },
                detail: if st.web_search_enabled {
                    "Live · Instant answers & Wikipedia".to_string()
                } else {
                    "Off".to_string()
                },
            },
            IntegrationItem {
                id: "notes".to_string(),
                name: "Voice Notes".to_string(),
                kind: "builtin".to_string(),
                enabled: st.notes_enabled,
                connected: st.notes_enabled,
                tool_count: if st.notes_enabled { 2 } else { 0 },
                detail: if st.notes_enabled {
                    "Live · Quick watch memory".to_string()
                } else {
                    "Off".to_string()
                },
            },
        ];

        if mac_apps::is_supported() {
            items.push(IntegrationItem {
                id: "mac_calendar".to_string(),
                name: "Calendar".to_string(),
                kind: "mac_app".to_string(),
                enabled: st.mac_calendar_enabled,
                connected: st.mac_calendar_enabled,
                tool_count: if st.mac_calendar_enabled { 2 } else { 0 },
                detail: if st.mac_calendar_enabled {
                    "Live · Mac Calendar (iCloud / Google)".to_string()
                } else {
                    "1-tap · Uses your Mac Calendar app".to_string()
                },
            });
            items.push(IntegrationItem {
                id: "mac_reminders".to_string(),
                name: "Reminders".to_string(),
                kind: "mac_app".to_string(),
                enabled: st.mac_reminders_enabled,
                connected: st.mac_reminders_enabled,
                tool_count: if st.mac_reminders_enabled { 2 } else { 0 },
                detail: if st.mac_reminders_enabled {
                    "Live · Mac Reminders".to_string()
                } else {
                    "1-tap · Uses your Mac Reminders app".to_string()
                },
            });
            items.push(IntegrationItem {
                id: "mac_mail".to_string(),
                name: "Mail".to_string(),
                kind: "mac_app".to_string(),
                enabled: st.mac_mail_enabled,
                connected: st.mac_mail_enabled,
                tool_count: if st.mac_mail_enabled { 3 } else { 0 },
                detail: if st.mac_mail_enabled {
                    "Live · Mac Mail (send asks watch)".to_string()
                } else {
                    "1-tap · Uses your Mac Mail app".to_string()
                },
            });
            items.push(IntegrationItem {
                id: "mac_notes".to_string(),
                name: "Apple Notes".to_string(),
                kind: "mac_app".to_string(),
                enabled: st.mac_notes_enabled,
                connected: st.mac_notes_enabled,
                tool_count: if st.mac_notes_enabled { 2 } else { 0 },
                detail: if st.mac_notes_enabled {
                    "Live · Mac Notes".to_string()
                } else {
                    "1-tap · Uses your Mac Notes app".to_string()
                },
            });
        }

        for cfg in &st.configs {
            let live_entry = st.live.get(&cfg.name);
            let connected = live_entry.is_some();
            let tool_count = live_entry.map(|e| e.tools.len()).unwrap_or(0);
            let detail = if !cfg.enabled {
                if cfg.is_http() {
                    "Off · Cloud MCP".to_string()
                } else {
                    "Off · Local MCP".to_string()
                }
            } else if connected {
                format!("Live · {tool_count} tools")
            } else if let Some(err) = st.errors.get(&cfg.name) {
                format!("Setup needed: {err}")
            } else {
                "Disconnected".to_string()
            };

            items.push(IntegrationItem {
                id: cfg.name.clone(),
                name: prettify_id(&cfg.name),
                kind: "mcp".to_string(),
                enabled: cfg.enabled,
                connected,
                tool_count,
                detail,
            });
        }

        items
    }

    pub async fn set_integration(&self, id: &str, enabled: bool) -> Result<Vec<IntegrationItem>> {
        let handled_builtin = {
            let mut st = self.state.lock().await;
            let matched = match id {
                "weather" => {
                    st.weather_enabled = enabled;
                    true
                }
                "web_search" => {
                    st.web_search_enabled = enabled;
                    true
                }
                "notes" => {
                    st.notes_enabled = enabled;
                    true
                }
                "mac_calendar" => {
                    st.mac_calendar_enabled = enabled;
                    true
                }
                "mac_reminders" => {
                    st.mac_reminders_enabled = enabled;
                    true
                }
                "mac_mail" => {
                    st.mac_mail_enabled = enabled;
                    true
                }
                "mac_notes" => {
                    st.mac_notes_enabled = enabled;
                    true
                }
                _ => false,
            };
            if matched {
                persist_integrations(&st);
            }
            matched
        };

        if handled_builtin {
            self.notify_changed();
            return Ok(self.list_integrations().await);
        }

        // Look up the target MCP server config
        let cfg_clone = {
            let mut st = self.state.lock().await;
            let cfg = st
                .configs
                .iter_mut()
                .find(|c| c.name == id)
                .ok_or_else(|| anyhow!("Unknown integration '{id}'"))?;
            cfg.enabled = enabled;
            let clone = cfg.clone();
            if !enabled {
                st.live.remove(id);
                st.errors.remove(id);
            }
            persist_integrations(&st);
            clone
        };

        if enabled {
            match McpClient::connect(&cfg_clone).await {
                Ok(client) => {
                    let tools = client.list_tools().await.unwrap_or_default();
                    info!(server = %cfg_clone.name, tools = tools.len(), "hot-enabled MCP integration");
                    let mut st = self.state.lock().await;
                    st.errors.remove(id);
                    st.live.insert(
                        cfg_clone.name,
                        LiveMcpEntry {
                            client: Arc::new(client),
                            tools,
                        },
                    );
                }
                Err(err) => {
                    warn!(server = %cfg_clone.name, error = %err, "hot-enable MCP failed");
                    let mut st = self.state.lock().await;
                    st.live.remove(id);
                    st.errors.insert(cfg_clone.name, short_error(&err));
                }
            }
        } else {
            info!(server = %id, "hot-disabled MCP integration");
        }

        self.notify_changed();
        Ok(self.list_integrations().await)
    }

    pub async fn full_snapshot(&self) -> FullIntegrationsSnapshot {
        let all = self.list_integrations().await;
        let builtins = all.iter().filter(|i| i.kind == "builtin").cloned().collect();
        let mac_apps = all.iter().filter(|i| i.kind == "mac_app").cloned().collect();

        let st = self.state.lock().await;
        let mcp_servers = st
            .configs
            .iter()
            .map(|cfg| {
                let entry = st.live.get(&cfg.name);
                FullMcpIntegration {
                    name: cfg.name.clone(),
                    display_name: prettify_id(&cfg.name),
                    enabled: cfg.enabled,
                    connected: entry.is_some(),
                    tool_count: entry.map(|e| e.tools.len()).unwrap_or(0),
                    transport: if cfg.is_http() {
                        "http".to_string()
                    } else {
                        "stdio".to_string()
                    },
                    url: cfg.url.clone(),
                    headers: cfg.headers.clone(),
                    command: cfg.command.clone(),
                    args: cfg.args.clone(),
                    env: cfg.env.clone(),
                    risk: cfg.risk.clone(),
                    error: st.errors.get(&cfg.name).cloned(),
                }
            })
            .collect();

        let companion_voices = resolved_voices_map(&st.companion_voices);

        FullIntegrationsSnapshot {
            builtins,
            mac_apps,
            mcp_servers,
            is_macos: mac_apps::is_supported(),
            companion_voices,
        }
    }

    pub async fn upsert_mcp_server(
        &self,
        mut cfg: McpServerConfig,
    ) -> Result<FullIntegrationsSnapshot> {
        let clean_name: String = cfg
            .name
            .trim()
            .to_lowercase()
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        if clean_name.is_empty() {
            return Err(anyhow!("App name cannot be empty"));
        }

        if cfg.is_http() {
            let url = cfg.url.as_deref().unwrap_or("").trim().to_string();
            if !(url.starts_with("https://") || url.starts_with("http://")) {
                return Err(anyhow!("Remote MCP URL must start with https:// or http://"));
            }
            cfg.transport = "http".to_string();
            cfg.url = Some(url);
            cfg.command.clear();
        } else {
            if cfg.command.trim().is_empty() {
                return Err(anyhow!("Command cannot be empty for local MCP"));
            }
            cfg.transport = "stdio".to_string();
            cfg.url = None;
            cfg.command = cfg.command.trim().to_string();
        }
        cfg.name = clean_name.clone();

        {
            let mut st = self.state.lock().await;
            st.live.remove(&clean_name);
            st.errors.remove(&clean_name);
            if let Some(existing) = st.configs.iter_mut().find(|c| c.name == clean_name) {
                *existing = cfg.clone();
            } else {
                st.configs.push(cfg.clone());
            }
            persist_integrations(&st);
        }

        if cfg.enabled {
            let _ = self.set_integration(&clean_name, true).await;
        } else {
            self.notify_changed();
        }
        Ok(self.full_snapshot().await)
    }

    pub async fn delete_mcp_server(&self, name: &str) -> Result<FullIntegrationsSnapshot> {
        {
            let mut st = self.state.lock().await;
            st.live.remove(name);
            st.errors.remove(name);
            let before = st.configs.len();
            st.configs.retain(|c| c.name != name);
            if st.configs.len() == before {
                return Err(anyhow!("Integration '{name}' not found"));
            }
            persist_integrations(&st);
        }
        self.notify_changed();
        Ok(self.full_snapshot().await)
    }

    pub async fn specs(&self) -> Vec<ToolSpec> {
        let st = self.state.lock().await;
        let mut list = vec![
            ToolSpec {
                name: "get_current_time".to_string(),
                description: "Get the current local date and time on the user's host machine."
                    .to_string(),
                parameters: json!({ "type": "object", "properties": {} }),
            },
            ToolSpec {
                name: "go_to_sleep".to_string(),
                description: "Put Nori to sleep and close the smartwatch companion when the user says bye, bye bye, goodbye, goodnight, go to sleep, turn off, or stop listening.".to_string(),
                parameters: json!({ "type": "object", "properties": {} }),
            },
            ToolSpec {
                name: "remember_memory".to_string(),
                description: "Save a durable or temporary personal memory about the user into long-term SQLite memory. Use kind='identity' (home city, job), 'preference' (likes/style), 'relationship' (family/friends), 'episodic' (events like interviews/trips), or 'working' (active projects/short-term trips with expires_in_days so temporary travel never overwrites permanent identity).".to_string(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "kind": {
                            "type": "string",
                            "enum": ["identity", "preference", "relationship", "episodic", "working"],
                            "description": "Category of memory"
                        },
                        "content": { "type": "string", "description": "Clear, concise fact to remember" },
                        "tags": { "type": "string", "description": "Optional space-separated keywords" },
                        "importance": { "type": "integer", "description": "1 (minor) to 5 (critical)", "default": 3 },
                        "pinned": { "type": "boolean", "description": "Pin to always-loaded Core Identity (use sparingly for core facts)", "default": false },
                        "expires_in_days": { "type": "integer", "description": "Optional auto-expiration in days for temporary trips/plans (e.g. 7)" },
                        "source": { "type": "string", "enum": ["explicit", "inferred"], "default": "explicit" }
                    },
                    "required": ["kind", "content"]
                }),
            },
            ToolSpec {
                name: "recall_memory".to_string(),
                description: "Search the user's long-term SQLite memory vault (FTS5 BM25) for facts, preferences, people, past events, or working context.".to_string(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "Search topic, person, or keywords" },
                        "kind": { "type": "string", "description": "Optional filter: identity, preference, relationship, episodic, working" }
                    },
                    "required": ["query"]
                }),
            },
            ToolSpec {
                name: "update_memory".to_string(),
                description: "Update/version an existing permanent memory when the user corrects a fact (keeps clean history instead of duplicate facts).".to_string(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "id_or_query": { "type": "string", "description": "Memory ID (mem_...) or phrase matching the old fact" },
                        "new_content": { "type": "string", "description": "Updated fact text" },
                        "kind": { "type": "string", "description": "Optional new kind" },
                        "pinned": { "type": "boolean", "description": "Optional updated pin state" },
                        "expires_in_days": { "type": "integer", "description": "Optional new expiration in days" }
                    },
                    "required": ["id_or_query", "new_content"]
                }),
            },
            ToolSpec {
                name: "forget_memory".to_string(),
                description: "Permanently delete a memory from SQLite and live context when the user asks you to forget something.".to_string(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "id_or_query": { "type": "string", "description": "Memory ID or keyword to permanently forget" }
                    },
                    "required": ["id_or_query"]
                }),
            },
        ];

        if st.weather_enabled {
            list.push(ToolSpec {
                name: "get_weather".to_string(),
                description: "Get live current weather and today's forecast (temperature, conditions, rain chance, wind) for any city worldwide. No API key needed.".to_string(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "location": {
                            "type": "string",
                            "description": "City or place name, e.g. 'Berlin', 'San Francisco', 'Tokyo'"
                        }
                    },
                    "required": ["location"]
                }),
            });
        }

        if st.web_search_enabled {
            list.push(ToolSpec {
                name: "web_search".to_string(),
                description: "Search the web and Wikipedia for live facts, news summaries, people, places, or quick answers.".to_string(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "query": {
                            "type": "string",
                            "description": "Search query"
                        }
                    },
                    "required": ["query"]
                }),
            });
        }

        if st.notes_enabled {
            list.push(ToolSpec {
                name: "save_note".to_string(),
                description: "Save a quick voice note or reminder to watch memory.".to_string(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "note": { "type": "string", "description": "Text to remember" }
                    },
                    "required": ["note"]
                }),
            });
            list.push(ToolSpec {
                name: "list_notes".to_string(),
                description: "List saved voice notes from watch memory.".to_string(),
                parameters: json!({ "type": "object", "properties": {} }),
            });
        }

        if mac_apps::is_supported() {
            if st.mac_calendar_enabled {
                list.push(ToolSpec {
                    name: "calendar_list_events".to_string(),
                    description: "List upcoming events from the user's Mac Calendar (includes synced iCloud & Google calendars).".to_string(),
                    parameters: json!({
                        "type": "object",
                        "properties": {
                            "days_ahead": { "type": "integer", "description": "Number of days ahead to check (1 for today, 7 for this week)", "default": 2 }
                        }
                    }),
                });
                list.push(ToolSpec {
                    name: "calendar_create_event".to_string(),
                    description: "Create a new calendar event on the user's Mac Calendar (requires watch approval).".to_string(),
                    parameters: json!({
                        "type": "object",
                        "properties": {
                            "title": { "type": "string", "description": "Event title" },
                            "start_datetime": { "type": "string", "description": "Natural date/time string like 'January 2, 2027 3:00 PM'" },
                            "duration_minutes": { "type": "integer", "description": "Duration in minutes (default 30)", "default": 30 }
                        },
                        "required": ["title", "start_datetime"]
                    }),
                });
            }
            if st.mac_reminders_enabled {
                list.push(ToolSpec {
                    name: "reminders_list".to_string(),
                    description: "List open to-dos and reminders from the user's Mac Reminders app.".to_string(),
                    parameters: json!({ "type": "object", "properties": {} }),
                });
                list.push(ToolSpec {
                    name: "reminders_add".to_string(),
                    description: "Add a new reminder to the user's Mac Reminders app.".to_string(),
                    parameters: json!({
                        "type": "object",
                        "properties": {
                            "title": { "type": "string", "description": "Reminder title" },
                            "notes": { "type": "string", "description": "Optional extra notes", "default": "" }
                        },
                        "required": ["title"]
                    }),
                });
            }
            if st.mac_mail_enabled {
                list.push(ToolSpec {
                    name: "mail_list_recent".to_string(),
                    description: "List recent or unread emails from the user's Mac Mail inbox.".to_string(),
                    parameters: json!({
                        "type": "object",
                        "properties": {
                            "limit": { "type": "integer", "description": "Max emails to return (default 5)", "default": 5 },
                            "unread_only": { "type": "boolean", "description": "Only return unread messages", "default": false }
                        }
                    }),
                });
                list.push(ToolSpec {
                    name: "mail_search".to_string(),
                    description: "Search emails in the user's Mac Mail inbox by sender or subject.".to_string(),
                    parameters: json!({
                        "type": "object",
                        "properties": {
                            "query": { "type": "string", "description": "Keyword, sender name, or subject" }
                        },
                        "required": ["query"]
                    }),
                });
                list.push(ToolSpec {
                    name: "mail_send".to_string(),
                    description: "Send an email via Mac Mail (requires explicit watch approval first).".to_string(),
                    parameters: json!({
                        "type": "object",
                        "properties": {
                            "to": { "type": "string", "description": "Recipient email address" },
                            "subject": { "type": "string", "description": "Email subject" },
                            "body": { "type": "string", "description": "Email body text" }
                        },
                        "required": ["to", "subject", "body"]
                    }),
                });
            }
            if st.mac_notes_enabled {
                list.push(ToolSpec {
                    name: "notes_search".to_string(),
                    description: "Search or list Apple Notes on the user's Mac.".to_string(),
                    parameters: json!({
                        "type": "object",
                        "properties": {
                            "query": { "type": "string", "description": "Search keyword (empty string lists recent notes)", "default": "" }
                        }
                    }),
                });
                list.push(ToolSpec {
                    name: "notes_create".to_string(),
                    description: "Create a new Apple Note on the user's Mac.".to_string(),
                    parameters: json!({
                        "type": "object",
                        "properties": {
                            "title": { "type": "string", "description": "Note title" },
                            "body": { "type": "string", "description": "Note content" }
                        },
                        "required": ["title", "body"]
                    }),
                });
            }
        }

        if self.enable_demo_tools {
            list.push(ToolSpec {
                name: "demo_sensitive_action".to_string(),
                description: "Demonstrate a sensitive external action that requires wrist approval first.".to_string(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "action": { "type": "string" },
                        "target": { "type": "string" }
                    },
                    "required": ["action", "target"]
                }),
            });
        }

        for entry in st.live.values() {
            list.extend(entry.tools.clone());
        }

        list
    }

    pub async fn risk_for(&self, tool_name: &str) -> RiskLevel {
        match tool_name {
            "get_current_time"
            | "get_weather"
            | "web_search"
            | "list_notes"
            | "save_note"
            | "remember_memory"
            | "recall_memory"
            | "update_memory"
            | "go_to_sleep"
            | "calendar_list_events"
            | "reminders_list"
            | "reminders_add"
            | "mail_list_recent"
            | "mail_search"
            | "notes_search"
            | "notes_create" => RiskLevel::ReadOnly,
            "calendar_create_event" | "forget_memory" => RiskLevel::Medium,
            "mail_send" | "demo_sensitive_action" => RiskLevel::High,
            _ if tool_name.starts_with("mcp__") => {
                let parts: Vec<&str> = tool_name.splitn(3, "__").collect();
                if parts.len() == 3 {
                    let st = self.state.lock().await;
                    if let Some(entry) = st.live.get(parts[1]) {
                        return RiskLevel::from_policy(&entry.client.default_risk, parts[2]);
                    }
                    return infer_tool_risk(parts[2]);
                }
                RiskLevel::Medium
            }
            _ => RiskLevel::Medium,
        }
    }

    pub fn approval_summary(&self, tool_name: &str, args: &Value) -> (String, String) {
        if tool_name == "demo_sensitive_action" {
            let action = args["action"].as_str().unwrap_or("External action");
            let target = args["target"].as_str().unwrap_or("recipient");
            return (action.to_string(), format!("{action} -> {target}?"));
        }

        let title = if tool_name.starts_with("mcp__") {
            let parts: Vec<&str> = tool_name.splitn(3, "__").collect();
            if parts.len() == 3 {
                format!("{} · {}", prettify_id(parts[1]), prettify_id(parts[2]))
            } else {
                prettify_id(tool_name)
            }
        } else {
            prettify_id(tool_name)
        };

        let summary = if let Some(obj) = args.as_object() {
            let mut highlights = Vec::new();
            for key in [
                "to",
                "recipient",
                "subject",
                "title",
                "id_or_query",
                "start_datetime",
                "summary",
                "query",
                "path",
            ] {
                if let Some(val) = obj.get(key).and_then(|v| v.as_str()) {
                    highlights.push(format!("{key}: {val}"));
                }
            }
            if highlights.is_empty() {
                args.to_string().chars().take(90).collect()
            } else {
                highlights.join(" · ").chars().take(100).collect()
            }
        } else {
            args.to_string().chars().take(90).collect()
        };

        (title, summary)
    }

    pub async fn execute(&self, tool_name: &str, args: Value) -> Result<String> {
        match tool_name {
            "get_current_time" => Ok(Local::now().format("%A, %B %d, %Y %H:%M").to_string()),
            "get_weather" => {
                let location = args["location"]
                    .as_str()
                    .ok_or_else(|| anyhow!("missing 'location'"))?;
                self.fetch_open_meteo_weather(location).await
            }
            "web_search" => {
                let query = args["query"]
                    .as_str()
                    .ok_or_else(|| anyhow!("missing 'query'"))?;
                self.fetch_web_search(query).await
            }
            "save_note" => {
                let note = args["note"]
                    .as_str()
                    .ok_or_else(|| anyhow!("missing 'note'"))?;
                let saved = self.memory.save_note(note)?;
                Ok(format!("Saved persistent note #{}: {}", saved.id, saved.content))
            }
            "list_notes" => {
                let notes = self.memory.list_notes(15)?;
                if notes.is_empty() {
                    Ok("No notes saved yet.".to_string())
                } else {
                    let formatted: Vec<String> = notes
                        .into_iter()
                        .map(|n| format!("#{}: {}", n.id, n.content))
                        .collect();
                    Ok(formatted.join(" | "))
                }
            }
            "remember_memory" => {
                let kind = args["kind"].as_str().unwrap_or("episodic").to_string();
                let content = args["content"]
                    .as_str()
                    .ok_or_else(|| anyhow!("missing 'content'"))?
                    .to_string();
                let tags = args["tags"].as_str().unwrap_or("").to_string();
                let importance = args["importance"].as_i64().unwrap_or(3);
                let pinned = args["pinned"].as_bool().unwrap_or(false);
                let expires_in_days = args["expires_in_days"].as_i64();
                let source = args["source"].as_str().unwrap_or("explicit").to_string();
                let rec = self.memory.remember(NewMemoryInput {
                    kind,
                    content,
                    tags,
                    source,
                    confidence: 1.0,
                    importance,
                    pinned,
                    expires_in_days,
                    expires_at: None,
                })?;
                Ok(format!(
                    "Remembered [{} · id={}]: {}",
                    rec.kind, rec.id, rec.content
                ))
            }
            "recall_memory" => {
                let query = args["query"]
                    .as_str()
                    .ok_or_else(|| anyhow!("missing 'query'"))?;
                let kind = args["kind"].as_str();
                match self.memory.build_relevant_recall_block(
                    query,
                    kind,
                    RELEVANT_RECALL_TOKEN_BUDGET,
                ) {
                    Some(block) => Ok(block),
                    None => Ok(format!("No stored memories matched '{query}'.")),
                }
            }
            "update_memory" => {
                let target = args["id_or_query"]
                    .as_str()
                    .ok_or_else(|| anyhow!("missing 'id_or_query'"))?;
                let new_content = args["new_content"]
                    .as_str()
                    .ok_or_else(|| anyhow!("missing 'new_content'"))?;
                let kind = args["kind"].as_str();
                let pinned = args["pinned"].as_bool();
                let expires_in_days = args["expires_in_days"].as_i64();
                let rec = self.memory.update_memory(
                    target,
                    new_content,
                    kind,
                    pinned,
                    expires_in_days,
                )?;
                Ok(format!(
                    "Updated memory [{} · id={}]: {}",
                    rec.kind, rec.id, rec.content
                ))
            }
            "forget_memory" => {
                let target = args["id_or_query"]
                    .as_str()
                    .ok_or_else(|| anyhow!("missing 'id_or_query'"))?;
                let n = self.memory.forget(target)?;
                if n == 0 {
                    Ok(format!("No matching memory found for '{target}'."))
                } else {
                    Ok(format!("Permanently forgot {n} matching memory item(s)."))
                }
            }
            "go_to_sleep" => Ok(
                "Putting watch to sleep after your brief farewell (say 2-4 warm words like 'Goodnight!')."
                    .to_string(),
            ),
            "calendar_list_events" => {
                let days = args["days_ahead"].as_i64().unwrap_or(2);
                mac_apps::calendar_list_events(days).await
            }
            "calendar_create_event" => {
                let title = args["title"]
                    .as_str()
                    .ok_or_else(|| anyhow!("missing 'title'"))?;
                let start = args["start_datetime"]
                    .as_str()
                    .ok_or_else(|| anyhow!("missing 'start_datetime'"))?;
                let dur = args["duration_minutes"].as_i64().unwrap_or(30);
                mac_apps::calendar_create_event(title, start, dur).await
            }
            "reminders_list" => mac_apps::reminders_list().await,
            "reminders_add" => {
                let title = args["title"]
                    .as_str()
                    .ok_or_else(|| anyhow!("missing 'title'"))?;
                let notes = args["notes"].as_str().unwrap_or("");
                mac_apps::reminders_add(title, notes).await
            }
            "mail_list_recent" => {
                let limit = args["limit"].as_i64().unwrap_or(5);
                let unread = args["unread_only"].as_bool().unwrap_or(false);
                mac_apps::mail_list_recent(limit, unread).await
            }
            "mail_search" => {
                let query = args["query"]
                    .as_str()
                    .ok_or_else(|| anyhow!("missing 'query'"))?;
                mac_apps::mail_search(query).await
            }
            "mail_send" => {
                let to = args["to"].as_str().ok_or_else(|| anyhow!("missing 'to'"))?;
                let subject = args["subject"]
                    .as_str()
                    .ok_or_else(|| anyhow!("missing 'subject'"))?;
                let body = args["body"].as_str().unwrap_or("");
                mac_apps::mail_send(to, subject, body).await
            }
            "notes_search" => {
                let query = args["query"].as_str().unwrap_or("");
                mac_apps::notes_search(query).await
            }
            "notes_create" => {
                let title = args["title"]
                    .as_str()
                    .ok_or_else(|| anyhow!("missing 'title'"))?;
                let body = args["body"].as_str().unwrap_or("");
                mac_apps::notes_create(title, body).await
            }
            "demo_sensitive_action" if self.enable_demo_tools => {
                let action = args["action"].as_str().unwrap_or("action");
                let target = args["target"].as_str().unwrap_or("target");
                Ok(format!(
                    "Demo executed '{action}' for '{target}' after wrist approval."
                ))
            }
            _ if tool_name.starts_with("mcp__") => {
                let parts: Vec<&str> = tool_name.splitn(3, "__").collect();
                if parts.len() != 3 {
                    return Err(anyhow!("invalid MCP tool name: {tool_name}"));
                }
                let client = {
                    let st = self.state.lock().await;
                    st.live
                        .get(parts[1])
                        .map(|e| e.client.clone())
                        .ok_or_else(|| anyhow!("MCP server '{}' not connected", parts[1]))?
                };
                client.call_tool(parts[2], args).await
            }
            _ => Err(anyhow!("unknown tool: {tool_name}")),
        }
    }

    async fn fetch_web_search(&self, query: &str) -> Result<String> {
        let mut snippets: Vec<String> = Vec::new();

        // 1. DuckDuckGo Instant Answer JSON API (zero key)
        if let Ok(resp) = self
            .http
            .get("https://api.duckduckgo.com/")
            .query(&[
                ("q", query),
                ("format", "json"),
                ("no_html", "1"),
                ("skip_disambig", "1"),
            ])
            .send()
            .await
        {
            if let Ok(val) = resp.json::<Value>().await {
                if let Some(ans) = val["Answer"].as_str().filter(|s| !s.is_empty()) {
                    snippets.push(format!("Answer: {ans}"));
                }
                if let Some(abs) = val["AbstractText"].as_str().filter(|s| !s.is_empty()) {
                    let src = val["AbstractSource"].as_str().unwrap_or("Web");
                    snippets.push(format!("{src}: {abs}"));
                }
                if let Some(topics) = val["RelatedTopics"].as_array() {
                    for t in topics.iter().take(3) {
                        if let Some(txt) = t["Text"].as_str().filter(|s| !s.is_empty()) {
                            snippets.push(format!("• {txt}"));
                        }
                    }
                }
            }
        }

        // 2. Fallback / enrichment from Wikipedia OpenSearch + Summary (zero key)
        if snippets.is_empty() {
            if let Ok(resp) = self
                .http
                .get("https://en.wikipedia.org/w/api.php")
                .query(&[
                    ("action", "query"),
                    ("list", "search"),
                    ("srsearch", query),
                    ("srlimit", "3"),
                    ("format", "json"),
                ])
                .send()
                .await
            {
                if let Ok(val) = resp.json::<Value>().await {
                    if let Some(results) = val["query"]["search"].as_array() {
                        for r in results.iter().take(3) {
                            let title = r["title"].as_str().unwrap_or("");
                            let raw_snip = r["snippet"].as_str().unwrap_or("");
                            let clean = strip_html_tags(raw_snip);
                            if !title.is_empty() {
                                snippets.push(format!("{title}: {clean}"));
                            }
                        }
                    }
                }
            }
        }

        if snippets.is_empty() {
            Ok(format!(
                "No instant web summary found for '{query}'. Answer using your general knowledge if appropriate."
            ))
        } else {
            Ok(snippets.join("\n"))
        }
    }

    async fn fetch_open_meteo_weather(&self, location: &str) -> Result<String> {
        let geo_resp: Value = self
            .http
            .get("https://geocoding-api.open-meteo.com/v1/search")
            .query(&[("name", location), ("count", "1"), ("language", "en")])
            .send()
            .await
            .context("geocoding request failed")?
            .json()
            .await
            .context("invalid geocoding JSON")?;

        let place = geo_resp["results"]
            .as_array()
            .and_then(|arr| arr.first())
            .ok_or_else(|| anyhow!("Could not find location '{location}'"))?;

        let lat = place["latitude"]
            .as_f64()
            .ok_or_else(|| anyhow!("missing latitude"))?;
        let lon = place["longitude"]
            .as_f64()
            .ok_or_else(|| anyhow!("missing longitude"))?;
        let city = place["name"].as_str().unwrap_or(location);
        let country = place["country"].as_str().unwrap_or("");

        let forecast: Value = self
            .http
            .get("https://api.open-meteo.com/v1/forecast")
            .query(&[
                ("latitude", lat.to_string()),
                ("longitude", lon.to_string()),
                (
                    "current",
                    "temperature_2m,apparent_temperature,weather_code,wind_speed_10m".to_string(),
                ),
                (
                    "daily",
                    "temperature_2m_max,temperature_2m_min,precipitation_probability_max"
                        .to_string(),
                ),
                ("timezone", "auto".to_string()),
                ("forecast_days", "2".to_string()),
            ])
            .send()
            .await
            .context("weather forecast request failed")?
            .json()
            .await
            .context("invalid weather JSON")?;

        let cur = &forecast["current"];
        let temp_c = cur["temperature_2m"].as_f64().unwrap_or(0.0);
        let feels_c = cur["apparent_temperature"].as_f64().unwrap_or(temp_c);
        let wind_kmh = cur["wind_speed_10m"].as_f64().unwrap_or(0.0);
        let code = cur["weather_code"].as_i64().unwrap_or(0);
        let condition = wmo_condition(code);

        let daily = &forecast["daily"];
        let max_c = daily["temperature_2m_max"][0].as_f64().unwrap_or(temp_c);
        let min_c = daily["temperature_2m_min"][0].as_f64().unwrap_or(temp_c);
        let rain_pct = daily["precipitation_probability_max"][0]
            .as_i64()
            .unwrap_or(0);

        Ok(format!(
            "{city} ({country}): {condition}, {temp_c:.1}°C (feels like {feels_c:.1}°C), \
             wind {wind_kmh:.0} km/h. Today's high {max_c:.1}°C, low {min_c:.1}°C, \
             rain chance {rain_pct}%."
        ))
    }
}

fn resolved_voices_map(overrides: &HashMap<String, String>) -> HashMap<String, String> {
    let mut m = HashMap::new();
    for (id, fallback) in [("nori", "shimmer"), ("pip", "ash"), ("oona", "sage")] {
        let v = overrides
            .get(id)
            .filter(|s| super::is_supported_voice(s))
            .map(|s| s.trim().to_lowercase())
            .unwrap_or_else(|| fallback.to_string());
        m.insert(id.to_string(), v);
    }
    m
}

fn persist_integrations(st: &DynamicIntegrations) {
    let Some(path) = &st.integrations_file else {
        return;
    };
    let payload = IntegrationsFile {
        builtins: st.builtins_map(),
        mcp_servers: st.configs.clone(),
        companion_voices: st.companion_voices.clone(),
    };
    if let Ok(json) = serde_json::to_string_pretty(&payload) {
        if let Err(err) = std::fs::write(path, json) {
            warn!(path = %path, error = %err, "could not persist integrations file");
        }
    }
}

fn short_error(err: &anyhow::Error) -> String {
    let s = err.to_string();
    s.chars().take(240).collect()
}

fn strip_html_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.replace("&quot;", "\"")
        .replace("&amp;", "&")
        .replace("&#039;", "'")
}

fn prettify_id(raw: &str) -> String {
    raw.split(['_', '-'])
        .filter(|s| !s.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn wmo_condition(code: i64) -> &'static str {
    match code {
        0 => "Clear sky",
        1 | 2 => "Partly cloudy",
        3 => "Overcast",
        45 | 48 => "Foggy",
        51 | 53 | 55 => "Drizzle",
        61 | 63 | 65 => "Rain",
        66 | 67 => "Freezing rain",
        71 | 73 | 75 | 77 => "Snow",
        80 | 81 | 82 => "Rain showers",
        85 | 86 => "Snow showers",
        95 | 96 | 99 => "Thunderstorm",
        _ => "Cloudy",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smart_mcp_risk_classifier_separates_reads_from_writes() {
        assert_eq!(infer_tool_risk("list_events"), RiskLevel::ReadOnly);
        assert_eq!(infer_tool_risk("search_emails"), RiskLevel::ReadOnly);
        assert_eq!(infer_tool_risk("get_message"), RiskLevel::ReadOnly);
        assert_eq!(infer_tool_risk("create_event"), RiskLevel::Medium);
        assert_eq!(infer_tool_risk("draft_email"), RiskLevel::Medium);
        assert_eq!(infer_tool_risk("send_email"), RiskLevel::High);
        assert_eq!(infer_tool_risk("delete_event"), RiskLevel::High);
        assert_eq!(infer_tool_risk("mystery_action"), RiskLevel::Medium);
    }

    #[tokio::test]
    async fn approval_summary_formats_mcp_tools_cleanly() {
        let reg = ToolRegistry::new(vec![], None, false).await;
        let (title, summary) = reg.approval_summary(
            "mcp__gmail__send_email",
            &json!({"to": "alex@acme.com", "subject": "Flight confirmed"}),
        );
        assert_eq!(title, "Gmail · Send Email");
        assert_eq!(summary, "to: alex@acme.com · subject: Flight confirmed");
    }

    #[tokio::test]
    async fn toggling_weather_updates_specs_and_status() {
        let reg = ToolRegistry::new(vec![], None, false).await;
        assert!(reg.specs().await.iter().any(|t| t.name == "get_weather"));
        let items = reg.set_integration("weather", false).await.unwrap();
        assert!(!items.iter().find(|i| i.id == "weather").unwrap().enabled);
        assert!(!reg.specs().await.iter().any(|t| t.name == "get_weather"));
    }

    #[tokio::test]
    async fn companion_voice_defaults_and_custom_overrides_work() {
        let reg = ToolRegistry::new(vec![], None, false).await;
        assert_eq!(reg.voice_for_companion("nori", "shimmer").await, "shimmer");
        assert_eq!(reg.voice_for_companion("pip", "shimmer").await, "ash");

        let updated = reg.set_companion_voice("pip", "verse").await.unwrap();
        assert_eq!(updated.get("pip").map(String::as_str), Some("verse"));
        assert_eq!(reg.voice_for_companion("pip", "shimmer").await, "verse");

        assert!(reg.set_companion_voice("pip", "not_a_real_voice").await.is_err());
    }

    #[tokio::test]
    async fn remote_http_mcp_connects_and_executes_tool_over_loopback() {
        use axum::{routing::post, Json, Router};
        use tokio::net::TcpListener;

        let app = Router::new().route(
            "/mcp",
            post(|Json(body): Json<Value>| async move {
                let id = body["id"].clone();
                let method = body["method"].as_str().unwrap_or("");
                let result = match method {
                    "initialize" => json!({
                        "protocolVersion": "2024-11-05",
                        "capabilities": {},
                        "serverInfo": { "name": "mock-cloud", "version": "1.0" }
                    }),
                    "tools/list" => json!({
                        "tools": [{
                            "name": "list_emails",
                            "description": "List recent emails",
                            "inputSchema": { "type": "object", "properties": {} }
                        }]
                    }),
                    "tools/call" => json!({
                        "content": [{ "type": "text", "text": "You have 1 email from Alex." }]
                    }),
                    _ => json!({}),
                };
                Json(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
            }),
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let reg = ToolRegistry::new(vec![], None, false).await;
        let snap = reg
            .upsert_mcp_server(McpServerConfig {
                name: "zapier".to_string(),
                enabled: true,
                transport: "http".to_string(),
                url: Some(format!("http://{addr}/mcp")),
                headers: HashMap::new(),
                command: String::new(),
                args: vec![],
                env: HashMap::new(),
                risk: "auto".to_string(),
            })
            .await
            .unwrap();

        let z = snap.mcp_servers.iter().find(|m| m.name == "zapier").unwrap();
        assert!(z.connected, "expected remote HTTP MCP to connect: {:?}", z.error);
        assert_eq!(z.tool_count, 1);

        let out = reg
            .execute("mcp__zapier__list_emails", json!({}))
            .await
            .unwrap();
        assert_eq!(out, "You have 1 email from Alex.");
        server_task.abort();
    }
}
