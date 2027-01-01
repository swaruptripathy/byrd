use crate::agent::{
    run_turn, scrub_forgotten_from_history, AgentContext, ApprovalMap, FollowupDeadline,
    OutboundFrame,
};
use crate::memory::MemoryChange;
use crate::protocol::{AgentState, ClientMessage, ServerMessage};
use crate::providers::ChatMessage;
use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

/// Cap single voice recording buffer to ~32 seconds of 16 kHz 16-bit mono PCM (~1 MB).
const MAX_AUDIO_BUFFER_BYTES: usize = 1_024 * 1_024;

pub async fn handle_watch_socket(
    socket: WebSocket,
    ctx: Arc<AgentContext>,
    auth_token: Option<String>,
) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let (out_tx, mut out_rx) = mpsc::channel::<OutboundFrame>(128);
    let active_generation = Arc::new(AtomicU64::new(0));
    let writer_gen = active_generation.clone();

    let writer = tokio::spawn(async move {
        while let Some(frame) = out_rx.recv().await {
            let msg = match frame {
                OutboundFrame::Json(payload) => match serde_json::to_string(&payload) {
                    Ok(s) => Message::Text(s),
                    Err(_) => continue,
                },
                OutboundFrame::Binary { generation, bytes } => {
                    if generation != writer_gen.load(Ordering::Acquire) {
                        continue;
                    }
                    Message::Binary(bytes)
                }
            };
            if ws_tx.send(msg).await.is_err() {
                break;
            }
        }
    });

    let history: Arc<Mutex<Vec<ChatMessage>>> = Arc::new(Mutex::new(Vec::new()));
    let approvals: ApprovalMap = Arc::new(Mutex::new(HashMap::new()));
    let followup_until: FollowupDeadline = Arc::new(Mutex::new(None));

    // Immediately scrub any forgotten memory IDs/phrases from this active session's history!
    let mem_scrub_task = {
        let history_c = history.clone();
        let mut mem_rx = ctx.memory.subscribe_changes();
        tokio::spawn(async move {
            while let Ok(change) = mem_rx.recv().await {
                if let MemoryChange::Forgotten { ids, phrases } = change {
                    let mut h = history_c.lock().await;
                    let n = scrub_forgotten_from_history(&mut h, &ids, &phrases);
                    if n > 0 {
                        info!(scrubbed = n, "scrubbed forgotten memory from active chat history");
                    }
                }
            }
        })
    };
    let mut greeted = false;
    let mut active_cancel: Option<CancellationToken> = None;
    let mut current_turn_id: Option<String> = None;
    let mut current_hands_free = false;
    let mut audio_buf: Vec<u8> = Vec::with_capacity(64 * 1024);
    let mut audio_truncated = false;

    let _ = out_tx
        .send(OutboundFrame::Json(ServerMessage::State {
            state: AgentState::Idle,
            label: "Connected".to_string(),
        }))
        .await;

    while let Some(Ok(msg)) = ws_rx.next().await {
        match msg {
            Message::Text(raw) => match serde_json::from_str::<ClientMessage>(&raw) {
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
                        "watch connected"
                    );
                }
                Ok(ClientMessage::Ping { ts }) => {
                    let _ = out_tx
                        .send(OutboundFrame::Json(ServerMessage::Pong { ts }))
                        .await;
                }
                Ok(_) if !greeted => {
                    warn!("rejected message before hello handshake");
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
                    // Instant barge-in for manual taps; passive hands-free also resets any idle buffer.
                    if !hands_free {
                        active_generation.fetch_add(1, Ordering::AcqRel);
                        if let Some(tok) = active_cancel.take() {
                            tok.cancel();
                        }
                    }
                    audio_buf.clear();
                    audio_truncated = false;
                    current_turn_id = Some(turn_id);
                    current_hands_free = hands_free;

                    // Only force Listening state for manual tap (for hands-free, watch stays calm
                    // until wake word is confirmed or follow-up is already active).
                    if !hands_free {
                        let _ = out_tx
                            .send(OutboundFrame::Json(ServerMessage::State {
                                state: AgentState::Listening,
                                label: "Listening...".to_string(),
                            }))
                            .await;
                    }
                }
                Ok(ClientMessage::AudioEnd {
                    turn_id,
                    hands_free,
                }) => {
                    let captured = std::mem::take(&mut audio_buf);
                    let tid = current_turn_id.take().unwrap_or(turn_id);
                    let is_hf = hands_free || current_hands_free;
                    current_hands_free = false;

                    let gen = active_generation.fetch_add(1, Ordering::AcqRel) + 1;
                    let cancel = CancellationToken::new();
                    active_cancel = Some(cancel.clone());

                    tokio::spawn(run_turn(
                        ctx.clone(),
                        history.clone(),
                        approvals.clone(),
                        followup_until.clone(),
                        out_tx.clone(),
                        tid,
                        gen,
                        is_hf,
                        Some(captured),
                        None,
                        cancel,
                    ));
                }
                Ok(ClientMessage::TextInput { turn_id, text }) => {
                    let gen = active_generation.fetch_add(1, Ordering::AcqRel) + 1;
                    if let Some(tok) = active_cancel.take() {
                        tok.cancel();
                    }
                    let cancel = CancellationToken::new();
                    active_cancel = Some(cancel.clone());

                    tokio::spawn(run_turn(
                        ctx.clone(),
                        history.clone(),
                        approvals.clone(),
                        followup_until.clone(),
                        out_tx.clone(),
                        turn_id,
                        gen,
                        false,
                        None,
                        Some(text),
                        cancel,
                    ));
                }
                Ok(ClientMessage::Cancel { turn_id }) => {
                    info!(turn_id = ?turn_id, "watch cancelled active turn");
                    active_generation.fetch_add(1, Ordering::AcqRel);
                    if let Some(tok) = active_cancel.take() {
                        tok.cancel();
                    }
                    *followup_until.lock().await = None;
                    audio_buf.clear();
                    current_turn_id = None;
                    current_hands_free = false;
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
                    info!(approval_id = %approval_id, approved = approved, "wrist approval decision");
                    if let Some(tx) = approvals.lock().await.remove(&approval_id) {
                        let _ = tx.send(approved);
                    }
                }
                Ok(ClientMessage::SetCompanion { companion }) => {
                    info!(companion = %companion, "watch selected Byrd companion");
                }
                Ok(ClientMessage::GetIntegrations) => {
                    let items = ctx.tools.list_integrations().await;
                    let _ = out_tx
                        .send(OutboundFrame::Json(ServerMessage::IntegrationsList { items }))
                        .await;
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
                    tokio::spawn(async move {
                        match ctx_c.tools.set_integration(&id, enabled).await {
                            Ok(items) => {
                                let _ = out_tx_c
                                    .send(OutboundFrame::Json(ServerMessage::IntegrationsList {
                                        items,
                                    }))
                                    .await;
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
                    let _ = out_tx
                        .send(OutboundFrame::Json(ServerMessage::Error {
                            message: format!("Malformed message: {err}"),
                        }))
                        .await;
                }
            },
            Message::Binary(chunk) => {
                if current_turn_id.is_some() {
                    if audio_buf.len() + chunk.len() <= MAX_AUDIO_BUFFER_BYTES {
                        audio_buf.extend_from_slice(&chunk);
                    } else if !audio_truncated {
                        audio_truncated = true;
                        let remaining = MAX_AUDIO_BUFFER_BYTES.saturating_sub(audio_buf.len());
                        if remaining > 0 {
                            audio_buf.extend_from_slice(&chunk[..remaining]);
                        }
                        warn!("watch recording exceeded 32s cap; truncating");
                        let _ = out_tx
                            .send(OutboundFrame::Json(ServerMessage::Error {
                                message: "Recording capped at 32 seconds".to_string(),
                            }))
                            .await;
                    }
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }

    if let Some(tok) = active_cancel.take() {
        tok.cancel();
    }
    mem_scrub_task.abort();
    writer.abort();
    info!("watch disconnected");
}
