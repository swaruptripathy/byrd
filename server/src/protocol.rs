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

/// Converts a raw internal or MCP tool name (e.g. `mcp_gmail_list_messages`,
/// `get_weather`, `mcp_github_list_pull_requests`) into a short, human-friendly
/// status pill label for the watch screen.
pub fn friendly_tool_label(tool_name: &str) -> String {
    let lower = tool_name.trim().to_ascii_lowercase();
    if lower.contains("weather") || lower.contains("forecast") || lower.contains("rain") {
        return "Checking Weather…".to_string();
    }
    if lower.contains("gmail")
        || lower.contains("mail")
        || lower.contains("inbox")
        || lower.contains("email")
    {
        return "Checking Mail…".to_string();
    }
    if lower.contains("calendar") || lower.contains("event") || lower.contains("schedule") {
        return "Checking Calendar…".to_string();
    }
    if lower.contains("github") || lower.contains("pull_request") || lower.contains("_pr") {
        return "Checking GitHub…".to_string();
    }
    if lower.contains("memory")
        || lower.contains("remember")
        || lower.contains("recall")
        || lower.contains("forget")
    {
        return "Checking Memory…".to_string();
    }
    if lower.contains("note") || lower.contains("reminder") {
        return "Checking Notes…".to_string();
    }
    if let Some(rest) = lower.strip_prefix("mcp_") {
        if let Some(service) = rest.split('_').next().filter(|s| !s.is_empty()) {
            let mut chars = service.chars();
            if let Some(first) = chars.next() {
                let titled = format!("{}{}", first.to_ascii_uppercase(), chars.as_str());
                return format!("Checking {titled}…");
            }
        }
    }
    "Working…".to_string()
}

#[cfg(test)]
mod tests {
    use super::friendly_tool_label;

    #[test]
    fn maps_tool_names_to_watch_friendly_labels() {
        assert_eq!(friendly_tool_label("get_weather"), "Checking Weather…");
        assert_eq!(
            friendly_tool_label("mcp_gmail_search_messages"),
            "Checking Mail…"
        );
        assert_eq!(
            friendly_tool_label("mcp_gcal_list_calendar_events"),
            "Checking Calendar…"
        );
        assert_eq!(
            friendly_tool_label("mcp_github_list_pull_requests"),
            "Checking GitHub…"
        );
        assert_eq!(friendly_tool_label("recall_memory"), "Checking Memory…");
        assert_eq!(
            friendly_tool_label("mcp_notion_search_pages"),
            "Checking Notion…"
        );
        assert_eq!(friendly_tool_label("get_time"), "Working…");
    }
}
