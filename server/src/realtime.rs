use crate::agent::tools::RiskLevel;
use crate::agent::{
    companion_spec, extract_wake_command, AgentContext, ApprovalMap, OutboundFrame, WakeMatch,
};
use crate::memory::{MemoryChange, RELEVANT_RECALL_TOKEN_BUDGET};
use crate::protocol::{AgentState, ClientMessage, ServerMessage};
use anyhow::{anyhow, Context, Result};
use axum::extract::ws::{Message as AxumMessage, WebSocket};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use rustls_pki_types::ServerName;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, Mutex};
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message as TungMessage;
use tracing::{debug, info, warn};
use uuid::Uuid;

const REALTIME_HOST: &str = "api.openai.com";
const REALTIME_SAMPLE_RATE: u32 = 24_000;
const FOLLOWUP_WINDOW_SECS: u64 = 15;

const SHARED_REALTIME_BEHAVIOR: &str = "\
Keep spoken replies punchy, natural, and concise (1-3 short sentences) unless asked for more detail. \
Only end your reply with a question when genuinely continuing a conversation or needing clarification. \
Use your memory naturally: save meaningful personal facts, preferences, relationships, or upcoming plans via remember_memory \
(use kind='working' with expires_in_days for temporary trips or short-term events so permanent identity like home city is never overwritten). \
Use recall_memory when looking up older details, update_memory when a fact changes, and forget_memory whenever asked to forget something. \
Bring up recent/active context warmly when appropriate (like asking how a big meeting or interview went), without being robotic. \
When the user says bye, bye bye, goodbye, goodnight, go to sleep, turn off, or stop listening, ALWAYS call the go_to_sleep tool and say a brief warm 2-3 word farewell like 'Bye bye!'.";

/// Resamples 16 kHz 16-bit signed LE mono PCM to 24 kHz 16-bit signed LE mono PCM (exact 3:2 linear interpolation).
pub fn resample_16k_to_24k(pcm_16k: &[u8]) -> Vec<u8> {
    let in_samples = pcm_16k.len() / 2;
    if in_samples == 0 {
        return Vec::new();
    }
    let sample_at = |idx: usize| -> f32 {
        let clamped = idx.min(in_samples - 1);
        let lo = pcm_16k[clamped * 2];
        let hi = pcm_16k[clamped * 2 + 1];
        i16::from_le_bytes([lo, hi]) as f32
    };

    let out_samples = (in_samples * 3) / 2;
    let mut out = Vec::with_capacity(out_samples * 2);
    for i in 0..out_samples {
        let pos = (i as f32) * (2.0 / 3.0);
        let idx = pos.floor() as usize;
        let frac = pos - (idx as f32);
        let s0 = sample_at(idx);
        let s1 = sample_at(idx + 1);
        let interp = (s0 + (s1 - s0) * frac).round().clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        out.extend_from_slice(&interp.to_le_bytes());
    }
    out
}

async fn connect_openai_realtime(
    api_key: &str,
    model: &str,
) -> Result<tokio_tungstenite::WebSocketStream<tokio_rustls::client::TlsStream<TcpStream>>> {
    let url = format!("wss://{REALTIME_HOST}/v1/realtime?model={model}");
    let mut req = url.into_client_request()?;
    req.headers_mut().insert(
        "Authorization",
        HeaderValue::from_str(&format!("Bearer {api_key}"))?,
    );

    let tcp = tokio::time::timeout(
        Duration::from_secs(10),
        TcpStream::connect((REALTIME_HOST, 443)),
    )
    .await
    .map_err(|_| anyhow!("TCP connect to OpenAI Realtime timed out"))?
    .context("TCP connect to OpenAI Realtime failed")?;
    let _ = tcp.set_nodelay(true);

    let mut root_store = rustls::RootCertStore::empty();
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    #[allow(deprecated)]
    let crypto_provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls_cfg = rustls::ClientConfig::builder_with_provider(crypto_provider)
    .with_safe_default_protocol_versions()?
    .with_root_certificates(root_store)
    .with_no_client_auth();

    let connector = TlsConnector::from(Arc::new(tls_cfg));
    let domain = ServerName::try_from(REALTIME_HOST.to_string())?;
    let tls_stream = connector
        .connect(domain, tcp)
        .await
        .context("TLS handshake to OpenAI Realtime failed")?;

    let (ws_stream, _resp) = tokio_tungstenite::client_async(req, tls_stream)
        .await
        .context("WebSocket upgrade to OpenAI Realtime failed")?;

    Ok(ws_stream)
}

#[derive(Clone, Copy)]
enum PendingCommitMode {
    Immediate,
    WakeGated,
}

fn build_instructions(
    persona_line: &str,
    memory_prompt: &str,
    extra_recall: Option<&str>,
) -> String {
    let mut s = format!("{persona_line} {SHARED_REALTIME_BEHAVIOR}");
    if !memory_prompt.is_empty() {
        s.push_str("\n\n");
        s.push_str(memory_prompt);
    }
    if let Some(recalled) = extra_recall {
        if !recalled.is_empty() {
            s.push_str("\n\nRELEVANT MEMORIES RECALLED FOR THIS TURN:\n");
            s.push_str(recalled);
        }
    }
    s
}

fn build_session_update(
    tools: Vec<crate::providers::ToolSpec>,
    voice_str: Option<&str>,
    persona_line: &str,
    memory_prompt: &str,
) -> String {
    let tool_defs: Vec<Value> = tools
        .into_iter()
        .map(|t| {
            json!({
                "type": "function",
                "name": t.name,
                "description": t.description,
                "parameters": t.parameters,
            })
        })
        .collect();

    let instructions = build_instructions(persona_line, memory_prompt, None);
    let mut output_audio = json!({
        "format": { "type": "audio/pcm", "rate": REALTIME_SAMPLE_RATE }
    });
    if let Some(v) = voice_str {
        output_audio["voice"] = json!(v);
    }

    json!({
        "type": "session.update",
        "session": {
            "type": "realtime",
            "output_modalities": ["audio"],
            "instructions": instructions,
            "audio": {
                "input": {
                    "format": { "type": "audio/pcm", "rate": REALTIME_SAMPLE_RATE },
                    "transcription": {
                        "model": "gpt-4o-mini-transcribe"
                    },
                    "turn_detection": Value::Null
                },
                "output": output_audio
            },
            "tools": tool_defs,
            "tool_choice": "auto"
        }
    })
    .to_string()
}

/// Handles a full Byrd watch session backed directly by OpenAI's Realtime speech-to-speech WebSocket.
pub async fn handle_realtime_socket(
    watch_socket: WebSocket,
    ctx: Arc<AgentContext>,
    api_key: String,
    model: String,
    voice: String,
    wake_word_required: bool,
    auth_token: Option<String>,
) {
    let (mut watch_tx, mut watch_rx) = watch_socket.split();
    let (out_tx, mut out_rx) = mpsc::channel::<OutboundFrame>(256);
    let active_generation = Arc::new(AtomicU64::new(0));
    let writer_gen = active_generation.clone();

    let watch_writer = tokio::spawn(async move {
        while let Some(frame) = out_rx.recv().await {
            let msg = match frame {
                OutboundFrame::Json(payload) => match serde_json::to_string(&payload) {
                    Ok(s) => AxumMessage::Text(s),
                    Err(_) => continue,
                },
                OutboundFrame::Binary { generation, bytes } => {
                    if generation != writer_gen.load(Ordering::Acquire) {
                        continue;
                    }
                    AxumMessage::Binary(bytes)
                }
            };
            if watch_tx.send(msg).await.is_err() {
                break;
            }
        }
    });

    let oa_stream = match connect_openai_realtime(&api_key, &model).await {
        Ok(s) => s,
        Err(err) => {
            warn!(error = %err, "failed to connect to OpenAI Realtime");
            let _ = out_tx
                .send(OutboundFrame::Json(ServerMessage::Error {
                    message: format!("Realtime connect failed: {err}"),
                }))
                .await;
            watch_writer.abort();
            return;
        }
    };

    info!(model = %model, voice = %voice, "connected upstream to OpenAI Realtime API");

    let (mut oa_tx_raw, mut oa_rx) = oa_stream.split();
    let (oa_tx, mut oa_out_rx) = mpsc::channel::<String>(256);

    let oa_writer = tokio::spawn(async move {
        while let Some(text) = oa_out_rx.recv().await {
            if oa_tx_raw.send(TungMessage::Text(text)).await.is_err() {
                break;
            }
        }
    });

    let active_companion: Arc<Mutex<String>> = Arc::new(Mutex::new("nori".to_string()));
    let has_spoken = Arc::new(AtomicBool::new(false));
    let session_created = Arc::new(AtomicBool::new(false));

    // Track OpenAI Realtime conversation item IDs + text so forgetting a memory
    // immediately deletes any live conversation/tool items referencing it!
    let recent_oa_items: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));

    // Auto-sync live phone /setup edits (BOTH integrations AND memory/forget cascade) directly to watch!
    let live_sync_task = {
        let ctx_c = ctx.clone();
        let out_tx_c = out_tx.clone();
        let oa_tx_c = oa_tx.clone();
        let voice_c = voice.clone();
        let active_companion_c = active_companion.clone();
        let has_spoken_c = has_spoken.clone();
        let recent_items_c = recent_oa_items.clone();
        let mut tools_rx = ctx.tools.subscribe_changes();
        let mut mem_rx = ctx.memory.subscribe_changes();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    Ok(()) = tools_rx.recv() => {
                        let items = ctx_c.tools.list_integrations().await;
                        let _ = out_tx_c
                            .send(OutboundFrame::Json(ServerMessage::IntegrationsList { items }))
                            .await;
                        let comp_id = active_companion_c.lock().await.clone();
                        let spec = companion_spec(&comp_id, &ctx_c.wake_words);
                        let resolved_voice = ctx_c.tools.voice_for_companion(spec.id, &voice_c).await;
                        let voice_opt = if has_spoken_c.load(Ordering::Acquire) {
                            None
                        } else {
                            Some(resolved_voice.as_str())
                        };
                        let refresh = build_session_update(
                            ctx_c.tools.specs().await,
                            voice_opt,
                            spec.persona_line,
                            &ctx_c.memory.build_system_memory_prompt(),
                        );
                        let _ = oa_tx_c.send(refresh).await;
                        debug!("live-synced updated integrations to connected watch");
                    }
                    Ok(change) = mem_rx.recv() => {
                        if let MemoryChange::Forgotten { ids, phrases } = change {
                            let lower_ids: Vec<String> = ids.iter().map(|s| s.to_lowercase()).collect();
                            let lower_phrases: Vec<String> = phrases
                                .iter()
                                .map(|s| s.trim().to_lowercase())
                                .filter(|s| s.chars().count() >= 4)
                                .collect();
                            let mut to_delete: Vec<String> = Vec::new();
                            {
                                let mut guard = recent_items_c.lock().await;
                                guard.retain(|(item_id, text)| {
                                    let low = text.to_lowercase();
                                    let hit = lower_ids.iter().any(|id| low.contains(id))
                                        || lower_phrases.iter().any(|p| low.contains(p));
                                    if hit {
                                        to_delete.push(item_id.clone());
                                        false
                                    } else {
                                        true
                                    }
                                });
                            }
                            for item_id in to_delete {
                                let _ = oa_tx_c
                                    .send(
                                        json!({
                                            "type": "conversation.item.delete",
                                            "item_id": item_id
                                        })
                                        .to_string(),
                                    )
                                    .await;
                            }
                        }
                        let comp_id = active_companion_c.lock().await.clone();
                        let spec = companion_spec(&comp_id, &ctx_c.wake_words);
                        let resolved_voice = ctx_c.tools.voice_for_companion(spec.id, &voice_c).await;
                        let voice_opt = if has_spoken_c.load(Ordering::Acquire) {
                            None
                        } else {
                            Some(resolved_voice.as_str())
                        };
                        let refresh = build_session_update(
                            ctx_c.tools.specs().await,
                            voice_opt,
                            spec.persona_line,
                            &ctx_c.memory.build_system_memory_prompt(),
                        );
                        let _ = oa_tx_c.send(refresh).await;
                        debug!("live-synced updated memory context to connected watch");
                    }
                    else => break,
                }
            }
        })
    };

    let approvals: ApprovalMap = Arc::new(Mutex::new(HashMap::new()));
    let followup_until: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
    let pending_commit: Arc<Mutex<Option<(String, PendingCommitMode)>>> =
        Arc::new(Mutex::new(None));
    // Sleep handoff state: 0 = awake, 1 = go_to_sleep called (awaiting farewell), 2 = farewell in flight
    let sleep_stage = Arc::new(AtomicU8::new(0));
    // Only open a short follow-up window when the user said ONLY "Hey Nori" (awaiting their 1 question).
    let expect_followup_after_audio = Arc::new(AtomicU8::new(0));
    // Tracks in-flight tool/MCP calls so response.done for the function-call turn never resets
    // the watch back to Idle while the tool is still running or awaiting its spoken follow-up.
    let active_tool_calls = Arc::new(AtomicUsize::new(0));

    // Spawn upstream OpenAI Realtime reader -> forwards audio deltas & handles tool calls in real time
    let oa_reader = {
        let out_tx = out_tx.clone();
        let oa_tx = oa_tx.clone();
        let ctx = ctx.clone();
        let approvals = approvals.clone();
        let followup_until = followup_until.clone();
        let pending_commit = pending_commit.clone();
        let active_generation = active_generation.clone();
        let sleep_stage = sleep_stage.clone();
        let expect_followup_after_audio = expect_followup_after_audio.clone();
        let active_tool_calls = active_tool_calls.clone();
        let recent_oa_items = recent_oa_items.clone();
        let active_companion = active_companion.clone();
        let has_spoken = has_spoken.clone();
        let session_created = session_created.clone();
        let default_voice = voice.clone();

        tokio::spawn(async move {
            let mut tts_started = false;
            let mut tts_audio_bytes: usize = 0;
            let mut current_resp_turn = String::from("rt");

            while let Some(Ok(msg)) = oa_rx.next().await {
                let raw = match msg {
                    TungMessage::Text(t) => t,
                    TungMessage::Close(_) => break,
                    _ => continue,
                };
                let ev: Value = match serde_json::from_str(&raw) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                let ev_type = ev["type"].as_str().unwrap_or("");

                match ev_type {
                    "session.created" => {
                        session_created.store(true, Ordering::Release);
                        let comp_id = active_companion.lock().await.clone();
                        let spec = companion_spec(&comp_id, &ctx.wake_words);
                        let v = ctx.tools.voice_for_companion(spec.id, &default_voice).await;
                        debug!(companion = %spec.id, voice = %v, "openai realtime session created — sending session.update");
                        let upd = build_session_update(
                            ctx.tools.specs().await,
                            Some(v.as_str()),
                            spec.persona_line,
                            &ctx.memory.build_system_memory_prompt(),
                        );
                        let _ = oa_tx.send(upd).await;
                    }
                    "session.updated" => {
                        debug!("openai realtime session updated and ready");
                    }
                    "response.output_item.added" => {
                        if ev["item"]["type"].as_str() == Some("function_call") {
                            let tool_name = ev["item"]["name"].as_str().unwrap_or("");
                            if !tool_name.is_empty() && tool_name != "go_to_sleep" {
                                let label = crate::protocol::friendly_tool_label(tool_name);
                                info!(tool = %tool_name, label = %label, "realtime tool call starting");
                                let _ = out_tx
                                    .send(OutboundFrame::Json(ServerMessage::State {
                                        state: AgentState::Working,
                                        label,
                                    }))
                                    .await;
                            }
                        }
                    }
                    "conversation.item.created"
                    | "conversation.item.added"
                    | "conversation.item.done"
                    | "response.output_item.done" => {
                        if let Some(item_id) = ev["item"]["id"].as_str().filter(|s| !s.is_empty()) {
                            let serialized = ev["item"].to_string();
                            let mut guard = recent_oa_items.lock().await;
                            if let Some(existing) = guard.iter_mut().find(|(id, _)| id == item_id) {
                                existing.1 = serialized;
                            } else {
                                if guard.len() >= 64 {
                                    guard.remove(0);
                                }
                                guard.push((item_id.to_string(), serialized));
                            }
                        }
                    }
                    "conversation.item.input_audio_transcription.completed" => {
                        let transcript = ev["transcript"].as_str().unwrap_or("").trim();
                        let item_id = ev["item_id"].as_str().unwrap_or("");
                        if !item_id.is_empty() && !transcript.is_empty() {
                            let mut guard = recent_oa_items.lock().await;
                            if let Some(existing) = guard.iter_mut().find(|(id, _)| id == item_id) {
                                existing.1.push(' ');
                                existing.1.push_str(transcript);
                            } else {
                                if guard.len() >= 64 {
                                    guard.remove(0);
                                }
                                guard.push((item_id.to_string(), transcript.to_string()));
                            }
                        }
                        let pending = pending_commit.lock().await.take();

                        if let Some((turn_id, PendingCommitMode::WakeGated)) = pending {
                            let comp_id = active_companion.lock().await.clone();
                            let spec = companion_spec(&comp_id, &ctx.wake_words);
                            match extract_wake_command(transcript, &spec.wake_words) {
                                WakeMatch::Ignored => {
                                    info!(turn_id = %turn_id, chars = transcript.chars().count(), "realtime hands-free ignored (no wake word)");
                                    debug!(turn_id = %turn_id, heard = %transcript, "ignored realtime transcript");
                                    if !item_id.is_empty() {
                                        let _ = oa_tx
                                            .send(
                                                json!({
                                                    "type": "conversation.item.delete",
                                                    "item_id": item_id
                                                })
                                                .to_string(),
                                            )
                                            .await;
                                    }
                                    let _ = out_tx
                                        .send(OutboundFrame::Json(ServerMessage::State {
                                            state: AgentState::Idle,
                                            label: "Ready".to_string(),
                                        }))
                                        .await;
                                }
                                WakeMatch::WakeOnly => {
                                    info!(turn_id = %turn_id, heard = %transcript, "realtime wake-word only detected");
                                    *followup_until.lock().await =
                                        Some(Instant::now() + Duration::from_secs(FOLLOWUP_WINDOW_SECS));
                                    expect_followup_after_audio.store(1, Ordering::Release);
                                    let _ = out_tx
                                        .send(OutboundFrame::Json(ServerMessage::WakeAck {
                                            turn_id: turn_id.clone(),
                                        }))
                                        .await;
                                    current_resp_turn = turn_id;
                                    let base_mem = ctx.memory.build_system_memory_prompt();
                                    let wake_instr = if base_mem.is_empty() {
                                        format!(
                                            "{} Respond with a very brief, warm 2-4 word greeting like 'Hey! I'm listening.' or 'Yep, what's up?'",
                                            spec.persona_line
                                        )
                                    } else {
                                        format!(
                                            "{}\n\nRespond to the user waking you up with a very brief, warm 1-sentence greeting (use their name if known; if there is an obviously timely active item in RECENT & ACTIVE CONTEXT, you may briefly and warmly check in, otherwise just say 'Hey [name], what's up?').",
                                            build_instructions(spec.persona_line, &base_mem, None)
                                        )
                                    };
                                    let _ = oa_tx
                                        .send(
                                            json!({
                                                "type": "response.create",
                                                "response": {
                                                    "output_modalities": ["audio"],
                                                    "instructions": wake_instr
                                                }
                                            })
                                            .to_string(),
                                        )
                                        .await;
                                }
                                WakeMatch::Command(cmd) => {
                                    info!(turn_id = %turn_id, heard = %transcript, command = %cmd, "realtime wake + command detected");
                                    // Strict token-saving mode: answer this command, then require "Hey Nori" again.
                                    *followup_until.lock().await = None;
                                    expect_followup_after_audio.store(0, Ordering::Release);
                                    let _ = out_tx
                                        .send(OutboundFrame::Json(ServerMessage::WakeAck {
                                            turn_id: turn_id.clone(),
                                        }))
                                        .await;
                                    let _ = out_tx
                                        .send(OutboundFrame::Json(ServerMessage::State {
                                            state: AgentState::Thinking,
                                            label: "Thinking...".to_string(),
                                        }))
                                        .await;
                                    current_resp_turn = turn_id;
                                    // Proactive FTS5 recall (<1ms local SQLite) since transcript is already known!
                                    let recalled = ctx.memory.build_relevant_recall_block(
                                        &cmd,
                                        None,
                                        RELEVANT_RECALL_TOKEN_BUDGET,
                                    );
                                    let create_ev = if let Some(ref rec) = recalled {
                                        let base_mem = ctx.memory.build_system_memory_prompt();
                                        json!({
                                            "type": "response.create",
                                            "response": {
                                                "output_modalities": ["audio"],
                                                "instructions": build_instructions(spec.persona_line, &base_mem, Some(rec))
                                            }
                                        })
                                    } else {
                                        json!({ "type": "response.create" })
                                    };
                                    let _ = oa_tx.send(create_ev.to_string()).await;
                                }
                            }
                        } else if !transcript.is_empty() {
                            info!(heard = %transcript, "realtime user transcript");
                        }
                    }
                    "conversation.item.input_audio_transcription.failed" => {
                        let pending = pending_commit.lock().await.take();
                        if let Some((turn_id, PendingCommitMode::WakeGated)) = pending {
                            warn!(turn_id = %turn_id, err = %ev["error"], "realtime transcription failed");
                            let _ = out_tx
                                .send(OutboundFrame::Json(ServerMessage::State {
                                    state: AgentState::Idle,
                                    label: "Ready".to_string(),
                                }))
                                .await;
                        }
                    }
                    "response.output_audio_transcript.done" | "response.audio_transcript.done" => {
                        let spoken = ev["transcript"].as_str().unwrap_or("").trim();
                        if !spoken.is_empty() {
                            debug!(assistant_said = %spoken, "realtime assistant transcript");
                            let asked_question = spoken
                                .trim_end_matches(|c: char| {
                                    c.is_whitespace() || matches!(c, '"' | '\'' | ')' | '!' | '.')
                                })
                                .ends_with('?');
                            if asked_question && sleep_stage.load(Ordering::Acquire) == 0 {
                                info!("Nori asked a question — opening follow-up window for user's reply");
                                expect_followup_after_audio.store(1, Ordering::Release);
                            }
                        }
                    }
                    "response.output_audio.delta" | "response.audio.delta" => {
                        if let Some(delta_b64) = ev["delta"].as_str() {
                            if let Ok(pcm) = B64.decode(delta_b64) {
                                if !tts_started {
                                    tts_started = true;
                                    has_spoken.store(true, Ordering::Release);
                                    tts_audio_bytes = 0;
                                    let _ = out_tx
                                        .send(OutboundFrame::Json(ServerMessage::State {
                                            state: AgentState::Speaking,
                                            label: "Speaking".to_string(),
                                        }))
                                        .await;
                                    let _ = out_tx
                                        .send(OutboundFrame::Json(ServerMessage::TtsStart {
                                            turn_id: current_resp_turn.clone(),
                                            sample_rate: REALTIME_SAMPLE_RATE,
                                        }))
                                        .await;
                                }
                                tts_audio_bytes += pcm.len();
                                let gen = active_generation.load(Ordering::Acquire);
                                let _ = out_tx
                                    .send(OutboundFrame::Binary {
                                        generation: gen,
                                        bytes: pcm,
                                    })
                                    .await;
                            }
                        }
                    }
                    "response.output_audio.done" | "response.audio.done" => {
                        // Wait for response.done (after output_audio_transcript.done arrives)
                        // before emitting TtsEnd so we accurately know if Nori asked a question.
                    }
                    "response.function_call_arguments.done" => {
                        let call_id = ev["call_id"].as_str().unwrap_or("").to_string();
                        let tool_name = ev["name"].as_str().unwrap_or("").to_string();
                        let args_str = ev["arguments"].as_str().unwrap_or("{}");
                        let args: Value = serde_json::from_str(args_str).unwrap_or(Value::Null);
                        let is_sleep_tool = tool_name == "go_to_sleep";

                        if is_sleep_tool {
                            sleep_stage.store(1, Ordering::Release);
                        } else {
                            let label = crate::protocol::friendly_tool_label(&tool_name);
                            let _ = out_tx
                                .send(OutboundFrame::Json(ServerMessage::State {
                                    state: AgentState::Working,
                                    label,
                                }))
                                .await;
                        }

                        // Increment synchronously BEFORE spawning so the immediately-following
                        // `response.done` for this function-call turn keeps the watch in Working.
                        active_tool_calls.fetch_add(1, Ordering::AcqRel);

                        let ctx_c = ctx.clone();
                        let approvals_c = approvals.clone();
                        let out_tx_c = out_tx.clone();
                        let oa_tx_c = oa_tx.clone();
                        let sleep_stage_c = sleep_stage.clone();
                        let active_tool_calls_c = active_tool_calls.clone();

                        tokio::spawn(async move {
                            let risk = ctx_c.tools.risk_for(&tool_name).await;

                            let output = if risk != RiskLevel::ReadOnly {
                                let approval_id =
                                    format!("apr_{}", &Uuid::new_v4().simple().to_string()[..8]);
                                let (title, summary) =
                                    ctx_c.tools.approval_summary(&tool_name, &args);
                                let (tx, rx) = oneshot::channel();
                                approvals_c.lock().await.insert(approval_id.clone(), tx);

                                let _ = out_tx_c
                                    .send(OutboundFrame::Json(ServerMessage::ApprovalRequest {
                                        approval_id: approval_id.clone(),
                                        title,
                                        summary,
                                        risk: risk.as_str().to_string(),
                                    }))
                                    .await;

                                let approved =
                                    match tokio::time::timeout(ctx_c.approval_timeout, rx).await {
                                        Ok(Ok(v)) => v,
                                        _ => {
                                            let _ = out_tx_c
                                                .send(OutboundFrame::Json(
                                                    ServerMessage::ApprovalExpired {
                                                        approval_id: approval_id.clone(),
                                                    },
                                                ))
                                                .await;
                                            false
                                        }
                                    };
                                approvals_c.lock().await.remove(&approval_id);

                                if !approved {
                                    "Action denied or timed out on smartwatch.".to_string()
                                } else {
                                    ctx_c
                                        .tools
                                        .execute(&tool_name, args)
                                        .await
                                        .unwrap_or_else(|e| format!("Tool error: {e}"))
                                }
                            } else {
                                ctx_c
                                    .tools
                                    .execute(&tool_name, args)
                                    .await
                                    .unwrap_or_else(|e| format!("Tool error: {e}"))
                            };

                            let _ = oa_tx_c
                                .send(
                                    json!({
                                        "type": "conversation.item.create",
                                        "item": {
                                            "type": "function_call_output",
                                            "call_id": call_id,
                                            "output": output
                                        }
                                    })
                                    .to_string(),
                                )
                                .await;
                            if is_sleep_tool {
                                sleep_stage_c.store(2, Ordering::Release);
                            }
                            let _ = oa_tx_c
                                .send(json!({ "type": "response.create" }).to_string())
                                .await;
                            active_tool_calls_c.fetch_sub(1, Ordering::AcqRel);
                        });
                    }
                    "response.done" => {
                        let response_has_tool_call = ev["response"]["output"]
                            .as_array()
                            .map(|arr| {
                                arr.iter()
                                    .any(|item| item["type"].as_str() == Some("function_call"))
                            })
                            .unwrap_or(false);
                        let tool_in_flight = response_has_tool_call
                            || active_tool_calls.load(Ordering::Acquire) > 0;
                        let sleeping = sleep_stage.load(Ordering::Acquire) >= 2;
                        let wants_followup =
                            !sleeping && expect_followup_after_audio.swap(0, Ordering::AcqRel) == 1;

                        // Account for actual 24 kHz 16-bit PCM playback duration on the watch speaker
                        // so the user always gets the full FOLLOWUP_WINDOW_SECS *after* Nori finishes speaking.
                        let playback_secs =
                            ((tts_audio_bytes as f64) / (REALTIME_SAMPLE_RATE as f64 * 2.0)).ceil()
                                as u64;
                        if wants_followup {
                            *followup_until.lock().await = Some(
                                Instant::now()
                                    + Duration::from_secs(playback_secs + FOLLOWUP_WINDOW_SECS + 1),
                            );
                        } else if tts_started {
                            *followup_until.lock().await = None;
                        }

                        if tts_started {
                            tts_started = false;
                            tts_audio_bytes = 0;
                            let _ = out_tx
                                .send(OutboundFrame::Json(ServerMessage::TtsEnd {
                                    turn_id: current_resp_turn.clone(),
                                    expect_followup: wants_followup,
                                }))
                                .await;
                        }
                        if sleeping {
                            sleep_stage.store(0, Ordering::Release);
                            *followup_until.lock().await = None;
                            info!("go_to_sleep farewell complete — sending sleep signal to watch");
                            let _ = out_tx
                                .send(OutboundFrame::Json(ServerMessage::Sleep))
                                .await;
                        } else if sleep_stage.load(Ordering::Acquire) == 0 && !tool_in_flight {
                            if wants_followup {
                                let _ = out_tx
                                    .send(OutboundFrame::Json(ServerMessage::State {
                                        state: AgentState::Listening,
                                        label: "Listening...".to_string(),
                                    }))
                                    .await;
                            } else {
                                let _ = out_tx
                                    .send(OutboundFrame::Json(ServerMessage::State {
                                        state: AgentState::Idle,
                                        label: "Ready".to_string(),
                                    }))
                                    .await;
                            }
                        }
                    }
                    "error" => {
                        let msg = ev["error"]["message"]
                            .as_str()
                            .unwrap_or("OpenAI Realtime error")
                            .to_string();
                        warn!(error = %msg, "openai realtime error event");
                        let _ = out_tx
                            .send(OutboundFrame::Json(ServerMessage::Error { message: msg }))
                            .await;
                        let _ = out_tx
                            .send(OutboundFrame::Json(ServerMessage::State {
                                state: AgentState::Idle,
                                label: "Ready".to_string(),
                            }))
                            .await;
                    }
                    _ => {}
                }
            }
        })
    };

    // Watch inbound loop: stream live 16k -> 24k PCM directly into OpenAI Realtime buffer!
    let mut greeted = false;
    let mut current_turn_id: Option<String> = None;
    let mut current_hands_free = false;
    let mut current_in_followup = false;
    let mut appended_bytes: usize = 0;

    let _ = out_tx
        .send(OutboundFrame::Json(ServerMessage::State {
            state: AgentState::Idle,
            label: "Connected".to_string(),
        }))
        .await;

    while let Some(Ok(msg)) = watch_rx.next().await {
        match msg {
            AxumMessage::Text(raw) => match serde_json::from_str::<ClientMessage>(&raw) {
                Ok(ClientMessage::Hello {
                    device_id,
                    model,
                    sdk_int,
                    sample_rate,
                }) => {
                    greeted = true;
                    info!(
                        device_id = %device_id,
                        model = %model,
                        sdk_int = sdk_int,
                        sample_rate = sample_rate,
                        mode = "openai_realtime",
                        "watch connected"
                    );
                }
                Ok(ClientMessage::Ping { ts }) => {
                    let _ = out_tx
                        .send(OutboundFrame::Json(ServerMessage::Pong { ts }))
                        .await;
                }
                Ok(_) if !greeted => {
                    let _ = out_tx
                        .send(OutboundFrame::Json(ServerMessage::Error {
                            message: "Send 'hello' handshake first".to_string(),
                        }))
                        .await;
                }
                Ok(ClientMessage::AudioStart {
                    turn_id,
                    hands_free,
                }) => {
                    if !hands_free {
                        active_generation.fetch_add(1, Ordering::AcqRel);
                        let _ = oa_tx
                            .send(json!({ "type": "response.cancel" }).to_string())
                            .await;
                        let _ = out_tx
                            .send(OutboundFrame::Json(ServerMessage::State {
                                state: AgentState::Listening,
                                label: "Listening...".to_string(),
                            }))
                            .await;
                    }
                    let _ = oa_tx
                        .send(json!({ "type": "input_audio_buffer.clear" }).to_string())
                        .await;
                    current_turn_id = Some(turn_id);
                    current_hands_free = hands_free;
                    current_in_followup = followup_until
                        .lock()
                        .await
                        .map(|t| Instant::now() < t)
                        .unwrap_or(false);
                    appended_bytes = 0;
                }
                Ok(ClientMessage::AudioEnd {
                    turn_id,
                    hands_free,
                }) => {
                    let tid = current_turn_id.take().unwrap_or(turn_id);
                    let is_hf = hands_free || current_hands_free;
                    let started_in_followup = current_in_followup;
                    current_hands_free = false;
                    current_in_followup = false;

                    // OpenAI Realtime requires at least 100ms of 24 kHz PCM (4800 bytes) to commit
                    if appended_bytes < 5_000 {
                        let _ = oa_tx
                            .send(json!({ "type": "input_audio_buffer.clear" }).to_string())
                            .await;
                        let _ = out_tx
                            .send(OutboundFrame::Json(ServerMessage::State {
                                state: AgentState::Idle,
                                label: "Ready".to_string(),
                            }))
                            .await;
                        continue;
                    }

                    let in_followup = started_in_followup
                        || followup_until
                            .lock()
                            .await
                            .map(|t| Instant::now() < t)
                            .unwrap_or(false);
                    let needs_wake_check = is_hf && wake_word_required && !in_followup;

                    active_generation.fetch_add(1, Ordering::AcqRel);

                    if needs_wake_check {
                        *pending_commit.lock().await =
                            Some((tid, PendingCommitMode::WakeGated));
                        let _ = oa_tx
                            .send(json!({ "type": "input_audio_buffer.commit" }).to_string())
                            .await;
                    } else {
                        // Consumed the single follow-up (or manual tap) — clear follow-up window immediately.
                        *followup_until.lock().await = None;
                        *pending_commit.lock().await =
                            Some((tid, PendingCommitMode::Immediate));
                        let _ = out_tx
                            .send(OutboundFrame::Json(ServerMessage::State {
                                state: AgentState::Thinking,
                                label: "Thinking...".to_string(),
                            }))
                            .await;
                        let _ = oa_tx
                            .send(json!({ "type": "input_audio_buffer.commit" }).to_string())
                            .await;
                        let _ = oa_tx
                            .send(json!({ "type": "response.create" }).to_string())
                            .await;
                    }
                }
                Ok(ClientMessage::TextInput { turn_id, text }) => {
                    active_generation.fetch_add(1, Ordering::AcqRel);
                    let _ = oa_tx
                        .send(json!({ "type": "response.cancel" }).to_string())
                        .await;
                    let _ = oa_tx
                        .send(
                            json!({
                                "type": "conversation.item.create",
                                "item": {
                                    "type": "message",
                                    "role": "user",
                                    "content": [{ "type": "input_text", "text": text }]
                                }
                            })
                            .to_string(),
                        )
                        .await;
                    let _ = out_tx
                        .send(OutboundFrame::Json(ServerMessage::State {
                            state: AgentState::Thinking,
                            label: "Thinking...".to_string(),
                        }))
                        .await;
                    *pending_commit.lock().await = Some((turn_id, PendingCommitMode::Immediate));
                    let _ = oa_tx
                        .send(json!({ "type": "response.create" }).to_string())
                        .await;
                }
                Ok(ClientMessage::Cancel { .. }) => {
                    active_generation.fetch_add(1, Ordering::AcqRel);
                    *followup_until.lock().await = None;
                    current_turn_id = None;
                    let _ = oa_tx
                        .send(json!({ "type": "response.cancel" }).to_string())
                        .await;
                    let _ = oa_tx
                        .send(json!({ "type": "input_audio_buffer.clear" }).to_string())
                        .await;
                    let _ = out_tx
                        .send(OutboundFrame::Json(ServerMessage::State {
                            state: AgentState::Idle,
                            label: "Cancelled".to_string(),
                        }))
                        .await;
                }
                Ok(ClientMessage::ApprovalDecision {
                    approval_id,
                    approved,
                }) => {
                    if let Some(tx) = approvals.lock().await.remove(&approval_id) {
                        let _ = tx.send(approved);
                    }
                }
                Ok(ClientMessage::SetCompanion { companion }) => {
                    let spec = companion_spec(&companion, &ctx.wake_words);
                    *active_companion.lock().await = spec.id.to_string();
                    let resolved_voice = ctx.tools.voice_for_companion(spec.id, &voice).await;
                    let voice_opt = if has_spoken.load(Ordering::Acquire) {
                        None
                    } else {
                        Some(resolved_voice.as_str())
                    };
                    info!(companion = %spec.id, name = %spec.name, voice = ?voice_opt, "switched active Byrd companion");
                    if session_created.load(Ordering::Acquire) {
                        let refresh = build_session_update(
                            ctx.tools.specs().await,
                            voice_opt,
                            spec.persona_line,
                            &ctx.memory.build_system_memory_prompt(),
                        );
                        let _ = oa_tx.send(refresh).await;
                    }
                }
                Ok(ClientMessage::GetIntegrations) => {
                    let items = ctx.tools.list_integrations().await;
                    let _ = out_tx
                        .send(OutboundFrame::Json(ServerMessage::IntegrationsList { items }))
                        .await;
                    // Also sync live OpenAI Realtime session tools in case the user added/enabled
                    // integrations from the phone /setup web UI while the watch stayed connected.
                    let comp_id = active_companion.lock().await.clone();
                    let spec = companion_spec(&comp_id, &ctx.wake_words);
                    let resolved_voice = ctx.tools.voice_for_companion(spec.id, &voice).await;
                    let voice_opt = if has_spoken.load(Ordering::Acquire) {
                        None
                    } else {
                        Some(resolved_voice.as_str())
                    };
                    let refresh = build_session_update(
                        ctx.tools.specs().await,
                        voice_opt,
                        spec.persona_line,
                        &ctx.memory.build_system_memory_prompt(),
                    );
                    let _ = oa_tx.send(refresh).await;
                }
                Ok(ClientMessage::GetSetupQr { base_url }) => {
                    let clean_base = base_url.trim_end_matches('/');
                    let full_url = match &auth_token {
                        Some(tok) if !tok.is_empty() => format!("{clean_base}/setup?token={tok}"),
                        _ => format!("{clean_base}/setup"),
                    };
                    match crate::qr::encode_qr_rows(&full_url) {
                        Ok(rows) => {
                            let display_url = format!("{clean_base}/setup");
                            let _ = out_tx
                                .send(OutboundFrame::Json(ServerMessage::SetupQr {
                                    url: display_url,
                                    rows,
                                }))
                                .await;
                        }
                        Err(err) => {
                            let _ = out_tx
                                .send(OutboundFrame::Json(ServerMessage::Error {
                                    message: format!("QR error: {err}"),
                                }))
                                .await;
                        }
                    }
                }
                Ok(ClientMessage::SetIntegration { id, enabled }) => {
                    let ctx_c = ctx.clone();
                    let out_tx_c = out_tx.clone();
                    let oa_tx_c = oa_tx.clone();
                    let voice_c = voice.clone();
                    let active_companion_c = active_companion.clone();
                    let has_spoken_c = has_spoken.clone();
                    tokio::spawn(async move {
                        match ctx_c.tools.set_integration(&id, enabled).await {
                            Ok(items) => {
                                let _ = out_tx_c
                                    .send(OutboundFrame::Json(ServerMessage::IntegrationsList {
                                        items,
                                    }))
                                    .await;
                                // Hot-refresh active OpenAI Realtime tools immediately!
                                let comp_id = active_companion_c.lock().await.clone();
                                let spec = companion_spec(&comp_id, &ctx_c.wake_words);
                                let resolved_voice = ctx_c.tools.voice_for_companion(spec.id, &voice_c).await;
                                let voice_opt = if has_spoken_c.load(Ordering::Acquire) {
                                    None
                                } else {
                                    Some(resolved_voice.as_str())
                                };
                                let refresh = build_session_update(
                                    ctx_c.tools.specs().await,
                                    voice_opt,
                                    spec.persona_line,
                                    &ctx_c.memory.build_system_memory_prompt(),
                                );
                                let _ = oa_tx_c.send(refresh).await;
                            }
                            Err(err) => {
                                let _ = out_tx_c
                                    .send(OutboundFrame::Json(ServerMessage::Error {
                                        message: err.to_string(),
                                    }))
                                    .await;
                            }
                        }
                    });
                }
                Err(err) => {
                    warn!(error = %err, "invalid client JSON");
                }
            },
            AxumMessage::Binary(chunk) => {
                if current_turn_id.is_some() && !chunk.is_empty() {
                    let pcm_24k = resample_16k_to_24k(&chunk);
                    appended_bytes += pcm_24k.len();
                    let b64 = B64.encode(&pcm_24k);
                    let _ = oa_tx
                        .send(
                            json!({
                                "type": "input_audio_buffer.append",
                                "audio": b64
                            })
                            .to_string(),
                        )
                        .await;
                }
            }
            AxumMessage::Close(_) => break,
            _ => {}
        }
    }

    live_sync_task.abort();
    oa_reader.abort();
    oa_writer.abort();
    watch_writer.abort();
    info!("realtime watch session closed");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resample_16k_to_24k_exact_ratio_and_continuity() {
        // 100 samples at 16 kHz (200 bytes) -> 150 samples at 24 kHz (300 bytes)
        let mut pcm_16k = Vec::with_capacity(200);
        for i in 0..100i16 {
            pcm_16k.extend_from_slice(&(i * 100).to_le_bytes());
        }
        let pcm_24k = resample_16k_to_24k(&pcm_16k);
        assert_eq!(pcm_24k.len(), 300);

        let first = i16::from_le_bytes([pcm_24k[0], pcm_24k[1]]);
        let last = i16::from_le_bytes([pcm_24k[298], pcm_24k[299]]);
        assert_eq!(first, 0);
        assert!(last >= 9800, "ramp end should stay near 9900, got {last}");
    }
}
