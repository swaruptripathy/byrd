use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::env;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderKind {
    Mock,
    OpenAiCompat,
    OpenAiRealtime,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// "stdio" (local npx/uvx/binary) or "http" (remote Streamable HTTP / SSE MCP URL)
    #[serde(default = "default_transport")]
    pub transport: String,
    /// Remote MCP endpoint URL (used when transport == "http" or url is set)
    #[serde(default)]
    pub url: Option<String>,
    /// Optional HTTP headers for remote MCP (e.g. Authorization: Bearer ...)
    #[serde(default)]
    pub headers: HashMap<String, String>,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    /// Risk policy for tools from this MCP server: "auto" (smart read/write), "read_only", "medium", or "high"
    #[serde(default = "default_mcp_risk")]
    pub risk: String,
}

impl McpServerConfig {
    pub fn is_http(&self) -> bool {
        self.transport.eq_ignore_ascii_case("http")
            || self.transport.eq_ignore_ascii_case("remote")
            || self
                .url
                .as_deref()
                .map(|u| !u.trim().is_empty())
                .unwrap_or(false)
    }
}

fn default_enabled() -> bool {
    true
}

fn default_transport() -> String {
    "stdio".to_string()
}

fn default_mcp_risk() -> String {
    "auto".to_string()
}

#[derive(Debug, Serialize, Deserialize)]
pub struct IntegrationsFile {
    #[serde(default)]
    pub builtins: HashMap<String, bool>,
    #[serde(default)]
    pub mcp_servers: Vec<McpServerConfig>,
    #[serde(default)]
    pub companion_voices: HashMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub host: String,
    pub port: u16,
    pub auth_token: Option<String>,
    pub provider: ProviderKind,

    pub llm_base_url: String,
    pub llm_api_key: String,
    pub llm_model: String,

    pub stt_base_url: String,
    pub stt_api_key: String,
    pub stt_model: String,

    pub tts_base_url: String,
    pub tts_api_key: String,
    pub tts_model: String,
    pub tts_voice: String,
    pub tts_sample_rate: u32,
    pub realtime_model: String,
    pub wake_word_required: bool,

    pub request_timeout_secs: u64,
    pub approval_timeout_secs: u64,
    pub wake_words: Vec<String>,
    pub integrations_file: String,
    pub memory_db_file: String,
    pub builtin_overrides: HashMap<String, bool>,
    pub mcp_servers: Vec<McpServerConfig>,
    pub companion_voices: HashMap<String, String>,
}

impl Config {
    pub fn from_env() -> Result<Self> {
        let _ = dotenvy::dotenv();

        let host = env::var("HOST").unwrap_or_else(|_| "0.0.0.0".to_string());
        let port = env::var("PORT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(8787);

        let auth_token = non_empty_env("AUTH_TOKEN");

        let llm_base_url = env::var("LLM_BASE_URL")
            .unwrap_or_else(|_| "https://api.openai.com/v1".to_string())
            .trim_end_matches('/')
            .to_string();
        let llm_api_key = non_empty_env("LLM_API_KEY")
            .or_else(|| non_empty_env("OPENAI_API_KEY"))
            .unwrap_or_default();

        // Smart default: if PROVIDER isn't explicitly set, use openai_realtime when an API key is present, else mock.
        let raw_provider = non_empty_env("PROVIDER").unwrap_or_else(|| {
            if llm_api_key.is_empty() {
                "mock".to_string()
            } else {
                "openai_realtime".to_string()
            }
        });
        let provider = match raw_provider.trim().to_lowercase().as_str() {
            "mock" => ProviderKind::Mock,
            "openai_compat" | "openai" | "live" => ProviderKind::OpenAiCompat,
            "openai_realtime" | "realtime" => ProviderKind::OpenAiRealtime,
            other => {
                return Err(anyhow!(
                    "Unknown PROVIDER='{other}'. Expected 'mock', 'openai_compat', or 'openai_realtime'."
                ))
            }
        };

        let llm_model = env::var("LLM_MODEL").unwrap_or_else(|_| "gpt-6-luna".to_string());

        let stt_base_url = non_empty_env("STT_BASE_URL")
            .unwrap_or_else(|| llm_base_url.clone())
            .trim_end_matches('/')
            .to_string();
        let stt_api_key = non_empty_env("STT_API_KEY").unwrap_or_else(|| llm_api_key.clone());
        let stt_model = env::var("STT_MODEL").unwrap_or_else(|_| "whisper-1".to_string());

        let tts_base_url = non_empty_env("TTS_BASE_URL")
            .unwrap_or_else(|| llm_base_url.clone())
            .trim_end_matches('/')
            .to_string();
        let tts_api_key = non_empty_env("TTS_API_KEY").unwrap_or_else(|| llm_api_key.clone());
        let tts_model = env::var("TTS_MODEL").unwrap_or_else(|_| "tts-1".to_string());
        let tts_voice = non_empty_env("VOICE")
            .or_else(|| non_empty_env("TTS_VOICE"))
            .unwrap_or_else(|| "shimmer".to_string());
        let tts_sample_rate = env::var("TTS_SAMPLE_RATE")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(24_000);
        let realtime_model = env::var("REALTIME_MODEL")
            .unwrap_or_else(|_| "gpt-realtime-2.1-mini".to_string());
        let wake_word_required = env::var("WAKE_WORD_REQUIRED")
            .map(|v| !matches!(v.trim().to_lowercase().as_str(), "false" | "0" | "no"))
            .unwrap_or(true);

        let request_timeout_secs = env::var("REQUEST_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(20);
        let approval_timeout_secs = env::var("APPROVAL_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(60);

        // Respond to "Hey Nori" / "Nori" (plus common Whisper phonetic variants)
        let wake_words_raw = env::var("WAKE_WORDS").unwrap_or_else(|_| {
            "hey nori,hi nori,ok nori,okay nori,yo nori,hello nori,\
             hey nory,hey norie,hey norrie,hey nouri,hey nora,hey nari,hey nuri,\
             hey lori,hey laurie,hey rory,hey dory,hey tori,hey mori,hey marie,hey cory,\
             nori,nory,norie,norrie,nouri"
                .to_string()
        });
        let wake_words: Vec<String> = wake_words_raw
            .split(',')
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect();

        let mut builtin_overrides: HashMap<String, bool> = HashMap::new();
        let mut mcp_servers: Vec<McpServerConfig> = Vec::new();
        let mut companion_voices: HashMap<String, String> = HashMap::new();

        // 1. Load multi-app integrations.json (or fall back to integrations.example.json so the
        //    watch Settings sheet displays ready-to-toggle presets out of the box).
        let integrations_file =
            env::var("INTEGRATIONS_FILE").unwrap_or_else(|_| "integrations.json".to_string());
        let memory_db_file =
            env::var("MEMORY_DB_FILE").unwrap_or_else(|_| "byrd_memory.db".to_string());
        let load_path = if Path::new(&integrations_file).exists() {
            Some(integrations_file.as_str())
        } else if Path::new("integrations.example.json").exists() {
            Some("integrations.example.json")
        } else {
            None
        };
        if let Some(path) = load_path {
            let raw = std::fs::read_to_string(path)
                .with_context(|| format!("Failed to read {path}"))?;
            let parsed: IntegrationsFile = serde_json::from_str(&raw)
                .with_context(|| format!("Invalid JSON in {path}"))?;
            builtin_overrides = parsed.builtins;
            mcp_servers.extend(parsed.mcp_servers);
            companion_voices = parsed.companion_voices;
        }

        // 2. Also merge optional MCP_SERVERS_JSON from .env (convenient for Docker/CI)
        let mcp_json = env::var("MCP_SERVERS_JSON").unwrap_or_else(|_| "[]".to_string());
        let env_servers: Vec<McpServerConfig> = serde_json::from_str(&mcp_json)
            .with_context(|| format!("Invalid MCP_SERVERS_JSON: {mcp_json}"))?;
        mcp_servers.extend(env_servers);

        Ok(Self {
            host,
            port,
            auth_token,
            provider,
            llm_base_url,
            llm_api_key,
            llm_model,
            stt_base_url,
            stt_api_key,
            stt_model,
            tts_base_url,
            tts_api_key,
            tts_model,
            tts_voice,
            tts_sample_rate,
            realtime_model,
            wake_word_required,
            request_timeout_secs,
            approval_timeout_secs,
            wake_words,
            integrations_file,
            memory_db_file,
            builtin_overrides,
            mcp_servers,
            companion_voices,
        })
    }
}

fn non_empty_env(key: &str) -> Option<String> {
    env::var(key).ok().filter(|v| !v.trim().is_empty())
}
