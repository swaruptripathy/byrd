use crate::agent::AgentContext;
use crate::config::McpServerConfig;
use crate::memory::{NewMemoryInput, UserProfile};
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse};
use axum::Json;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

#[derive(Clone)]
pub struct WebState {
    pub agent: Arc<AgentContext>,
    pub auth_token: Option<String>,
}

#[derive(Deserialize)]
pub struct TokenQuery {
    token: Option<String>,
}

#[derive(Deserialize)]
pub struct MemoryQuery {
    token: Option<String>,
    q: Option<String>,
    kind: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
}

#[derive(Deserialize)]
pub struct UpdateMemoryBody {
    content: String,
    kind: Option<String>,
    pinned: Option<bool>,
    expires_in_days: Option<i64>,
}

#[derive(Deserialize)]
pub struct ToggleBody {
    enabled: bool,
}

#[derive(Deserialize)]
pub struct PinBody {
    pinned: bool,
}

#[derive(Deserialize)]
pub struct VoiceBody {
    companion: String,
    voice: String,
}

fn check_auth_raw(
    auth_token: &Option<String>,
    headers: &HeaderMap,
    query_token: Option<&str>,
) -> Result<(), (StatusCode, Json<serde_json::Value>)> {
    let Some(expected) = auth_token else {
        return Ok(());
    };
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim);
    let provided = bearer.or(query_token);
    if provided == Some(expected.as_str()) {
        Ok(())
    } else {
        Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "Unauthorized. Enter your Byrd AUTH_TOKEN." })),
        ))
    }
}

pub async fn setup_page() -> impl IntoResponse {
    Html(SETUP_HTML)
}

pub async fn logo_svg() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "image/svg+xml; charset=utf-8")],
        include_str!("../../assets/byrd-logo.svg"),
    )
}

pub async fn api_list_integrations(
    headers: HeaderMap,
    Query(query): Query<TokenQuery>,
    State(state): State<WebState>,
) -> impl IntoResponse {
    if let Err(resp) = check_auth_raw(&state.auth_token, &headers, query.token.as_deref()) {
        return resp.into_response();
    }
    Json(state.agent.tools.full_snapshot().await).into_response()
}

pub async fn api_toggle_integration(
    Path(id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<TokenQuery>,
    State(state): State<WebState>,
    Json(body): Json<ToggleBody>,
) -> impl IntoResponse {
    if let Err(resp) = check_auth_raw(&state.auth_token, &headers, query.token.as_deref()) {
        return resp.into_response();
    }
    match state.agent.tools.set_integration(&id, body.enabled).await {
        Ok(_) => Json(state.agent.tools.full_snapshot().await).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub async fn api_upsert_mcp(
    headers: HeaderMap,
    Query(query): Query<TokenQuery>,
    State(state): State<WebState>,
    Json(cfg): Json<McpServerConfig>,
) -> impl IntoResponse {
    if let Err(resp) = check_auth_raw(&state.auth_token, &headers, query.token.as_deref()) {
        return resp.into_response();
    }
    match state.agent.tools.upsert_mcp_server(cfg).await {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub async fn api_delete_mcp(
    Path(name): Path<String>,
    headers: HeaderMap,
    Query(query): Query<TokenQuery>,
    State(state): State<WebState>,
) -> impl IntoResponse {
    if let Err(resp) = check_auth_raw(&state.auth_token, &headers, query.token.as_deref()) {
        return resp.into_response();
    }
    match state.agent.tools.delete_mcp_server(&name).await {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub async fn api_set_voice(
    headers: HeaderMap,
    Query(query): Query<TokenQuery>,
    State(state): State<WebState>,
    Json(body): Json<VoiceBody>,
) -> impl IntoResponse {
    if let Err(resp) = check_auth_raw(&state.auth_token, &headers, query.token.as_deref()) {
        return resp.into_response();
    }
    match state
        .agent
        .tools
        .set_companion_voice(&body.companion, &body.voice)
        .await
    {
        Ok(voices) => Json(json!({ "companion_voices": voices })).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

// ── Authenticated Companion Memory REST API ──

pub async fn api_get_memory(
    headers: HeaderMap,
    Query(query): Query<MemoryQuery>,
    State(state): State<WebState>,
) -> impl IntoResponse {
    if let Err(resp) = check_auth_raw(&state.auth_token, &headers, query.token.as_deref()) {
        return resp.into_response();
    }
    let limit = query.limit.unwrap_or(25);
    let offset = query.offset.unwrap_or(0);
    match state
        .agent
        .memory
        .snapshot(query.q.as_deref(), query.kind.as_deref(), limit, offset)
    {
        Ok(snap) => Json(snap).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub async fn api_update_profile(
    headers: HeaderMap,
    Query(query): Query<TokenQuery>,
    State(state): State<WebState>,
    Json(profile): Json<UserProfile>,
) -> impl IntoResponse {
    if let Err(resp) = check_auth_raw(&state.auth_token, &headers, query.token.as_deref()) {
        return resp.into_response();
    }
    match state.agent.memory.update_profile(profile) {
        Ok(_) => match state.agent.memory.snapshot(None, None, 25, 0) {
            Ok(snap) => Json(snap).into_response(),
            Err(err) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response(),
        },
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub async fn api_add_memory(
    headers: HeaderMap,
    Query(query): Query<TokenQuery>,
    State(state): State<WebState>,
    Json(input): Json<NewMemoryInput>,
) -> impl IntoResponse {
    if let Err(resp) = check_auth_raw(&state.auth_token, &headers, query.token.as_deref()) {
        return resp.into_response();
    }
    match state.agent.memory.remember(input) {
        Ok(_) => match state.agent.memory.snapshot(None, None, 25, 0) {
            Ok(snap) => Json(snap).into_response(),
            Err(err) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response(),
        },
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub async fn api_update_memory(
    Path(id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<TokenQuery>,
    State(state): State<WebState>,
    Json(body): Json<UpdateMemoryBody>,
) -> impl IntoResponse {
    if let Err(resp) = check_auth_raw(&state.auth_token, &headers, query.token.as_deref()) {
        return resp.into_response();
    }
    match state.agent.memory.update_memory(
        &id,
        &body.content,
        body.kind.as_deref(),
        body.pinned,
        body.expires_in_days,
    ) {
        Ok(_) => match state.agent.memory.snapshot(None, None, 25, 0) {
            Ok(snap) => Json(snap).into_response(),
            Err(err) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response(),
        },
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub async fn api_delete_memory(
    Path(id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<TokenQuery>,
    State(state): State<WebState>,
) -> impl IntoResponse {
    if let Err(resp) = check_auth_raw(&state.auth_token, &headers, query.token.as_deref()) {
        return resp.into_response();
    }
    match state.agent.memory.forget(&id) {
        Ok(_) => match state.agent.memory.snapshot(None, None, 25, 0) {
            Ok(snap) => Json(snap).into_response(),
            Err(err) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response(),
        },
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub async fn api_pin_memory(
    Path(id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<TokenQuery>,
    State(state): State<WebState>,
    Json(body): Json<PinBody>,
) -> impl IntoResponse {
    if let Err(resp) = check_auth_raw(&state.auth_token, &headers, query.token.as_deref()) {
        return resp.into_response();
    }
    match state.agent.memory.set_pinned(&id, body.pinned) {
        Ok(_) => match state.agent.memory.snapshot(None, None, 25, 0) {
            Ok(snap) => Json(snap).into_response(),
            Err(err) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response(),
        },
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub async fn api_delete_note(
    Path(id): Path<i64>,
    headers: HeaderMap,
    Query(query): Query<TokenQuery>,
    State(state): State<WebState>,
) -> impl IntoResponse {
    if let Err(resp) = check_auth_raw(&state.auth_token, &headers, query.token.as_deref()) {
        return resp.into_response();
    }
    match state.agent.memory.delete_note(id) {
        Ok(_) => match state.agent.memory.snapshot(None, None, 25, 0) {
            Ok(snap) => Json(snap).into_response(),
            Err(err) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": err.to_string() })),
            )
                .into_response(),
        },
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

const SETUP_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1,maximum-scale=1" />
<link rel="icon" type="image/svg+xml" href="/logo.svg" />
<title>Byrd — Companion Hub</title>
<style>
  :root {
    --bg: #050810; --card: #0e1629; --card2: #111c33; --border: #1e2d4a; --input: #070b14;
    --text: #f8fafc; --muted: #94a3b8; --accent: #0ea5e9; --ok: #34d399;
    --warn: #fbbf24; --err: #f87171;
  }
  * { box-sizing: border-box; }
  body {
    margin: 0; font-family: -apple-system, BlinkMacSystemFont, "SF Pro Text", system-ui, sans-serif;
    background: radial-gradient(circle at top right, #0c1f3a 0%, var(--bg) 52%);
    color: var(--text); line-height: 1.45; min-height: 100vh;
  }
  .wrap { max-width: 560px; margin: 0 auto; padding: 20px 16px 72px; }
  header { display: flex; align-items: center; justify-content: space-between; margin-bottom: 6px; }
  .brand { display: flex; align-items: center; gap: 10px; }
  .brand img { width: 32px; height: 32px; border-radius: 9px; border: 1px solid var(--border); }
  h1 { margin: 0; font-size: 21px; letter-spacing: 0.16em; font-weight: 800; }
  .lead { font-size: 13px; color: var(--muted); margin: 0 0 14px; }
  .pill { font-size: 11px; font-weight: 700; padding: 4px 10px; border-radius: 999px; background: #0b1628; border: 1px solid var(--border); color: var(--ok); }
  .tabs { display: flex; gap: 6px; background: #0a1222; border: 1px solid var(--border); border-radius: 14px; padding: 4px; margin-bottom: 16px; }
  .tabs button { flex: 1; background: transparent; color: var(--muted); padding: 9px 12px; border-radius: 10px; font-size: 13px; }
  .tabs button.active { background: #142744; color: #fff; }
  .sec { font-size: 11px; font-weight: 700; letter-spacing: 0.1em; color: var(--muted); margin: 20px 0 8px 4px; text-transform: uppercase; }
  .card { background: var(--card); border: 1px solid var(--border); border-radius: 18px; padding: 14px 15px; margin-bottom: 10px; }
  .row { display: flex; align-items: center; justify-content: space-between; gap: 12px; }
  .left { display: flex; align-items: center; gap: 12px; min-width: 0; }
  .ico {
    width: 38px; height: 38px; border-radius: 12px; background: var(--card2); border: 1px solid var(--border);
    display: flex; align-items: center; justify-content: center; font-size: 18px; flex-shrink: 0;
  }
  .title { font-weight: 650; font-size: 15px; }
  .sub { font-size: 12px; color: var(--muted); margin-top: 1px; word-break: break-word; }
  .sub.ok { color: var(--ok); } .sub.err { color: var(--err); } .sub.warn { color: var(--warn); }
  .badge { display: inline-block; font-size: 10px; font-weight: 700; text-transform: uppercase; letter-spacing: 0.06em; padding: 2px 7px; border-radius: 999px; background: #132544; color: #7dd3fc; margin-right: 6px; }
  .badge.pin { background: #14532d; color: #86efac; }
  button {
    border: 0; border-radius: 999px; padding: 10px 16px; font-size: 13px; font-weight: 650;
    cursor: pointer; background: var(--accent); color: #fff;
  }
  button.sec-btn { background: #1e293b; color: #cbd5e1; padding: 6px 11px; font-size: 12px; }
  button.del-btn { background: #3f1d2e; color: #fca5a5; padding: 6px 11px; font-size: 12px; }
  button:disabled { opacity: 0.5; cursor: wait; }
  input, select, textarea {
    width: 100%; background: var(--input); color: var(--text); border: 1px solid #263652;
    border-radius: 12px; padding: 10px 12px; font-size: 14px; margin: 4px 0 12px; font-family: inherit;
  }
  textarea { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; min-height: 64px; font-size: 12.5px; }
  label { display: block; font-size: 11px; font-weight: 700; color: var(--muted); letter-spacing: 0.06em; text-transform: uppercase; }
  .grid2 { display: grid; grid-template-columns: 1fr 1fr; gap: 10px; }
  .chips { display: flex; flex-wrap: wrap; gap: 6px; margin-bottom: 12px; }
  .chips button { padding: 6px 11px; font-size: 12px; background: #132544; color: #7dd3fc; border: 1px solid #1e3a66; }
  .chips button.active { background: #0ea5e9; color: #fff; border-color: #0ea5e9; }
  .switch { position: relative; display: inline-block; width: 48px; height: 28px; flex-shrink: 0; }
  .switch input { opacity: 0; width: 0; height: 0; margin: 0; }
  .slider { position: absolute; cursor: pointer; inset: 0; background: #334155; border-radius: 999px; transition: .2s; }
  .slider:before { content: ""; position: absolute; height: 22px; width: 22px; left: 3px; bottom: 3px; background: white; border-radius: 50%; transition: .2s; }
  .switch input:checked + .slider { background: #0ea5e9; }
  .switch input:checked + .slider:before { transform: translateX(20px); }
  .actions { display: flex; gap: 8px; margin-top: 8px; flex-wrap: wrap; align-items: center; }
  .banner { padding: 11px 14px; border-radius: 14px; margin-bottom: 14px; font-size: 13px; display: none; }
  .banner.err { display: block; background: #3f1d2e; color: #fecaca; border: 1px solid #7f1d1d; }
  .banner.ok { display: block; background: #064e3b; color: #a7f3d0; border: 1px solid #065f46; }
  .hint { font-size: 12px; color: var(--muted); background: #091020; border: 1px solid #17233b; border-radius: 12px; padding: 10px 12px; margin-top: 10px; }
  .hint a { color: #38bdf8; text-decoration: none; font-weight: 600; }
  details { margin-top: 22px; }
  summary { cursor: pointer; font-size: 12px; font-weight: 700; letter-spacing: 0.08em; text-transform: uppercase; color: var(--muted); padding: 10px 4px; list-style: none; }
  summary::-webkit-details-marker { display: none; }
</style>
</head>
<body>
<div class="wrap">
  <header>
    <div class="brand">
      <img src="/logo.svg" alt="Byrd" />
      <h1>BYRD</h1>
    </div>
    <span class="pill" id="connPill">● LIVE SYNC</span>
  </header>
  <p class="lead">Everything you change here syncs instantly to Nori &amp; Pip on your watch.</p>

  <div id="banner" class="banner"></div>

  <div id="authCard" class="card" style="display:none">
    <div class="title" style="margin-bottom:8px">Unlock Byrd Hub</div>
    <label>AUTH_TOKEN</label>
    <input id="authInput" type="password" placeholder="Paste AUTH_TOKEN from server/.env" />
    <button onclick="saveAuth()">Unlock</button>
  </div>

  <div id="mainContent" style="display:none">
    <div class="tabs">
      <button id="tabBtnConn" class="active" onclick="switchTab('conn')">🔌 Connectors</button>
      <button id="tabBtnMem" onclick="switchTab('mem')">🧠 Memory</button>
    </div>

    <!-- TAB 1: CONNECTORS -->
    <div id="tabConn">
      <div class="sec">🎙️ Flock Voices</div>
      <div class="card">
        <div class="grid2">
          <div>
            <label>Nori (Songbird)</label>
            <select id="voiceNori" onchange="saveVoice('nori', this.value)" style="margin-bottom:4px">
              <optgroup label="Female Voices">
                <option value="shimmer">Shimmer · Warm</option>
                <option value="coral">Coral · Bright</option>
                <option value="sage">Sage · Calm</option>
                <option value="marin">Marin · Natural</option>
                <option value="alloy">Alloy · Neutral</option>
              </optgroup>
              <optgroup label="Male Voices">
                <option value="ash">Ash · Crisp Male</option>
                <option value="verse">Verse · Lively Male</option>
                <option value="echo">Echo · Smooth Male</option>
                <option value="cedar">Cedar · Deep Male</option>
                <option value="ballad">Ballad · Warm Male</option>
              </optgroup>
            </select>
          </div>
          <div>
            <label>Pip (Kingfisher)</label>
            <select id="voicePip" onchange="saveVoice('pip', this.value)" style="margin-bottom:4px">
              <optgroup label="Male Voices">
                <option value="ash">Ash · Crisp Male</option>
                <option value="verse">Verse · Lively Male</option>
                <option value="echo">Echo · Smooth Male</option>
                <option value="cedar">Cedar · Deep Male</option>
                <option value="ballad">Ballad · Warm Male</option>
              </optgroup>
              <optgroup label="Female Voices">
                <option value="shimmer">Shimmer · Warm</option>
                <option value="coral">Coral · Bright</option>
                <option value="sage">Sage · Calm</option>
                <option value="marin">Marin · Natural</option>
                <option value="alloy">Alloy · Neutral</option>
              </optgroup>
            </select>
          </div>
        </div>
        <div class="sub" style="margin-top:6px">Swipe left/right on your watch after changing a voice to hear it immediately.</div>
      </div>

      <div class="sec">Instant · Zero Setup</div>
      <div id="builtinsList"></div>

      <div id="macSection" style="display:none">
        <div class="sec">Host Mac Apps · 1-Tap Zero Login</div>
        <div id="macList"></div>
        <div class="hint">
          Your Byrd server is running on your Mac, so these connect directly to the Mail, Calendar, Reminders &amp; Notes apps signed into your Mac (which sync with your phone).
          The first time Nori checks an app, macOS will ask you to click <b>Allow</b> once on your Mac.
        </div>
      </div>

      <div class="sec">Cloud Apps · Paste 1 MCP Link</div>
      <div id="cloudList"></div>

      <div class="card">
        <div class="title" style="margin-bottom:4px">Connect Any Cloud App</div>
        <div class="sub" style="margin-bottom:10px">No coding, no OAuth JSON — paste a Remote MCP link from Zapier, Notion, Linear, or Pipedream.</div>
        <div class="chips">
          <button type="button" onclick="cloudPreset('zapier')">⚡ Zapier (Gmail + Cal + 8k apps)</button>
          <button type="button" onclick="cloudPreset('notion')">📓 Notion</button>
          <button type="button" onclick="cloudPreset('linear')">📐 Linear</button>
          <button type="button" onclick="cloudPreset('composio')">🧩 Composio / Rube</button>
        </div>
        <label>App Name</label>
        <input id="cName" placeholder="e.g. zapier, gmail, notion" />
        <label>Remote MCP URL</label>
        <input id="cUrl" type="url" placeholder="https://mcp.zapier.com/api/mcp/s/..." />
        <label>Bearer Token / API Key (optional)</label>
        <input id="cToken" type="password" placeholder="Leave blank if token is inside the URL" />
        <div class="actions">
          <button id="connectCloudBtn" onclick="saveCloudMcp()">Connect Cloud App</button>
        </div>
        <div class="hint" id="cloudHint">
          <b>Fastest way to get Gmail + Google Calendar + Slack in 1 link:</b>
          Open <a href="https://mcp.zapier.com" target="_blank" rel="noreferrer">mcp.zapier.com</a>, sign in with Google, pick Gmail &amp; Calendar, copy your MCP URL, and paste it above.
        </div>
      </div>

      <details id="advancedBox">
        <summary>▸ Advanced · Local MCP Servers (npx / uvx / Scripts)</summary>
        <div id="localList" style="margin-top:8px"></div>
        <div class="card">
          <div class="chips">
            <button type="button" onclick="localPreset('filesystem')">+ Filesystem</button>
            <button type="button" onclick="localPreset('playwright')">+ Browser</button>
            <button type="button" onclick="localPreset('github')">+ GitHub</button>
          </div>
          <label>App Name</label>
          <input id="fName" placeholder="e.g. filesystem, github" />
          <label>Command</label>
          <input id="fCmd" value="npx" placeholder="npx, uvx, node, python3..." />
          <label>Arguments (one per line)</label>
          <textarea id="fArgs" placeholder="-y&#10;@modelcontextprotocol/server-filesystem&#10;/Users/you/Documents"></textarea>
          <label>Environment Variables (KEY=VALUE, one per line)</label>
          <textarea id="fEnv" placeholder="GITHUB_PERSONAL_ACCESS_TOKEN=ghp_..."></textarea>
          <label>Watch Approval Safety Policy</label>
          <select id="fRisk">
            <option value="auto" selected>Auto (Reads auto-run · Send/Delete asks watch)</option>
            <option value="medium">Always Ask on Watch</option>
            <option value="high">High Risk (Always Ask)</option>
            <option value="read_only">Auto-Run Everything</option>
          </select>
          <div class="actions">
            <button id="saveLocalBtn" onclick="saveLocalMcp(true)">Save &amp; Connect</button>
            <button class="sec-btn" onclick="saveLocalMcp(false)">Save Off</button>
          </div>
        </div>
      </details>
    </div>

    <!-- TAB 2: COMPANION MEMORY -->
    <div id="tabMem" style="display:none">
      <div class="sec">Core Identity Card (~250 Token Budget · Always Loaded)</div>
      <div class="card">
        <div class="grid2">
          <div>
            <label>Your Name</label>
            <input id="pName" placeholder="e.g. Alex" />
          </div>
          <div>
            <label>Home City</label>
            <input id="pCity" placeholder="e.g. Bangalore" />
          </div>
        </div>
        <div class="grid2">
          <div>
            <label>Occupation / Focus</label>
            <input id="pOcc" placeholder="e.g. Founder / Engineer" />
          </div>
          <div>
            <label>Timezone</label>
            <input id="pTz" placeholder="e.g. Europe/Berlin" />
          </div>
        </div>
        <label>About Me (brief style/preferences)</label>
        <input id="pAbout" placeholder="e.g. Prefers crisp answers, building Byrd AI watch" />
        <button onclick="saveProfile()">Save Core Profile</button>
      </div>

      <div class="sec">Add Memory to SQLite Vault</div>
      <div class="card">
        <div class="grid2">
          <div>
            <label>Memory Type</label>
            <select id="mKind">
              <option value="identity">Identity (permanent)</option>
              <option value="preference">Preference (style/likes)</option>
              <option value="relationship">Relationship (family/friends)</option>
              <option value="working" selected>Working (current plans/trips)</option>
              <option value="episodic">Episodic (recent event)</option>
            </select>
          </div>
          <div>
            <label>Expires In Days (optional)</label>
            <input id="mExp" type="number" min="1" placeholder="Blank = permanent" />
          </div>
        </div>
        <label>Memory Fact</label>
        <input id="mContent" placeholder="e.g. Job interview with Stripe tomorrow at 2 PM" />
        <div class="actions">
          <button onclick="addMemory()">Save Memory</button>
          <label style="display:flex;align-items:center;gap:6px;margin:0;cursor:pointer;text-transform:none;font-size:12px">
            <input id="mPin" type="checkbox" style="width:auto;margin:0" /> Pin to Core Identity
          </label>
        </div>
      </div>

      <div class="sec">Memory Vault (<span id="memCount">0</span> active · FTS5 Search)</div>
      <input id="memSearch" placeholder="Search memories..." oninput="loadMemory()" />
      <div class="chips" id="kindFilters">
        <button class="active" onclick="setKindFilter('all', this)">All</button>
        <button onclick="setKindFilter('identity', this)">Identity</button>
        <button onclick="setKindFilter('preference', this)">Preference</button>
        <button onclick="setKindFilter('relationship', this)">Relationship</button>
        <button onclick="setKindFilter('working', this)">Working</button>
        <button onclick="setKindFilter('episodic', this)">Episodic</button>
      </div>
      <div id="memList"></div>
      <div id="memPager" style="display:none;text-align:center;margin:8px 0 14px">
        <button class="sec-btn" onclick="loadMoreMemories()">Load More Memories</button>
      </div>

      <div class="sec">Saved Voice Notes</div>
      <div id="notesList"></div>
    </div>
  </div>
</div>

<script>
let token = sessionStorage.getItem('byrd_token') || '';
const params = new URLSearchParams(location.search);
if (params.get('token')) {
  token = params.get('token');
  sessionStorage.setItem('byrd_token', token);
  history.replaceState({}, '', '/setup');
}

let activeKind = 'all';
let memLimit = 25;

const ICONS = {
  weather: '☀️', web_search: '🌐', notes: '🎙️',
  mac_calendar: '📅', mac_reminders: '✅', mac_mail: '✉️', mac_notes: '📝',
  zapier: '⚡', gmail: '✉️', google_calendar: '📅', notion: '📓',
  linear: '📐', filesystem: '📁', playwright: '🧭', github: '🐙'
};

function iconFor(id, isHttp) { return ICONS[id] || (isHttp ? '☁️' : '🔌'); }

function showBanner(msg, kind) {
  const b = document.getElementById('banner');
  b.className = 'banner ' + kind;
  b.textContent = msg;
  if (kind === 'ok') setTimeout(() => { b.className = 'banner'; }, 4000);
}

function headers() {
  const h = { 'Content-Type': 'application/json' };
  if (token) h['Authorization'] = 'Bearer ' + token;
  return h;
}

function switchTab(which) {
  document.getElementById('tabConn').style.display = which === 'conn' ? 'block' : 'none';
  document.getElementById('tabMem').style.display = which === 'mem' ? 'block' : 'none';
  document.getElementById('tabBtnConn').className = which === 'conn' ? 'active' : '';
  document.getElementById('tabBtnMem').className = which === 'mem' ? 'active' : '';
  if (which === 'mem') loadMemory();
}

function saveAuth() {
  token = document.getElementById('authInput').value.trim();
  sessionStorage.setItem('byrd_token', token);
  load();
}

async function load() {
  try {
    const r = await fetch('/api/integrations', { headers: headers() });
    if (r.status === 401) {
      document.getElementById('authCard').style.display = 'block';
      document.getElementById('mainContent').style.display = 'none';
      document.getElementById('connPill').textContent = '● LOCKED';
      return;
    }
    const data = await r.json();
    document.getElementById('authCard').style.display = 'none';
    document.getElementById('mainContent').style.display = 'block';
    document.getElementById('connPill').textContent = '● LIVE SYNC';
    render(data);
  } catch (e) {
    showBanner('Could not reach Byrd server: ' + e.message, 'err');
  }
}

function makeSimpleCard(item) {
  const card = document.createElement('div');
  card.className = 'card';
  card.innerHTML = `
    <div class="row">
      <div class="left">
        <div class="ico">${iconFor(item.id, false)}</div>
        <div style="min-width:0">
          <div class="title">${esc(item.name)}</div>
          <div class="sub ${item.connected ? 'ok' : ''}">${esc(item.detail)}</div>
        </div>
      </div>
      <label class="switch">
        <input type="checkbox" ${item.enabled ? 'checked' : ''}>
        <span class="slider"></span>
      </label>
    </div>`;
  const input = card.querySelector('input');
  input.addEventListener('change', () => toggle(item.id, input.checked, input));
  return card;
}

function makeMcpCard(m) {
  const isHttp = m.transport === 'http' || !!m.url;
  const statusClass = m.connected ? 'ok' : (m.error ? 'err' : (m.enabled ? 'warn' : ''));
  const statusText = m.connected
    ? `● Connected · ${m.tool_count} tools`
    : (m.error ? `✕ ${m.error}` : (m.enabled ? 'Connecting...' : 'Off'));
  const card = document.createElement('div');
  card.className = 'card';
  card.innerHTML = `
    <div class="row">
      <div class="left">
        <div class="ico">${iconFor(m.name, isHttp)}</div>
        <div style="min-width:0">
          <div class="title">${esc(m.display_name)}</div>
          <div class="sub ${statusClass}">${esc(statusText)}</div>
        </div>
      </div>
      <label class="switch">
        <input type="checkbox" ${m.enabled ? 'checked' : ''}>
        <span class="slider"></span>
      </label>
    </div>
    <div class="actions">
      <button class="sec-btn edit-btn">Edit</button>
      <button class="del-btn del-action">Remove</button>
    </div>`;
  const input = card.querySelector('input');
  input.addEventListener('change', () => toggle(m.name, input.checked, input));
  card.querySelector('.edit-btn').addEventListener('click', () => editMcp(m));
  card.querySelector('.del-action').addEventListener('click', () => deleteMcp(m.name));
  return card;
}

function render(data) {
  const voices = data.companion_voices || {};
  const vn = document.getElementById('voiceNori');
  const vp = document.getElementById('voicePip');
  if (vn && voices.nori) vn.value = voices.nori;
  if (vp && voices.pip) vp.value = voices.pip;

  const bEl = document.getElementById('builtinsList');
  bEl.innerHTML = '';
  for (const item of (data.builtins || [])) bEl.appendChild(makeSimpleCard(item));

  const macSec = document.getElementById('macSection');
  const macEl = document.getElementById('macList');
  macEl.innerHTML = '';
  if (data.is_macos && (data.mac_apps || []).length > 0) {
    macSec.style.display = 'block';
    for (const item of data.mac_apps) macEl.appendChild(makeSimpleCard(item));
  } else {
    macSec.style.display = 'none';
  }

  const cloudEl = document.getElementById('cloudList');
  const localEl = document.getElementById('localList');
  cloudEl.innerHTML = '';
  localEl.innerHTML = '';
  for (const m of (data.mcp_servers || [])) {
    if (m.transport === 'http' || m.url) cloudEl.appendChild(makeMcpCard(m));
    else localEl.appendChild(makeMcpCard(m));
  }
}

async function saveVoice(companion, voice) {
  try {
    const r = await fetch('/api/voices', {
      method: 'POST', headers: headers(), body: JSON.stringify({ companion, voice })
    });
    const data = await r.json();
    if (!r.ok) showBanner(data.error || 'Could not update voice', 'err');
    else {
      const label = companion.charAt(0).toUpperCase() + companion.slice(1);
      showBanner(`${label}'s voice saved (${voice}) — swipe watch to hear it right away!`, 'ok');
    }
  } catch (e) { showBanner('Request failed: ' + e.message, 'err'); }
}

async function toggle(id, enabled, inputEl) {
  inputEl.disabled = true;
  showBanner((enabled ? 'Enabling ' : 'Disabling ') + id + '...', 'ok');
  try {
    const r = await fetch('/api/integrations/' + encodeURIComponent(id) + '/toggle', {
      method: 'POST', headers: headers(), body: JSON.stringify({ enabled })
    });
    const data = await r.json();
    if (!r.ok) showBanner(data.error || 'Toggle failed', 'err');
    else {
      render(data);
      const mcp = (data.mcp_servers || []).find(m => m.name === id);
      if (enabled && mcp && !mcp.connected) showBanner('Could not connect ' + id + ': ' + (mcp.error || 'Check Mac terminal'), 'err');
      else showBanner((enabled ? 'Enabled ' : 'Disabled ') + id + ' — live on Nori!', 'ok');
    }
  } catch (e) { showBanner('Request failed: ' + e.message, 'err'); }
  finally { inputEl.disabled = false; }
}

function cloudPreset(kind) {
  const map = {
    zapier: { name: 'zapier', url: 'https://mcp.zapier.com/api/mcp/s/YOUR_SECRET/mcp', hint: '<b>Zapier MCP:</b> Go to <a href="https://mcp.zapier.com" target="_blank" rel="noreferrer">mcp.zapier.com</a> → enable Gmail, Google Calendar, Slack → paste your generated MCP URL above.' },
    notion: { name: 'notion', url: 'https://mcp.notion.com/mcp', hint: '<b>Notion MCP:</b> Paste your Notion MCP endpoint & Bearer token above.' },
    linear: { name: 'linear', url: 'https://mcp.linear.app/mcp', hint: '<b>Linear MCP:</b> Paste your Linear API key in Bearer Token above.' },
    composio: { name: 'composio', url: 'https://mcp.composio.dev/YOUR_SERVER_URL', hint: '<b>Composio / Rube:</b> Sign in with Google on Composio/Rube, copy your unified MCP URL, and paste it above.' }
  };
  const p = map[kind];
  if (!p) return;
  document.getElementById('cName').value = p.name;
  document.getElementById('cUrl').value = p.url;
  document.getElementById('cloudHint').innerHTML = p.hint;
  document.getElementById('cUrl').focus();
}

function editMcp(m) {
  if (m.transport === 'http' || m.url) {
    document.getElementById('cName').value = m.name;
    document.getElementById('cUrl').value = m.url || '';
    const auth = (m.headers || {})['Authorization'] || '';
    document.getElementById('cToken').value = auth.replace(/^Bearer\s+/i, '');
    document.getElementById('cName').scrollIntoView({ behavior: 'smooth' });
  } else {
    document.getElementById('advancedBox').open = true;
    document.getElementById('fName').value = m.name;
    document.getElementById('fCmd').value = m.command || 'npx';
    document.getElementById('fArgs').value = (m.args || []).join('\n');
    document.getElementById('fEnv').value = Object.entries(m.env || {}).map(([k,v]) => `${k}=${v}`).join('\n');
    document.getElementById('fRisk').value = m.risk || 'auto';
    document.getElementById('fName').scrollIntoView({ behavior: 'smooth' });
  }
}

function localPreset(kind) {
  const presets = {
    filesystem: { name: 'filesystem', command: 'npx', args: ['-y', '@modelcontextprotocol/server-filesystem', '/Users/you/Documents'], env: {}, risk: 'auto' },
    playwright: { name: 'playwright', command: 'npx', args: ['-y', '@playwright/mcp@latest', '--headless'], env: {}, risk: 'medium' },
    github: { name: 'github', command: 'npx', args: ['-y', '@modelcontextprotocol/server-github'], env: { GITHUB_PERSONAL_ACCESS_TOKEN: 'ghp_...' }, risk: 'auto' }
  };
  if (presets[kind]) editMcp(presets[kind]);
}

async function saveCloudMcp() {
  const btn = document.getElementById('connectCloudBtn');
  btn.disabled = true;
  const name = document.getElementById('cName').value.trim();
  const url = document.getElementById('cUrl').value.trim();
  const bearer = document.getElementById('cToken').value.trim();
  const hdrs = {};
  if (bearer) hdrs['Authorization'] = bearer.startsWith('Bearer ') ? bearer : ('Bearer ' + bearer);
  showBanner('Connecting ' + name + '...', 'ok');
  try {
    const r = await fetch('/api/integrations/upsert', {
      method: 'POST', headers: headers(),
      body: JSON.stringify({ name, enabled: true, transport: 'http', url, headers: hdrs, risk: 'auto' })
    });
    const data = await r.json();
    if (!r.ok) showBanner(data.error || 'Could not save', 'err');
    else {
      render(data);
      const clean = name.toLowerCase().replace(/[^a-z0-9_-]/g, '_');
      const mcp = (data.mcp_servers || []).find(m => m.name === clean);
      if (mcp && !mcp.connected) showBanner('Connection failed: ' + (mcp.error || 'Check URL/token'), 'err');
      else {
        document.getElementById('cName').value = '';
        document.getElementById('cUrl').value = '';
        document.getElementById('cToken').value = '';
        showBanner('Connected ' + name + ' — live on Nori right now!', 'ok');
      }
    }
  } catch (e) { showBanner('Request failed: ' + e.message, 'err'); }
  finally { btn.disabled = false; }
}

async function saveLocalMcp(enabled) {
  const btn = document.getElementById('saveLocalBtn');
  btn.disabled = true;
  const env = {};
  for (const line of document.getElementById('fEnv').value.split('\n')) {
    const idx = line.indexOf('=');
    if (idx > 0) env[line.slice(0, idx).trim()] = line.slice(idx + 1).trim();
  }
  const payload = {
    name: document.getElementById('fName').value.trim(),
    enabled, transport: 'stdio',
    command: document.getElementById('fCmd').value.trim(),
    args: document.getElementById('fArgs').value.split('\n').map(s => s.trim()).filter(Boolean),
    env, risk: document.getElementById('fRisk').value
  };
  try {
    const r = await fetch('/api/integrations/upsert', {
      method: 'POST', headers: headers(), body: JSON.stringify(payload)
    });
    const data = await r.json();
    if (!r.ok) showBanner(data.error || 'Save failed', 'err');
    else {
      render(data);
      const clean = payload.name.toLowerCase().replace(/[^a-z0-9_-]/g, '_');
      const mcp = (data.mcp_servers || []).find(m => m.name === clean);
      if (enabled && mcp && !mcp.connected) showBanner('Saved ' + payload.name + ', but connection failed: ' + (mcp.error || 'Check Mac terminal'), 'err');
      else showBanner('Saved ' + payload.name + (enabled ? ' — live on Nori!' : ' (off)'), 'ok');
    }
  } catch (e) { showBanner('Save failed: ' + e.message, 'err'); }
  finally { btn.disabled = false; }
}

async function deleteMcp(name) {
  if (!confirm('Remove ' + name + '?')) return;
  const r = await fetch('/api/integrations/' + encodeURIComponent(name), { method: 'DELETE', headers: headers() });
  const data = await r.json();
  if (!r.ok) showBanner(data.error || 'Delete failed', 'err');
  else { render(data); showBanner('Removed ' + name, 'ok'); }
}

// ── Companion Memory UI ──

function setKindFilter(kind, btn) {
  activeKind = kind;
  memLimit = 25;
  document.querySelectorAll('#kindFilters button').forEach(b => b.className = '');
  btn.className = 'active';
  loadMemory();
}

function loadMoreMemories() {
  memLimit += 25;
  loadMemory();
}

async function loadMemory() {
  const q = document.getElementById('memSearch').value.trim();
  const qs = new URLSearchParams();
  if (q) qs.set('q', q);
  if (activeKind !== 'all') qs.set('kind', activeKind);
  qs.set('limit', String(memLimit));
  qs.set('offset', '0');
  try {
    const r = await fetch('/api/memory?' + qs.toString(), { headers: headers() });
    if (!r.ok) return;
    renderMemory(await r.json());
  } catch (e) { showBanner('Failed to load memory: ' + e.message, 'err'); }
}

function renderMemory(snap) {
  const p = snap.profile || {};
  if (document.activeElement.tagName !== 'INPUT') {
    document.getElementById('pName').value = p.name || '';
    document.getElementById('pCity').value = p.city || '';
    document.getElementById('pOcc').value = p.occupation || '';
    document.getElementById('pTz').value = p.timezone || '';
    document.getElementById('pAbout').value = p.about || '';
  }
  document.getElementById('memCount').textContent = snap.total_active || 0;

  const list = document.getElementById('memList');
  list.innerHTML = '';
  if (!snap.memories || snap.memories.length === 0) {
    list.innerHTML = '<div class="card"><div class="sub">No memories stored yet. Tell Nori something about yourself or add one above!</div></div>';
  } else {
    for (const m of snap.memories) {
      const card = document.createElement('div');
      card.className = 'card';
      const exp = m.expires_at ? (' · expires ' + m.expires_at.slice(0, 10)) : '';
      card.innerHTML = `
        <div>
          <span class="badge">${esc(m.kind)}</span>
          ${m.pinned ? '<span class="badge pin">PINNED</span>' : ''}
          <span class="sub" style="display:inline">${esc(m.source)}${esc(exp)}</span>
        </div>
        <div class="title" style="margin-top:6px;font-weight:500">${esc(m.content)}</div>
        <div class="actions">
          <button class="sec-btn edit-mem-btn">Edit</button>
          <button class="sec-btn pin-btn">${m.pinned ? 'Unpin' : 'Pin to Core'}</button>
          <button class="del-btn forget-btn">Forget</button>
        </div>`;
      card.querySelector('.edit-mem-btn').addEventListener('click', () => editMemory(m));
      card.querySelector('.pin-btn').addEventListener('click', () => pinMemory(m.id, !m.pinned));
      card.querySelector('.forget-btn').addEventListener('click', () => forgetMemory(m.id));
      list.appendChild(card);
    }
  }
  document.getElementById('memPager').style.display = snap.has_more ? 'block' : 'none';

  const nList = document.getElementById('notesList');
  nList.innerHTML = '';
  if (!snap.notes || snap.notes.length === 0) {
    nList.innerHTML = '<div class="card"><div class="sub">No voice notes yet.</div></div>';
  } else {
    for (const n of snap.notes) {
      const card = document.createElement('div');
      card.className = 'card';
      card.innerHTML = `
        <div class="row">
          <div>
            <div class="title" style="font-weight:500">${esc(n.content)}</div>
            <div class="sub">${esc((n.created_at || '').slice(0, 10))}</div>
          </div>
          <button class="del-btn del-note">Delete</button>
        </div>`;
      card.querySelector('.del-note').addEventListener('click', () => deleteNote(n.id));
      nList.appendChild(card);
    }
  }
}

async function saveProfile() {
  const payload = {
    name: document.getElementById('pName').value.trim(),
    city: document.getElementById('pCity').value.trim(),
    occupation: document.getElementById('pOcc').value.trim(),
    timezone: document.getElementById('pTz').value.trim(),
    about: document.getElementById('pAbout').value.trim()
  };
  const r = await fetch('/api/memory/profile', { method: 'POST', headers: headers(), body: JSON.stringify(payload) });
  const data = await r.json();
  if (!r.ok) showBanner(data.error || 'Could not save profile', 'err');
  else { renderMemory(data); showBanner('Core profile saved & live-synced to Nori!', 'ok'); }
}

async function addMemory() {
  const content = document.getElementById('mContent').value.trim();
  if (!content) return showBanner('Enter a memory fact first', 'err');
  const expVal = parseInt(document.getElementById('mExp').value, 10);
  const payload = {
    kind: document.getElementById('mKind').value,
    content,
    pinned: document.getElementById('mPin').checked,
    expires_in_days: Number.isFinite(expVal) && expVal > 0 ? expVal : null,
    importance: document.getElementById('mPin').checked ? 5 : 3
  };
  const r = await fetch('/api/memory/item', { method: 'POST', headers: headers(), body: JSON.stringify(payload) });
  const data = await r.json();
  if (!r.ok) showBanner(data.error || 'Failed to save memory', 'err');
  else {
    document.getElementById('mContent').value = '';
    document.getElementById('mExp').value = '';
    document.getElementById('mPin').checked = false;
    renderMemory(data);
    showBanner('Memory saved & live-synced to Nori!', 'ok');
  }
}

async function editMemory(m) {
  const next = prompt('Edit memory (' + m.kind + '):', m.content);
  if (next === null) return;
  const trimmed = next.trim();
  if (!trimmed || trimmed === m.content) return;
  const r = await fetch('/api/memory/item/' + encodeURIComponent(m.id), {
    method: 'PUT',
    headers: headers(),
    body: JSON.stringify({ content: trimmed, kind: m.kind, pinned: m.pinned })
  });
  const data = await r.json();
  if (!r.ok) showBanner(data.error || 'Could not update memory', 'err');
  else { renderMemory(data); showBanner('Memory updated & versioned!', 'ok'); }
}

async function pinMemory(id, pinned) {
  const r = await fetch('/api/memory/item/' + encodeURIComponent(id) + '/pin', {
    method: 'POST', headers: headers(), body: JSON.stringify({ pinned })
  });
  const data = await r.json();
  if (!r.ok) showBanner(data.error || 'Failed to update pin', 'err');
  else { renderMemory(data); showBanner(pinned ? 'Pinned to Core Identity' : 'Unpinned from Core', 'ok'); }
}

async function forgetMemory(id) {
  if (!confirm('Permanently forget this memory?')) return;
  const r = await fetch('/api/memory/item/' + encodeURIComponent(id), { method: 'DELETE', headers: headers() });
  const data = await r.json();
  if (!r.ok) showBanner(data.error || 'Failed to forget', 'err');
  else { renderMemory(data); showBanner('Forgotten & wiped from live watch context!', 'ok'); }
}

async function deleteNote(id) {
  const r = await fetch('/api/memory/notes/' + id, { method: 'DELETE', headers: headers() });
  const data = await r.json();
  if (r.ok) renderMemory(data);
}

function esc(s) {
  return String(s ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
}

load();
</script>
</body>
</html>
"##;
