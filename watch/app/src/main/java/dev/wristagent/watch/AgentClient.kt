package dev.wristagent.watch

import android.os.Build
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okio.ByteString
import okio.ByteString.Companion.toByteString
import org.json.JSONObject
import java.util.concurrent.TimeUnit

class AgentClient(
    private val deviceId: String,
    private val listener: Listener
) {
    interface Listener {
        fun onConnected()
        fun onDisconnected(reason: String)
        fun onState(state: VisualState, label: String)
        fun onWakeAck()
        fun onSleep()
        fun onIntegrationsList(items: List<IntegrationStatus>)
        fun onSetupQr(url: String, rows: List<String>)
        fun onTranscript(role: String, text: String)
        fun onTtsStart(sampleRate: Int)
        fun onTtsAudio(pcm: ByteArray)
        fun onTtsEnd(expectFollowup: Boolean)
        fun onTaskUpdate(title: String, step: String, status: String)
        fun onApprovalRequest(prompt: ApprovalPrompt)
        fun onApprovalExpired(approvalId: String)
        fun onError(message: String)
    }

    private val httpClient = OkHttpClient.Builder()
        .pingInterval(20, TimeUnit.SECONDS)
        .connectTimeout(6, TimeUnit.SECONDS)
        .readTimeout(0, TimeUnit.MILLISECONDS)
        .build()

    @Volatile
    private var socket: WebSocket? = null

    fun connect(url: String, authToken: String = "") {
        disconnect()
        val request = try {
            val builder = Request.Builder().url(url)
            if (authToken.isNotBlank()) {
                builder.header("Authorization", "Bearer ${authToken.trim()}")
            }
            builder.build()
        } catch (_: Exception) {
            listener.onDisconnected("Invalid URL")
            return
        }

        socket = httpClient.newWebSocket(request, object : WebSocketListener() {
            override fun onOpen(webSocket: WebSocket, response: Response) {
                if (webSocket !== socket) return
                webSocket.send(
                    Protocol.hello(
                        deviceId = deviceId,
                        model = Build.MODEL ?: "AndroidWatch",
                        sdkInt = Build.VERSION.SDK_INT,
                        sampleRate = AudioEngine.CAPTURE_SAMPLE_RATE
                    )
                )
                listener.onConnected()
            }

            override fun onMessage(webSocket: WebSocket, text: String) {
                if (webSocket !== socket) return
                handleJson(text)
            }

            override fun onMessage(webSocket: WebSocket, bytes: ByteString) {
                if (webSocket !== socket) return
                listener.onTtsAudio(bytes.toByteArray())
            }

            override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
                webSocket.close(1000, null)
                if (webSocket !== socket) return
                socket = null
                listener.onDisconnected(reason.ifEmpty { "Closed ($code)" })
            }

            override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) {
                if (webSocket !== socket) return
                socket = null
                val msg = if (response?.code == 401) {
                    "Unauthorized (check token)"
                } else {
                    t.message ?: "Connection failed"
                }
                listener.onDisconnected(msg)
            }
        })
    }

    fun disconnect() {
        val old = socket
        socket = null
        old?.close(1000, "client disconnect")
    }

    fun sendText(json: String): Boolean = socket?.send(json) == true

    fun sendAudioChunk(pcm: ByteArray): Boolean = socket?.send(pcm.toByteString()) == true

    private fun handleJson(raw: String) {
        val obj = try {
            JSONObject(raw)
        } catch (_: Exception) {
            return
        }

        when (obj.optString("type")) {
            "state" -> {
                val st = when (obj.optString("state")) {
                    "listening" -> VisualState.LISTENING
                    "thinking" -> VisualState.THINKING
                    "working" -> VisualState.WORKING
                    "speaking" -> VisualState.SPEAKING
                    else -> VisualState.IDLE
                }
                listener.onState(st, obj.optString("label", "Ready"))
            }
            "wake_ack" -> {
                listener.onWakeAck()
            }
            "sleep" -> {
                listener.onSleep()
            }
            "integrations_list" -> {
                val arr = obj.optJSONArray("items")
                val list = mutableListOf<IntegrationStatus>()
                if (arr != null) {
                    for (i in 0 until arr.length()) {
                        val item = arr.optJSONObject(i) ?: continue
                        list.add(
                            IntegrationStatus(
                                id = item.optString("id"),
                                name = item.optString("name"),
                                kind = item.optString("kind"),
                                enabled = item.optBoolean("enabled", false),
                                connected = item.optBoolean("connected", false),
                                toolCount = item.optInt("tool_count", 0),
                                detail = item.optString("detail", "")
                            )
                        )
                    }
                }
                listener.onIntegrationsList(list)
            }
            "setup_qr" -> {
                val url = obj.optString("url")
                val arr = obj.optJSONArray("rows")
                val rows = mutableListOf<String>()
                if (arr != null) {
                    for (i in 0 until arr.length()) {
                        rows.add(arr.optString(i))
                    }
                }
                if (rows.isNotEmpty()) {
                    listener.onSetupQr(url, rows)
                }
            }
            "transcript" -> {
                listener.onTranscript(
                    role = obj.optString("role"),
                    text = obj.optString("text")
                )
            }
            "tts_start" -> {
                listener.onTtsStart(obj.optInt("sample_rate", 24_000))
            }
            "tts_end" -> {
                listener.onTtsEnd(obj.optBoolean("expect_followup", false))
            }
            "task_update" -> {
                listener.onTaskUpdate(
                    title = obj.optString("title"),
                    step = obj.optString("step"),
                    status = obj.optString("status")
                )
            }
            "approval_request" -> {
                listener.onApprovalRequest(
                    ApprovalPrompt(
                        approvalId = obj.optString("approval_id"),
                        title = obj.optString("title"),
                        summary = obj.optString("summary"),
                        risk = obj.optString("risk", "medium")
                    )
                )
            }
            "approval_expired" -> {
                listener.onApprovalExpired(obj.optString("approval_id"))
            }
            "error" -> {
                listener.onError(obj.optString("message", "Unknown server error"))
            }
        }
    }
}
