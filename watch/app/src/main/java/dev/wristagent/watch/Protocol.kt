package dev.wristagent.watch

import org.json.JSONObject

enum class VisualState {
    DISCONNECTED,
    IDLE,
    LISTENING,
    THINKING,
    WORKING,
    SPEAKING,
    APPROVAL
}

data class ApprovalPrompt(
    val approvalId: String,
    val title: String,
    val summary: String,
    val risk: String
)

data class IntegrationStatus(
    val id: String,
    val name: String,
    val kind: String,
    val enabled: Boolean,
    val connected: Boolean,
    val toolCount: Int,
    val detail: String
)

object Protocol {
    fun hello(deviceId: String, model: String, sdkInt: Int, sampleRate: Int = 16000): String =
        JSONObject()
            .put("type", "hello")
            .put("device_id", deviceId)
            .put("model", model)
            .put("sdk_int", sdkInt)
            .put("sample_rate", sampleRate)
            .toString()

    fun audioStart(turnId: String, handsFree: Boolean = false): String =
        JSONObject()
            .put("type", "audio_start")
            .put("turn_id", turnId)
            .put("hands_free", handsFree)
            .toString()

    fun audioEnd(turnId: String, handsFree: Boolean = false): String =
        JSONObject()
            .put("type", "audio_end")
            .put("turn_id", turnId)
            .put("hands_free", handsFree)
            .toString()

    fun cancel(turnId: String? = null): String =
        JSONObject()
            .put("type", "cancel")
            .apply { if (turnId != null) put("turn_id", turnId) }
            .toString()

    fun approvalDecision(approvalId: String, approved: Boolean): String =
        JSONObject()
            .put("type", "approval_decision")
            .put("approval_id", approvalId)
            .put("approved", approved)
            .toString()

    fun getIntegrations(): String =
        JSONObject()
            .put("type", "get_integrations")
            .toString()

    fun setIntegration(id: String, enabled: Boolean): String =
        JSONObject()
            .put("type", "set_integration")
            .put("id", id)
            .put("enabled", enabled)
            .toString()

    fun getSetupQr(baseUrl: String): String =
        JSONObject()
            .put("type", "get_setup_qr")
            .put("base_url", baseUrl)
            .toString()

    fun setCompanion(companion: String): String =
        JSONObject()
            .put("type", "set_companion")
            .put("companion", companion)
            .toString()
}
