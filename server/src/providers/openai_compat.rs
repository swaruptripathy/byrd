use crate::config::Config;
use crate::providers::{
    generate_chime_pcm, pcm_to_wav, ChatMessage, LlmReply, SynthesizedAudio, ToolCall, ToolSpec,
    VoiceAgentProvider,
};
use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use reqwest::multipart::{Form, Part};
use serde::Deserialize;
use serde_json::json;
use std::time::Duration;
use tracing::warn;

/// Model-agnostic OpenAI-compatible provider.
/// Works with OpenAI, Gemini OpenAI-compat, OpenRouter, Groq, DeepSeek, or local Ollama
/// (for LLM-only hosts like Ollama, configure STT_BASE_URL and TTS_BASE_URL separately).
pub struct OpenAiCompatProvider {
    client: reqwest::Client,
    config: Config,
}

impl OpenAiCompatProvider {
    pub fn new(config: Config) -> Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(config.request_timeout_secs))
            .connect_timeout(Duration::from_secs(5))
            .build()
            .context("failed to build reqwest client")?;

        Ok(Self { client, config })
    }
}

#[derive(Deserialize)]
struct TranscriptionResponse {
    text: String,
}

#[derive(Deserialize)]
struct ChatCompletionResponse {
    choices: Vec<ChatChoice>,
}

#[derive(Deserialize)]
struct ChatChoice {
    message: ChatChoiceMessage,
}

#[derive(Deserialize)]
struct ChatChoiceMessage {
    content: Option<String>,
    tool_calls: Option<Vec<ToolCall>>,
}

#[async_trait]
impl VoiceAgentProvider for OpenAiCompatProvider {
    async fn transcribe(&self, pcm_16k_mono: &[u8]) -> Result<String> {
        let wav = pcm_to_wav(pcm_16k_mono, 16_000);
        let part = Part::bytes(wav)
            .file_name("watch.wav")
            .mime_str("audio/wav")?;

        let form = Form::new()
            .text("model", self.config.stt_model.clone())
            .text(
                "prompt",
                "Hey Nori! Nori is my Byrd smartwatch AI companion.",
            )
            .part("file", part);

        let url = format!("{}/audio/transcriptions", self.config.stt_base_url);
        let mut req = self.client.post(url).multipart(form);
        if !self.config.stt_api_key.is_empty() {
            req = req.bearer_auth(&self.config.stt_api_key);
        }

        let resp = req.send().await.context("STT request failed")?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(anyhow!("STT HTTP {status}: {body}"));
        }

        let parsed: TranscriptionResponse = resp.json().await.context("invalid STT JSON")?;
        Ok(parsed.text.trim().to_string())
    }

    async fn chat(&self, messages: &[ChatMessage], tools: &[ToolSpec]) -> Result<LlmReply> {
        let url = format!("{}/chat/completions", self.config.llm_base_url);

        let mut payload = json!({
            "model": self.config.llm_model,
            "messages": messages,
            "temperature": 0.4,
        });

        if !tools.is_empty() {
            let formatted_tools: Vec<_> = tools
                .iter()
                .map(|t| {
                    json!({
                        "type": "function",
                        "function": {
                            "name": t.name,
                            "description": t.description,
                            "parameters": t.parameters,
                        }
                    })
                })
                .collect();
            payload["tools"] = json!(formatted_tools);
        }

        let mut req = self.client.post(url).json(&payload);
        if !self.config.llm_api_key.is_empty() {
            req = req.bearer_auth(&self.config.llm_api_key);
        }

        let resp = req.send().await.context("LLM request failed")?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(anyhow!("LLM HTTP {status}: {body}"));
        }

        let parsed: ChatCompletionResponse = resp.json().await.context("invalid LLM JSON")?;
        let choice = parsed
            .choices
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("LLM returned no choices"))?;

        if let Some(calls) = choice.message.tool_calls {
            if !calls.is_empty() {
                return Ok(LlmReply::ToolCalls(calls));
            }
        }

        Ok(LlmReply::Text(
            choice.message.content.unwrap_or_default().trim().to_string(),
        ))
    }

    async fn synthesize(&self, text: &str) -> Result<SynthesizedAudio> {
        if text.trim().is_empty() {
            return Ok(SynthesizedAudio {
                sample_rate: 16_000,
                pcm_bytes: Vec::new(),
                warning: None,
            });
        }

        let url = format!("{}/audio/speech", self.config.tts_base_url);
        let payload = json!({
            "model": self.config.tts_model,
            "voice": self.config.tts_voice,
            "input": text,
            "response_format": "pcm"
        });

        let mut req = self.client.post(url).json(&payload);
        if !self.config.tts_api_key.is_empty() {
            req = req.bearer_auth(&self.config.tts_api_key);
        }

        let resp = match req.send().await {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                let status = r.status();
                warn!("TTS HTTP {status} — falling back to chime + text notice");
                return Ok(SynthesizedAudio {
                    sample_rate: 16_000,
                    pcm_bytes: generate_chime_pcm(16_000),
                    warning: Some(format!("Voice synthesis failed (HTTP {status}); showing text")),
                });
            }
            Err(err) => {
                warn!("TTS error ({err}) — falling back to chime + text notice");
                return Ok(SynthesizedAudio {
                    sample_rate: 16_000,
                    pcm_bytes: generate_chime_pcm(16_000),
                    warning: Some("Voice synthesis unavailable; showing text".to_string()),
                });
            }
        };

        let bytes = resp.bytes().await.context("failed reading TTS audio")?.to_vec();
        Ok(SynthesizedAudio {
            sample_rate: self.config.tts_sample_rate,
            pcm_bytes: bytes,
            warning: None,
        })
    }
}
