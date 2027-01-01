use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    Hello {
        device_id: String,
        model: String,
        sdk_int: u32,
        #[serde(default = "default_sample_rate")]
        sample_rate: u32,
    },
    AudioStart {
        turn_id: String,
        #[serde(default)]
        hands_free: bool,
    },
    AudioEnd {
        turn_id: String,
        #[serde(default)]
        hands_free: bool,
    },
    TextInput {
        turn_id: String,
        text: String,
    },
    Cancel {
        #[serde(default)]
        turn_id: Option<String>,
    },
    ApprovalDecision {
        approval_id: String,
        approved: bool,
    },
    GetIntegrations,
    SetIntegration {
        id: String,
        enabled: bool,
    },
    GetSetupQr {
        /// Base HTTP URL derived by the watch from its configured WebSocket URL (e.g. http://192.168.1.42:8787)
        base_url: String,
    },
    SetCompanion {
        /// Active Byrd companion id: "nori", "pip", or "oona"
        companion: String,
    },
    Ping {
        ts: u64,
    },
}

fn default_sample_rate() -> u32 {
    16_000
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    State {
        state: AgentState,
        label: String,
    },
    Transcript {
        turn_id: String,
        role: String,
        text: String,
    },
    TtsStart {
        turn_id: String,
        sample_rate: u32,
    },
    TtsEnd {
        turn_id: String,
        /// When true, the watch enters a short follow-up listening window without requiring the wake word.
        #[serde(default)]
        expect_followup: bool,
    },
    WakeAck {
        turn_id: String,
    },
    IntegrationsList {
        items: Vec<IntegrationItem>,
    },
    SetupQr {
        url: String,
        rows: Vec<String>,
    },
    Sleep,
    TaskUpdate {
        task_id: String,
        title: String,
        step: String,
        status: String,
    },
    ApprovalRequest {
        approval_id: String,
        title: String,
        summary: String,
        risk: String,
    },
    ApprovalExpired {
        approval_id: String,
    },
    Error {
        message: String,
    },
    Pong {
        ts: u64,
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct IntegrationItem {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub enabled: bool,
    pub connected: bool,
    pub tool_count: usize,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    Idle,
    Listening,
    Thinking,
    Speaking,
    Working,
}
