mod agent;
mod config;
mod memory;
mod protocol;
mod providers;
mod qr;
mod realtime;
mod session;
mod web;

use crate::agent::tools::ToolRegistry;
use crate::agent::AgentContext;
use crate::config::{Config, ProviderKind};
use crate::memory::MemoryStore;
use crate::providers::mock::MockProvider;
use crate::providers::openai_compat::OpenAiCompatProvider;
use crate::providers::VoiceAgentProvider;
use anyhow::{anyhow, Result};
use axum::extract::{Query, State, WebSocketUpgrade};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tracing::{info, warn};

#[derive(Clone)]
struct RealtimeConfig {
    api_key: String,
    model: String,
    voice: String,
    wake_word_required: bool,
}

#[derive(Clone)]
struct AppState {
    agent: Arc<AgentContext>,
    auth_token: Option<String>,
    realtime: Option<RealtimeConfig>,
}

#[derive(Deserialize)]
struct WsQuery {
    token: Option<String>,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "wrist_agent_server=info".into()),
        )
        .init();

    let cfg = Config::from_env()?;

    let is_mock = cfg.provider == ProviderKind::Mock;
    let (provider, provider_name, realtime_cfg): (
        Arc<dyn VoiceAgentProvider>,
        String,
        Option<RealtimeConfig>,
    ) = match cfg.provider {
        ProviderKind::Mock => (Arc::new(MockProvider), "mock".to_string(), None),
        ProviderKind::OpenAiCompat => (
            Arc::new(OpenAiCompatProvider::new(cfg.clone())?),
            format!("openai_compat ({})", cfg.llm_base_url),
            None,
        ),
        ProviderKind::OpenAiRealtime => {
            if cfg.llm_api_key.trim().is_empty() {
                return Err(anyhow!(
                    "LLM_API_KEY must be set in .env when PROVIDER=openai_realtime"
                ));
            }
            (
                Arc::new(MockProvider),
                format!("openai_realtime ({})", cfg.realtime_model),
                Some(RealtimeConfig {
                    api_key: cfg.llm_api_key.clone(),
                    model: cfg.realtime_model.clone(),
                    voice: cfg.tts_voice.clone(),
                    wake_word_required: cfg.wake_word_required,
                }),
            )
        }
    };

    if cfg.auth_token.is_none() {
        warn!(
            "AUTH_TOKEN is not set! Any device on your network can connect to /ws. \
             Set AUTH_TOKEN in .env before using real API keys or MCP servers."
        );
    }

    let memory = Arc::new(MemoryStore::open(&cfg.memory_db_file)?);
    info!(db = %cfg.memory_db_file, "opened SQLite FTS5 memory store");

    let tools = Arc::new(
        ToolRegistry::new_with_builtins(
            cfg.mcp_servers.clone(),
            cfg.builtin_overrides.clone(),
            cfg.companion_voices.clone(),
            Some(cfg.integrations_file.clone()),
            memory.clone(),
            is_mock,
        )
        .await,
    );

    let agent = Arc::new(AgentContext {
        provider,
        tools,
        memory,
        approval_timeout: Duration::from_secs(cfg.approval_timeout_secs),
        wake_words: cfg.wake_words.clone(),
        cached_wake_audio: tokio::sync::Mutex::new(None),
    });

    let state = AppState {
        agent: agent.clone(),
        auth_token: cfg.auth_token.clone(),
        realtime: realtime_cfg,
    };

    let web_state = web::WebState {
        agent: agent.clone(),
        auth_token: cfg.auth_token.clone(),
    };

    let web_routes = Router::new()
        .route("/", get(web::setup_page))
        .route("/setup", get(web::setup_page))
        .route("/logo.svg", get(web::logo_svg))
        .route("/api/integrations", get(web::api_list_integrations))
        .route("/api/integrations/upsert", post(web::api_upsert_mcp))
        .route(
            "/api/integrations/:id/toggle",
            post(web::api_toggle_integration),
        )
        .route("/api/integrations/:name", delete(web::api_delete_mcp))
        .route("/api/voices", post(web::api_set_voice))
        .route("/api/memory", get(web::api_get_memory))
        .route("/api/memory/profile", post(web::api_update_profile))
        .route("/api/memory/item", post(web::api_add_memory))
        .route("/api/memory/item/:id", put(web::api_update_memory))
        .route("/api/memory/item/:id", delete(web::api_delete_memory))
        .route("/api/memory/item/:id/pin", post(web::api_pin_memory))
        .route("/api/memory/notes/:id", delete(web::api_delete_note))
        .with_state(web_state);

    let app = Router::new()
        .route("/health", get(health))
        .route("/ws", get(ws_handler))
        .with_state(state)
        .merge(web_routes);

    let addr: SocketAddr = format!("{}:{}", cfg.host, cfg.port).parse()?;
    info!(
        addr = %addr,
        provider = %provider_name,
        wake_word_required = cfg.wake_word_required,
        auth_enabled = cfg.auth_token.is_some(),
        "byrd server listening — watch: ws://<host-ip>:{0}/ws · setup UI: http://<host-ip>:{0}/setup",
        cfg.port
    );

    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

async fn health() -> impl IntoResponse {
    Json(json!({ "status": "ok" }))
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    headers: HeaderMap,
    Query(query): Query<WsQuery>,
    State(state): State<AppState>,
) -> impl IntoResponse {
    if let Some(expected) = &state.auth_token {
        let bearer = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(str::trim);

        let provided = bearer.or(query.token.as_deref());
        if provided != Some(expected.as_str()) {
            warn!("rejected unauthorized WebSocket connection");
            return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
        }
    }

    if let Some(rt) = state.realtime {
        let auth_tok = state.auth_token.clone();
        ws.on_upgrade(move |socket| {
            realtime::handle_realtime_socket(
                socket,
                state.agent,
                rt.api_key,
                rt.model,
                rt.voice,
                rt.wake_word_required,
                auth_tok,
            )
        })
    } else {
        let auth_tok = state.auth_token.clone();
        ws.on_upgrade(move |socket| session::handle_watch_socket(socket, state.agent, auth_tok))
    }
}
