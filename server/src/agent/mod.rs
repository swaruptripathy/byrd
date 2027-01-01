pub mod mac_apps;
pub mod mcp;
pub mod tools;

use crate::agent::tools::{RiskLevel, ToolRegistry};
use crate::memory::{MemoryStore, RELEVANT_RECALL_TOKEN_BUDGET};
use crate::protocol::{AgentState, ServerMessage};
use crate::providers::{ChatMessage, LlmReply, SynthesizedAudio, VoiceAgentProvider};
use anyhow::Result;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot, Mutex};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};
use uuid::Uuid;

pub enum OutboundFrame {
    Json(ServerMessage),
    /// Tagged with a generation counter so barge-in drops stale queued TTS frames immediately.
    Binary { generation: u64, bytes: Vec<u8> },
}

pub type ApprovalMap = Arc<Mutex<HashMap<String, oneshot::Sender<bool>>>>;
pub type FollowupDeadline = Arc<Mutex<Option<Instant>>>;

pub struct AgentContext {
    pub provider: Arc<dyn VoiceAgentProvider>,
    pub tools: Arc<ToolRegistry>,
    pub memory: Arc<MemoryStore>,
    pub approval_timeout: Duration,
    pub wake_words: Vec<String>,
    pub cached_wake_audio: Mutex<Option<SynthesizedAudio>>,
}

const SYSTEM_PROMPT: &str = "You are Nori, a witty, warm, ultra-helpful AI parrot companion inside Byrd, running on the user's smartwatch. \
Keep spoken answers crisp (1-3 short sentences) unless the user asks for details. \
Use your memory tools naturally: save meaningful personal facts/plans/preferences with remember_memory (use working + expires_in_days for temporary trips so you never overwrite permanent identity), \
recall older details with recall_memory, update corrected facts with update_memory, and permanently delete anything requested with forget_memory. \
If the user says bye, bye bye, goodbye, goodnight, go to sleep, turn off, or stop listening, ALWAYS call the go_to_sleep tool and give a tiny warm 2-3 word farewell like 'Bye bye!'.";

const MAX_TOOL_ROUNDS: usize = 5;
const MAX_HISTORY_MESSAGES: usize = 16;
const PCM_CHUNK_BYTES: usize = 4096;
const FOLLOWUP_WINDOW_SECS: u64 = 7;

pub const SUPPORTED_REALTIME_VOICES: &[&str] = &[
    "ash", "verse", "echo", "cedar", "ballad", "shimmer", "coral", "sage", "marin", "alloy",
];

pub fn is_supported_voice(v: &str) -> bool {
    let low = v.trim().to_lowercase();
    SUPPORTED_REALTIME_VOICES.iter().any(|&s| s == low)
}

/// Metadata for a Byrd companion in the flock (Nori, Pip, Oona).
pub struct CompanionSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub voice_override: Option<&'static str>,
    pub persona_line: &'static str,
    pub wake_words: Vec<String>,
}

pub fn companion_spec(id: &str, default_wake_words: &[String]) -> CompanionSpec {
    match id.trim().to_lowercase().as_str() {
        "pip" => CompanionSpec {
            id: "pip",
            name: "Pip",
            voice_override: Some("ash"),
            persona_line: "You are Pip, a bright, energetic, curious, fast-witted little blue-and-orange kingfisher companion inside Byrd, running live on the user's smartwatch.",
            wake_words: vec![
                "hey pip", "hi pip", "ok pip", "okay pip", "yo pip", "hello pip",
                "hey pipp", "hey bip", "hey kip", "hey peep", "pip", "pipp",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
        },
        "oona" => CompanionSpec {
            id: "oona",
            name: "Oona",
            voice_override: Some("sage"),
            persona_line: "You are Oona, a calm, wise, warm snowy-lavender owl companion inside Byrd, running live on the user's smartwatch.",
            wake_words: vec![
                "hey oona", "hi oona", "ok oona", "okay oona", "hello oona",
                "hey una", "oona", "una",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
        },
        _ => CompanionSpec {
            id: "nori",
            name: "Nori",
            voice_override: None,
            persona_line: "You are Nori, a witty, warm, ultra-helpful AI parrot companion inside Byrd, running live on the user's smartwatch.",
            wake_words: default_wake_words.to_vec(),
        },
    }
}

/// Result of checking a hands-free transcript against configured wake words.
#[derive(Debug, PartialEq, Eq)]
pub enum WakeMatch {
    /// No wake word found (background chatter) — ignore silently.
    Ignored,
    /// User said only the wake word (e.g. "Hey Nori") — wake up and wait for follow-up.
    WakeOnly,
    /// User said wake word + command (e.g. "Hey Nori, what time is it?").
    Command(String),
}

/// Checks whether `transcript` contains any configured wake word on word boundaries,
/// preserves commands placed before OR after the wake word (e.g. "Bye bye Nori" or "Hey Nori, what time is it?"),
/// and also recognizes direct standalone farewells like "Bye bye".
pub fn extract_wake_command(transcript: &str, wake_words: &[String]) -> WakeMatch {
    let trimmed = transcript.trim();
    if trimmed.is_empty() {
        return WakeMatch::Ignored;
    }

    let lower = trimmed.to_lowercase();
    let normalized_phrase: String = lower
        .chars()
        .map(|c| if c.is_alphanumeric() || c.is_whitespace() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");

    // Allow direct intentional farewell phrases ("bye bye", "go to sleep") even without saying "Nori".
    if matches!(
        normalized_phrase.as_str(),
        "bye bye" | "byebye" | "ok bye bye" | "okay bye bye" | "go to sleep" | "ok go to sleep"
    ) {
        return WakeMatch::Command(trimmed.to_string());
    }

    let mut best_match: Option<(usize, usize)> = None;

    // Sort longest first so "hey nori" matches before "nori".
    let mut sorted: Vec<&String> = wake_words.iter().collect();
    sorted.sort_by(|a, b| b.len().cmp(&a.len()));

    for wake in sorted {
        if wake.is_empty() {
            continue;
        }
        let mut search_from = 0;
        while let Some(rel) = lower[search_from..].find(wake.as_str()) {
            let start = search_from + rel;
            let end = start + wake.len();
            let before_ok = start == 0
                || !lower[..start]
                    .chars()
                    .next_back()
                    .map(|c| c.is_alphanumeric())
                    .unwrap_or(false);
            let after_ok = end == lower.len()
                || !lower[end..]
                    .chars()
                    .next()
                    .map(|c| c.is_alphanumeric())
                    .unwrap_or(false);
            if before_ok && after_ok {
                best_match = Some((start, end));
                break;
            }
            search_from = start + 1;
        }
        if best_match.is_some() {
            break;
        }
    }

    let Some((start_idx, end_idx)) = best_match else {
        return WakeMatch::Ignored;
    };

    // Strip punctuation/whitespace right after the wake word to isolate a trailing command.
    let remainder = trimmed
        .get(end_idx..)
        .unwrap_or("")
        .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, ',' | '.' | '!' | '?' | ':' | '-'))
        .trim();

    if !remainder.is_empty() {
        return WakeMatch::Command(remainder.to_string());
    }

    // If nothing followed the wake word, check for a leading command (e.g. "Bye bye Nori", "Goodnight Nori").
    let prefix = trimmed
        .get(..start_idx)
        .unwrap_or("")
        .trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ',' | '.' | '!' | '?' | ':' | '-'))
        .trim();
    let prefix_lower = prefix.to_lowercase();
    let bare_greeting = matches!(
        prefix_lower.as_str(),
        "" | "hey" | "hi" | "hello" | "ok" | "okay" | "yo"
    );

    if bare_greeting {
        WakeMatch::WakeOnly
    } else {
        WakeMatch::Command(prefix.to_string())
    }
}

/// Runs one full agent turn (optional STT + wake-word check -> LLM + Tool/Approval Loop -> TTS streaming).
/// Respects `cancel` at every stage and keeps shared conversation history strictly valid.
#[allow(clippy::too_many_arguments)]
pub async fn run_turn(
    ctx: Arc<AgentContext>,
    history: Arc<Mutex<Vec<ChatMessage>>>,
    approvals: ApprovalMap,
    followup_until: FollowupDeadline,
    out_tx: mpsc::Sender<OutboundFrame>,
    turn_id: String,
    generation: u64,
    hands_free: bool,
    pcm_audio: Option<Vec<u8>>,
    text_override: Option<String>,
    cancel: CancellationToken,
) {
    let result = run_turn_inner(
        ctx,
        history,
        approvals,
        followup_until,
        out_tx.clone(),
        &turn_id,
        generation,
        hands_free,
        pcm_audio,
        text_override,
        cancel.clone(),
    )
    .await;

    let mut stay_listening = false;
    match result {
        Ok(keep_open) => stay_listening = keep_open,
        Err(err) => {
            if !cancel.is_cancelled() {
                warn!(turn_id = %turn_id, error = %err, "turn failed");
                let _ = out_tx
                    .send(OutboundFrame::Json(ServerMessage::Error {
                        message: err.to_string(),
                    }))
                    .await;
            }
        }
    }

    if !cancel.is_cancelled() && !stay_listening {
        let _ = out_tx
            .send(OutboundFrame::Json(ServerMessage::State {
                state: AgentState::Idle,
                label: "Ready".to_string(),
            }))
            .await;
    }
}

/// Returns `Ok(true)` if the turn ended in WakeOnly mode (stay listening for follow-up).
#[allow(clippy::too_many_arguments)]
async fn run_turn_inner(
    ctx: Arc<AgentContext>,
    history: Arc<Mutex<Vec<ChatMessage>>>,
    approvals: ApprovalMap,
    followup_until: FollowupDeadline,
    out_tx: mpsc::Sender<OutboundFrame>,
    turn_id: &str,
    generation: u64,
    hands_free: bool,
    pcm_audio: Option<Vec<u8>>,
    text_override: Option<String>,
    cancel: CancellationToken,
) -> Result<bool> {
    let in_followup = {
        let guard = followup_until.lock().await;
        guard.map(|t| Instant::now() < t).unwrap_or(false)
    };

    // Only show Thinking immediately if user tapped manually or is already in an active follow-up.
    // For passive hands-free captures, stay calm until the wake word is confirmed!
    if !hands_free || in_followup {
        let _ = out_tx
            .send(OutboundFrame::Json(ServerMessage::State {
                state: AgentState::Thinking,
                label: "Thinking...".to_string(),
            }))
            .await;
    }

    // 1. Speech-to-Text (if audio provided)
    let raw_text = if let Some(text) = text_override {
        text
    } else if let Some(pcm) = pcm_audio {
        if pcm.len() < 4800 {
            return Ok(false); // Ignore tiny taps or <150ms clicks
        }
        tokio::select! {
            _ = cancel.cancelled() => return Ok(false),
            res = ctx.provider.transcribe(&pcm) => res?,
        }
    } else {
        return Ok(false);
    };

    if raw_text.trim().is_empty() {
        return Ok(false);
    }

    // 1b. Wake-Word Gate for passive hands-free turns
    let user_text = if hands_free && !in_followup {
        match extract_wake_command(&raw_text, &ctx.wake_words) {
            WakeMatch::Ignored => {
                info!(turn_id = %turn_id, chars = raw_text.chars().count(), "hands-free speech ignored (no wake word match)");
                debug!(turn_id = %turn_id, heard = %raw_text, "ignored hands-free transcript");
                return Ok(false);
            }
            WakeMatch::WakeOnly => {
                info!(turn_id = %turn_id, heard = %raw_text, "wake word detected — speaking greeting & opening follow-up window");
                {
                    let mut f = followup_until.lock().await;
                    *f = Some(Instant::now() + Duration::from_secs(FOLLOWUP_WINDOW_SECS));
                }
                let _ = out_tx
                    .send(OutboundFrame::Json(ServerMessage::WakeAck {
                        turn_id: turn_id.to_string(),
                    }))
                    .await;

                // Synthesize & cache Nori's spoken wake greeting ("Hey! I'm listening.") so
                // future wake-ups reply instantaneously with zero extra TTS latency.
                let wake_audio = {
                    let cached = ctx.cached_wake_audio.lock().await.clone();
                    if let Some(audio) = cached {
                        audio
                    } else {
                        let synth = ctx.provider.synthesize("Hey! I'm listening.").await?;
                        *ctx.cached_wake_audio.lock().await = Some(synth.clone());
                        synth
                    }
                };

                if !wake_audio.pcm_bytes.is_empty() {
                    let _ = out_tx
                        .send(OutboundFrame::Json(ServerMessage::State {
                            state: AgentState::Speaking,
                            label: "Speaking".to_string(),
                        }))
                        .await;
                    let _ = out_tx
                        .send(OutboundFrame::Json(ServerMessage::TtsStart {
                            turn_id: turn_id.to_string(),
                            sample_rate: wake_audio.sample_rate,
                        }))
                        .await;
                    for chunk in wake_audio.pcm_bytes.chunks(PCM_CHUNK_BYTES) {
                        if cancel.is_cancelled() {
                            break;
                        }
                        if out_tx
                            .send(OutboundFrame::Binary {
                                generation,
                                bytes: chunk.to_vec(),
                            })
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    let _ = out_tx
                        .send(OutboundFrame::Json(ServerMessage::TtsEnd {
                            turn_id: turn_id.to_string(),
                            expect_followup: true,
                        }))
                        .await;
                }

                let _ = out_tx
                    .send(OutboundFrame::Json(ServerMessage::State {
                        state: AgentState::Listening,
                        label: "Listening...".to_string(),
                    }))
                    .await;
                return Ok(true);
            }
            WakeMatch::Command(cmd) => {
                info!(turn_id = %turn_id, heard = %raw_text, command = %cmd, "wake word + command detected");
                let _ = out_tx
                    .send(OutboundFrame::Json(ServerMessage::WakeAck {
                        turn_id: turn_id.to_string(),
                    }))
                    .await;
                let _ = out_tx
                    .send(OutboundFrame::Json(ServerMessage::State {
                        state: AgentState::Thinking,
                        label: "Thinking...".to_string(),
                    }))
                    .await;
                cmd
            }
        }
    } else {
        info!(turn_id = %turn_id, heard = %raw_text, followup = in_followup, "user speech");
        raw_text
    };

    debug!(turn_id = %turn_id, user_text = %user_text, "user input");
    let _ = out_tx
        .send(OutboundFrame::Json(ServerMessage::Transcript {
            turn_id: turn_id.to_string(),
            role: "user".to_string(),
            text: user_text.clone(),
        }))
        .await;

    // Build dynamic token-budgeted system prompt (Core Identity + Recent Context + Proactive Recall).
    let mut sys_prompt = SYSTEM_PROMPT.to_string();
    let base_mem = ctx.memory.build_system_memory_prompt();
    if !base_mem.is_empty() {
        sys_prompt.push_str("\n\n");
        sys_prompt.push_str(&base_mem);
    }
    if let Some(recalled) = ctx
        .memory
        .build_relevant_recall_block(&user_text, None, RELEVANT_RECALL_TOKEN_BUDGET)
    {
        sys_prompt.push_str("\n\nRELEVANT MEMORIES FOR THIS TURN:\n");
        sys_prompt.push_str(&recalled);
    }

    // Work on a local snapshot during the turn so cancellation mid-tool-round
    // NEVER corrupts shared history with unanswered `tool_calls`.
    let mut working_history = {
        let mut h = history.lock().await;
        if h.is_empty() {
            h.push(ChatMessage {
                role: "system".to_string(),
                content: Some(sys_prompt.clone()),
                tool_call_id: None,
                tool_calls: None,
            });
        } else if h[0].role == "system" {
            h[0].content = Some(sys_prompt.clone());
        }
        h.clone()
    };

    let user_msg = ChatMessage {
        role: "user".to_string(),
        content: Some(user_text),
        tool_call_id: None,
        tool_calls: None,
    };
    working_history.push(user_msg.clone());

    {
        let mut h = history.lock().await;
        h.push(user_msg);
        trim_history(&mut h, MAX_HISTORY_MESSAGES);
    }

    // 2. Agent Reasoning + Tool Execution Loop (with Wrist Approval Gate)
    let tool_specs = ctx.tools.specs().await;
    let mut final_reply = String::new();
    let mut should_sleep = false;

    for _round in 0..MAX_TOOL_ROUNDS {
        let reply = tokio::select! {
            _ = cancel.cancelled() => return Ok(false),
            res = ctx.provider.chat(&working_history, &tool_specs) => res?,
        };

        match reply {
            LlmReply::Text(text) => {
                final_reply = text;
                let assistant_msg = ChatMessage {
                    role: "assistant".to_string(),
                    content: Some(final_reply.clone()),
                    tool_call_id: None,
                    tool_calls: None,
                };
                working_history.push(assistant_msg.clone());
                let mut h = history.lock().await;
                h.push(assistant_msg);
                trim_history(&mut h, MAX_HISTORY_MESSAGES);
                break;
            }
            LlmReply::ToolCalls(calls) => {
                let assistant_call_msg = ChatMessage {
                    role: "assistant".to_string(),
                    content: None,
                    tool_call_id: None,
                    tool_calls: Some(calls.clone()),
                };
                let mut round_results: Vec<ChatMessage> = Vec::with_capacity(calls.len());

                for call in calls {
                    if cancel.is_cancelled() {
                        return Ok(false);
                    }

                    let args: Value =
                        serde_json::from_str(&call.function.arguments).unwrap_or(Value::Null);
                    let is_sleep_tool = call.function.name == "go_to_sleep";
                    if is_sleep_tool {
                        should_sleep = true;
                    }
                    let risk = ctx.tools.risk_for(&call.function.name).await;
                    let task_id = format!("tsk_{}", &Uuid::new_v4().simple().to_string()[..8]);

                    if !is_sleep_tool {
                        let _ = out_tx
                            .send(OutboundFrame::Json(ServerMessage::State {
                                state: AgentState::Working,
                                label: crate::protocol::friendly_tool_label(&call.function.name),
                            }))
                            .await;
                    }

                    let _ = out_tx
                        .send(OutboundFrame::Json(ServerMessage::TaskUpdate {
                            task_id: task_id.clone(),
                            title: call.function.name.clone(),
                            step: "Executing tool...".to_string(),
                            status: "running".to_string(),
                        }))
                        .await;

                    let tool_output = if risk != RiskLevel::ReadOnly {
                        let approved = request_wrist_approval(
                            &ctx,
                            &approvals,
                            &out_tx,
                            &call.function.name,
                            &args,
                            risk,
                            &cancel,
                        )
                        .await;

                        if cancel.is_cancelled() {
                            return Ok(false);
                        }

                        if !approved {
                            let _ = out_tx
                                .send(OutboundFrame::Json(ServerMessage::TaskUpdate {
                                    task_id,
                                    title: call.function.name.clone(),
                                    step: "Denied on watch".to_string(),
                                    status: "failed".to_string(),
                                }))
                                .await;
                            "Action denied or timed out by user on smartwatch.".to_string()
                        } else {
                            execute_with_status(&ctx, &out_tx, &task_id, &call.function.name, args)
                                .await
                        }
                    } else {
                        execute_with_status(&ctx, &out_tx, &task_id, &call.function.name, args)
                            .await
                    };

                    round_results.push(ChatMessage {
                        role: "tool".to_string(),
                        content: Some(tool_output),
                        tool_call_id: Some(call.id),
                        tool_calls: None,
                    });
                }

                working_history.push(assistant_call_msg.clone());
                working_history.extend(round_results.clone());
                {
                    let mut h = history.lock().await;
                    h.push(assistant_call_msg);
                    h.extend(round_results);
                    trim_history(&mut h, MAX_HISTORY_MESSAGES);
                }
            }
        }
    }

    if final_reply.is_empty() {
        final_reply = "Done.".to_string();
    }

    debug!(turn_id = %turn_id, reply = %final_reply, "assistant reply");
    let _ = out_tx
        .send(OutboundFrame::Json(ServerMessage::Transcript {
            turn_id: turn_id.to_string(),
            role: "assistant".to_string(),
            text: final_reply.clone(),
        }))
        .await;

    // 3. Text-to-Speech + Chunked PCM Streaming to Watch Speaker
    let synth = tokio::select! {
        _ = cancel.cancelled() => return Ok(false),
        res = ctx.provider.synthesize(&final_reply) => res?,
    };

    if let Some(warning) = synth.warning {
        let _ = out_tx
            .send(OutboundFrame::Json(ServerMessage::Error { message: warning }))
            .await;
    }

    if synth.pcm_bytes.is_empty() || cancel.is_cancelled() {
        return Ok(false);
    }

    let _ = out_tx
        .send(OutboundFrame::Json(ServerMessage::State {
            state: AgentState::Speaking,
            label: "Speaking".to_string(),
        }))
        .await;
    let _ = out_tx
        .send(OutboundFrame::Json(ServerMessage::TtsStart {
            turn_id: turn_id.to_string(),
            sample_rate: synth.sample_rate,
        }))
        .await;

    for chunk in synth.pcm_bytes.chunks(PCM_CHUNK_BYTES) {
        if cancel.is_cancelled() {
            break;
        }
        if out_tx
            .send(OutboundFrame::Binary {
                generation,
                bytes: chunk.to_vec(),
            })
            .await
            .is_err()
        {
            break;
        }
    }

    if should_sleep {
        *followup_until.lock().await = None;
        let _ = out_tx
            .send(OutboundFrame::Json(ServerMessage::TtsEnd {
                turn_id: turn_id.to_string(),
                expect_followup: false,
            }))
            .await;
        let _ = out_tx
            .send(OutboundFrame::Json(ServerMessage::Sleep))
            .await;
        return Ok(false);
    }

    // Strict token-saving mode: clear any follow-up window after answering so "Hey Nori" is required next time.
    *followup_until.lock().await = None;

    let _ = out_tx
        .send(OutboundFrame::Json(ServerMessage::TtsEnd {
            turn_id: turn_id.to_string(),
            expect_followup: false,
        }))
        .await;

    Ok(false)
}

async fn execute_with_status(
    ctx: &AgentContext,
    out_tx: &mpsc::Sender<OutboundFrame>,
    task_id: &str,
    tool_name: &str,
    args: Value,
) -> String {
    match ctx.tools.execute(tool_name, args).await {
        Ok(res) => {
            let _ = out_tx
                .send(OutboundFrame::Json(ServerMessage::TaskUpdate {
                    task_id: task_id.to_string(),
                    title: tool_name.to_string(),
                    step: "Completed".to_string(),
                    status: "done".to_string(),
                }))
                .await;
            res
        }
        Err(err) => {
            let _ = out_tx
                .send(OutboundFrame::Json(ServerMessage::TaskUpdate {
                    task_id: task_id.to_string(),
                    title: tool_name.to_string(),
                    step: format!("Error: {err}"),
                    status: "failed".to_string(),
                }))
                .await;
            format!("Tool error: {err}")
        }
    }
}

async fn request_wrist_approval(
    ctx: &AgentContext,
    approvals: &ApprovalMap,
    out_tx: &mpsc::Sender<OutboundFrame>,
    tool_name: &str,
    args: &Value,
    risk: RiskLevel,
    cancel: &CancellationToken,
) -> bool {
    let approval_id = format!("apr_{}", &Uuid::new_v4().simple().to_string()[..8]);
    let (title, summary) = ctx.tools.approval_summary(tool_name, args);
    let (tx, rx) = oneshot::channel();

    {
        approvals.lock().await.insert(approval_id.clone(), tx);
    }

    let _ = out_tx
        .send(OutboundFrame::Json(ServerMessage::ApprovalRequest {
            approval_id: approval_id.clone(),
            title,
            summary,
            risk: risk.as_str().to_string(),
        }))
        .await;

    let mut expired_or_cancelled = false;
    let decision = tokio::select! {
        _ = cancel.cancelled() => {
            expired_or_cancelled = true;
            false
        }
        res = tokio::time::timeout(ctx.approval_timeout, rx) => {
            match res {
                Ok(Ok(approved)) => approved,
                _ => {
                    expired_or_cancelled = true;
                    false
                }
            }
        }
    };

    approvals.lock().await.remove(&approval_id);

    if expired_or_cancelled {
        let _ = out_tx
            .send(OutboundFrame::Json(ServerMessage::ApprovalExpired {
                approval_id,
            }))
            .await;
    }

    decision
}

/// Trims conversation history while ALWAYS starting the retained window on a `role == "user"`
/// boundary so we never orphan a `role == "tool"` message or split a tool-call round.
pub fn trim_history(history: &mut Vec<ChatMessage>, max_non_system: usize) {
    let has_system = history.first().map(|m| m.role == "system").unwrap_or(false);
    let start_offset = usize::from(has_system);

    if history.len() <= max_non_system + start_offset {
        return;
    }

    let min_keep_idx = history.len().saturating_sub(max_non_system);

    let cut_idx = (min_keep_idx..history.len())
        .find(|&i| history[i].role == "user")
        .or_else(|| {
            (start_offset..min_keep_idx)
                .rev()
                .find(|&i| history[i].role == "user")
        });

    let Some(cut_idx) = cut_idx else {
        return;
    };

    if cut_idx <= start_offset {
        return;
    }

    let system = if has_system {
        Some(history[0].clone())
    } else {
        None
    };
    let tail: Vec<ChatMessage> = history.drain(cut_idx..).collect();
    history.clear();
    if let Some(sys) = system {
        history.push(sys);
    }
    history.extend(tail);
}

/// Scrubs any forgotten memory IDs or phrases from active conversation history
/// (preserving OpenAI tool_call/tool message structure by redacting content in-place).
pub fn scrub_forgotten_from_history(
    history: &mut [ChatMessage],
    ids: &[String],
    phrases: &[String],
) -> usize {
    let lowered_ids: Vec<String> = ids
        .iter()
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let lowered_phrases: Vec<String> = phrases
        .iter()
        .map(|s| s.trim().to_lowercase())
        .filter(|s| s.chars().count() >= 4)
        .collect();

    if lowered_ids.is_empty() && lowered_phrases.is_empty() {
        return 0;
    }

    let mut scrubbed = 0usize;
    for msg in history.iter_mut() {
        if msg.role == "system" {
            continue;
        }
        let Some(ref content) = msg.content else {
            continue;
        };
        let lower = content.to_lowercase();
        let matched = lowered_ids.iter().any(|id| lower.contains(id))
            || lowered_phrases.iter().any(|p| lower.contains(p));
        if matched {
            msg.content = Some("[Forgotten by user]".to_string());
            scrubbed += 1;
        }
    }
    scrubbed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::{SynthesizedAudio, ToolCall, ToolCallFunction, ToolSpec};
    use async_trait::async_trait;

    fn msg(role: &str) -> ChatMessage {
        ChatMessage {
            role: role.to_string(),
            content: Some(format!("{role} content")),
            tool_call_id: (role == "tool").then(|| "call_1".to_string()),
            tool_calls: None,
        }
    }

    fn assistant_with_calls(ids: &[&str]) -> ChatMessage {
        ChatMessage {
            role: "assistant".to_string(),
            content: None,
            tool_call_id: None,
            tool_calls: Some(
                ids.iter()
                    .map(|id| ToolCall {
                        id: (*id).to_string(),
                        kind: "function".to_string(),
                        function: ToolCallFunction {
                            name: "get_current_time".to_string(),
                            arguments: "{}".to_string(),
                        },
                    })
                    .collect(),
            ),
        }
    }

    #[test]
    fn wake_word_matching_and_stripping() {
        let words = vec![
            "hey nori".to_string(),
            "nori".to_string(),
            "norie".to_string(),
        ];
        assert_eq!(
            extract_wake_command("Hey Nori, what time is it?", &words),
            WakeMatch::Command("what time is it?".to_string())
        );
        assert_eq!(
            extract_wake_command("Hey Nori!", &words),
            WakeMatch::WakeOnly
        );
        assert_eq!(
            extract_wake_command("Norie tell me a joke", &words),
            WakeMatch::Command("tell me a joke".to_string())
        );
        assert_eq!(
            extract_wake_command("Bye bye Nori!", &words),
            WakeMatch::Command("Bye bye".to_string())
        );
        assert_eq!(
            extract_wake_command("Bye bye!", &words),
            WakeMatch::Command("Bye bye!".to_string())
        );
        assert_eq!(
            extract_wake_command("Goodnight Nori", &words),
            WakeMatch::Command("Goodnight".to_string())
        );
        assert_eq!(
            extract_wake_command("stop ignoring me please", &words),
            WakeMatch::Ignored
        );
        assert_eq!(
            extract_wake_command("just random background TV chatter", &words),
            WakeMatch::Ignored
        );
    }

    #[test]
    fn companion_spec_routes_pip_voice_and_wake_words() {
        let defaults = vec!["hey nori".to_string(), "nori".to_string()];
        let pip = companion_spec("pip", &defaults);
        assert_eq!(pip.id, "pip");
        assert_eq!(pip.name, "Pip");
        assert_eq!(pip.voice_override, Some("ash"));
        assert_eq!(
            extract_wake_command("Hey Pip, what time is it?", &pip.wake_words),
            WakeMatch::Command("what time is it?".to_string())
        );
        assert_eq!(
            extract_wake_command("Bye bye Pip!", &pip.wake_words),
            WakeMatch::Command("Bye bye".to_string())
        );
        assert_eq!(
            extract_wake_command("Hey Nori, tell me a joke", &pip.wake_words),
            WakeMatch::Ignored
        );
    }

    #[test]
    fn trim_history_never_orphans_tool_message() {
        let mut h = vec![msg("system")];
        for _ in 0..3 {
            h.push(msg("user"));
            h.push(assistant_with_calls(&["c1"]));
            h.push(msg("tool"));
            h.push(msg("assistant"));
        }
        h.push(msg("user"));
        for _ in 0..2 {
            h.push(msg("user"));
            h.push(assistant_with_calls(&["c2"]));
            h.push(msg("tool"));
            h.push(msg("assistant"));
        }

        trim_history(&mut h, 16);

        assert_eq!(h[0].role, "system");
        assert_eq!(h[1].role, "user", "trimmed window must start on a user turn");
        for i in 1..h.len() {
            if h[i].role == "tool" {
                assert!(
                    h[i - 1].role == "assistant" && h[i - 1].tool_calls.is_some()
                        || h[i - 1].role == "tool",
                    "tool message at index {i} must follow assistant(tool_calls) or tool"
                );
            }
        }
    }

    struct TwoCallCancelProvider;

    #[async_trait]
    impl VoiceAgentProvider for TwoCallCancelProvider {
        async fn transcribe(&self, _pcm: &[u8]) -> Result<String> {
            Ok("run two actions".to_string())
        }

        async fn chat(&self, _messages: &[ChatMessage], _tools: &[ToolSpec]) -> Result<LlmReply> {
            Ok(LlmReply::ToolCalls(vec![
                ToolCall {
                    id: "call_a".to_string(),
                    kind: "function".to_string(),
                    function: ToolCallFunction {
                        name: "demo_sensitive_action".to_string(),
                        arguments: r#"{"action":"A","target":"X"}"#.to_string(),
                    },
                },
                ToolCall {
                    id: "call_b".to_string(),
                    kind: "function".to_string(),
                    function: ToolCallFunction {
                        name: "demo_sensitive_action".to_string(),
                        arguments: r#"{"action":"B","target":"Y"}"#.to_string(),
                    },
                },
            ]))
        }

        async fn synthesize(&self, _text: &str) -> Result<SynthesizedAudio> {
            Ok(SynthesizedAudio {
                sample_rate: 16_000,
                pcm_bytes: vec![],
                warning: None,
            })
        }
    }

    #[tokio::test]
    async fn cancel_mid_tool_round_never_leaves_unanswered_tool_calls() {
        let tools = Arc::new(ToolRegistry::new(vec![], None, true).await);
        let memory = Arc::new(MemoryStore::open_in_memory().unwrap());
        let ctx = Arc::new(AgentContext {
            provider: Arc::new(TwoCallCancelProvider),
            tools,
            memory,
            approval_timeout: Duration::from_secs(5),
            wake_words: vec!["nori".to_string()],
            cached_wake_audio: Mutex::new(None),
        });
        let history = Arc::new(Mutex::new(Vec::new()));
        let approvals: ApprovalMap = Arc::new(Mutex::new(HashMap::new()));
        let followup_until: FollowupDeadline = Arc::new(Mutex::new(None));
        let (out_tx, mut out_rx) = mpsc::channel(32);
        let cancel = CancellationToken::new();

        let turn_handle = tokio::spawn(run_turn(
            ctx,
            history.clone(),
            approvals,
            followup_until,
            out_tx,
            "t_cancel".to_string(),
            1,
            false,
            None,
            Some("run two actions".to_string()),
            cancel.clone(),
        ));

        while let Some(frame) = out_rx.recv().await {
            if let OutboundFrame::Json(ServerMessage::ApprovalRequest { .. }) = frame {
                cancel.cancel();
                break;
            }
        }
        turn_handle.await.unwrap();

        let h = history.lock().await;
        assert!(
            h.iter().all(|m| m.tool_calls.is_none()),
            "cancelled partial tool round must not commit unanswered tool_calls"
        );
    }

    #[test]
    fn regression_forgotten_memory_is_scrubbed_from_live_history() {
        let mut h = vec![
            ChatMessage {
                role: "system".into(),
                content: Some("system".into()),
                tool_call_id: None,
                tool_calls: None,
            },
            ChatMessage {
                role: "user".into(),
                content: Some("What is my secret code?".into()),
                tool_call_id: None,
                tool_calls: None,
            },
            ChatMessage {
                role: "tool".into(),
                content: Some("- [identity · explicit · id=mem_deadbeef] My safe code is 994411".into()),
                tool_call_id: Some("call_1".into()),
                tool_calls: None,
            },
            ChatMessage {
                role: "assistant".into(),
                content: Some("Your safe code is 994411.".into()),
                tool_call_id: None,
                tool_calls: None,
            },
        ];

        let n = scrub_forgotten_from_history(
            &mut h,
            &["mem_deadbeef".into()],
            &["My safe code is 994411".into()],
        );
        assert!(n >= 1);
        assert!(
            h[2].content.as_deref() == Some("[Forgotten by user]"),
            "tool result containing deleted memory must be scrubbed"
        );
        assert!(
            !h[2].content.as_deref().unwrap_or("").contains("994411"),
            "deleted memory must not remain in tool output"
        );
    }
}
