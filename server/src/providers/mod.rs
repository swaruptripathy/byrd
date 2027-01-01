pub mod mock;
pub mod openai_compat;

use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub function: ToolCallFunction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCallFunction {
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Debug, Clone)]
pub enum LlmReply {
    Text(String),
    ToolCalls(Vec<ToolCall>),
}

#[derive(Debug, Clone)]
pub struct SynthesizedAudio {
    pub sample_rate: u32,
    pub pcm_bytes: Vec<u8>,
    /// Non-fatal notice if TTS fell back (e.g., to a chime or text-only).
    pub warning: Option<String>,
}

#[async_trait]
pub trait VoiceAgentProvider: Send + Sync {
    async fn transcribe(&self, pcm_16k_mono: &[u8]) -> Result<String>;
    async fn chat(&self, messages: &[ChatMessage], tools: &[ToolSpec]) -> Result<LlmReply>;
    async fn synthesize(&self, text: &str) -> Result<SynthesizedAudio>;
}

/// Wraps raw 16-bit signed little-endian mono PCM into a minimal 44-byte WAV container in memory.
pub fn pcm_to_wav(pcm: &[u8], sample_rate: u32) -> Vec<u8> {
    let num_channels: u16 = 1;
    let bits_per_sample: u16 = 16;
    let byte_rate: u32 = sample_rate * (num_channels as u32) * (bits_per_sample as u32) / 8;
    let block_align: u16 = num_channels * bits_per_sample / 8;
    let data_size: u32 = pcm.len() as u32;
    let riff_chunk_size: u32 = 36 + data_size;

    let mut wav = Vec::with_capacity(44 + pcm.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&riff_chunk_size.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&num_channels.to_le_bytes());
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&block_align.to_le_bytes());
    wav.extend_from_slice(&bits_per_sample.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_size.to_le_bytes());
    wav.extend_from_slice(pcm);
    wav
}

/// Generates a short pleasant confirmation chime (16 kHz 16-bit mono PCM) for mock mode or fallback.
pub fn generate_chime_pcm(sample_rate: u32) -> Vec<u8> {
    let notes = [(587.33_f32, 0.10_f32), (880.0_f32, 0.16_f32)];
    let mut out = Vec::new();
    for (freq, secs) in notes {
        let count = (sample_rate as f32 * secs) as usize;
        for i in 0..count {
            let t = i as f32 / sample_rate as f32;
            let env = (1.0 - (i as f32 / count as f32)).clamp(0.0, 1.0);
            let sample = (2.0 * std::f32::consts::PI * freq * t).sin() * env * 0.25;
            let s16 = (sample * i16::MAX as f32) as i16;
            out.extend_from_slice(&s16.to_le_bytes());
        }
    }
    out
}
