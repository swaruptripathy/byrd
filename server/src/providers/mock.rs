use crate::providers::{
    generate_chime_pcm, ChatMessage, LlmReply, SynthesizedAudio, ToolCall, ToolCallFunction,
    ToolSpec, VoiceAgentProvider,
};
use anyhow::Result;
use async_trait::async_trait;
use uuid::Uuid;

/// Zero-API-key mock provider so you can verify watch mic, speaker, Wi-Fi latency,
/// and wrist Approve/Deny vibration cards immediately on Day 1.
pub struct MockProvider;

#[async_trait]
impl VoiceAgentProvider for MockProvider {
    async fn transcribe(&self, pcm_16k_mono: &[u8]) -> Result<String> {
        let duration_secs = pcm_16k_mono.len() as f32 / (16_000.0 * 2.0);
        if duration_secs > 2.0 {
            Ok(format!(
                "Demo voice command ({:.1}s captured) — trigger approval check",
                duration_secs
            ))
        } else {
            Ok(format!(
                "Hello from watch ({:.1}s audio captured)",
                duration_secs
            ))
        }
    }

    async fn chat(&self, messages: &[ChatMessage], _tools: &[ToolSpec]) -> Result<LlmReply> {
        let last = messages
            .iter()
            .rev()
            .find(|m| m.role == "user" || m.role == "tool");

        if let Some(msg) = last {
            if msg.role == "tool" {
                let result = msg.content.clone().unwrap_or_default();
                return Ok(LlmReply::Text(format!("Done! Tool result: {result}")));
            }

            let text = msg.content.clone().unwrap_or_default().to_lowercase();
            if text.contains("approval") || text.contains("email") || text.contains("send") {
                return Ok(LlmReply::ToolCalls(vec![ToolCall {
                    id: format!("call_{}", Uuid::new_v4().simple()),
                    kind: "function".to_string(),
                    function: ToolCallFunction {
                        name: "demo_sensitive_action".to_string(),
                        arguments: serde_json::json!({
                            "action": "Send summary email",
                            "target": "you@example.com"
                        })
                        .to_string(),
                    },
                }]));
            }
            if text.contains("time") {
                return Ok(LlmReply::ToolCalls(vec![ToolCall {
                    id: format!("call_{}", Uuid::new_v4().simple()),
                    kind: "function".to_string(),
                    function: ToolCallFunction {
                        name: "get_current_time".to_string(),
                        arguments: "{}".to_string(),
                    },
                }]));
            }
        }

        Ok(LlmReply::Text(
            "Mock mode active! Mic and speaker work. Speak >2s to test a wrist approval card, or set PROVIDER=openai_compat in .env."
                .to_string(),
        ))
    }

    async fn synthesize(&self, _text: &str) -> Result<SynthesizedAudio> {
        Ok(SynthesizedAudio {
            sample_rate: 16_000,
            pcm_bytes: generate_chime_pcm(16_000),
            warning: None,
        })
    }
}
