package dev.wristagent.watch

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.graphics.Color
import android.os.BatteryManager
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.os.VibrationEffect
import android.os.Vibrator
import android.view.GestureDetector
import android.view.MotionEvent
import android.view.View
import android.view.WindowManager
import android.view.inputmethod.InputMethodManager
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.Switch
import android.widget.TextView
import java.util.UUID
import kotlin.math.abs

class MainActivity : Activity(), AgentClient.Listener {

    companion object {
        private const val PREFS_NAME = "wrist_agent_prefs"
        private const val KEY_SERVER_URL = "server_url"
        private const val KEY_AUTH_TOKEN = "auth_token"
        private const val KEY_HANDS_FREE = "hands_free_enabled"
        private const val KEY_COMPANION = "active_companion"
        private const val KEY_POWER_MODE = "power_mode"
        private const val DEFAULT_URL = "ws://192.168.0.100:8787/ws"
        private const val REQ_AUDIO_PERMISSION = 1001
        private const val APPROVAL_FALLBACK_TIMEOUT_MS = 65_000L
        private const val TOAST_AUTO_HIDE_MS = 2_400L
        private const val ECHO_COOLDOWN_MS = 750L
        private const val FOLLOWUP_VISUAL_MS = 14_000L
        private const val SWIPE_THRESHOLD_PX = 70f
        private const val SWIPE_VELOCITY_THRESHOLD = 120f

        // Adaptive power state thresholds
        private const val AUTO_RESTING_MS = 20_000L
        private const val AUTO_SLEEP_MS = 60_000L
        private const val SAVER_RESTING_MS = 12_000L
        private const val SAVER_SLEEP_MS = 25_000L
        private const val DESK_DIM_MS = 30_000L
        private const val LOW_BATTERY_PCT = 15
        private const val POWER_TICK_MS = 2_000L
    }

    private enum class PowerMode(
        val id: String,
        val badge: String,
        val summary: String,
        val color: Int
    ) {
        AUTO("auto", "AUTO", "Desk on charger · Sleep 60s", Color.rgb(56, 189, 248)),
        ALWAYS_READY("always_ready", "READY", "Voice wake on · Dim idle", Color.rgb(52, 211, 153)),
        BATTERY_SAVER("battery_saver", "SAVER", "Tap to talk · Sleep 25s", Color.rgb(251, 191, 36));

        companion object {
            fun fromId(id: String?): PowerMode =
                values().firstOrNull { it.id.equals(id, ignoreCase = true) } ?: AUTO
        }
    }

    private enum class PowerState {
        ACTIVE,
        WARM_IDLE,
        RESTING,
        SLEEPING,
        DESK_CHARGING
    }

    private lateinit var avatarView: AvatarView
    private lateinit var companionVideoView: CompanionVideoView
    private lateinit var offlineDot: View
    private lateinit var workingPill: TextView
    private lateinit var toastPill: TextView

    // Custom pure-AMOLED Settings sheet
    private lateinit var settingsOverlay: ScrollView
    private lateinit var settingsStatusBadge: TextView
    private lateinit var handsFreeRow: LinearLayout
    private lateinit var settingsHandsFreeSwitch: Switch
    private lateinit var powerModeRow: LinearLayout
    private lateinit var settingsPowerSummary: TextView
    private lateinit var settingsPowerBadge: TextView
    private lateinit var integrationsContainer: LinearLayout
    private lateinit var openQrButton: Button
    private lateinit var settingsUrlInput: EditText
    private lateinit var settingsTokenInput: EditText
    private lateinit var settingsSaveButton: Button
    private lateinit var settingsCloseButton: Button

    // QR Phone Setup overlay
    private lateinit var qrOverlay: LinearLayout
    private lateinit var qrCodeView: QrCodeView
    private lateinit var qrUrlText: TextView
    private lateinit var qrCloseButton: Button

    // 1-Tap Approval overlay
    private lateinit var approvalOverlay: LinearLayout
    private lateinit var approvalTitle: TextView
    private lateinit var approvalSummary: TextView
    private lateinit var approvalRiskBadge: TextView
    private lateinit var approveButton: Button
    private lateinit var denyButton: Button

    private val mainHandler = Handler(Looper.getMainLooper())
    private val audioEngine = AudioEngine()
    private lateinit var client: AgentClient

    @Volatile private var isConnected = false
    @Volatile private var isManualListening = false
    @Volatile private var isFollowupActive = false
    @Volatile private var isSettingsOpen = false
    @Volatile private var currentTurnId: String? = null
    @Volatile private var currentVisualState: VisualState = VisualState.DISCONNECTED
    @Volatile private var isPowerSleeping = false
    @Volatile private var pendingTalkAfterWake = false
    private var isCharging = false
    private var batteryPercent = 100
    private var batteryReceiverRegistered = false
    private var currentPowerState = PowerState.ACTIVE
    private var lastRealActivityMs = 0L
    private var pendingPowerMode: PowerMode = PowerMode.AUTO
    private var pendingApprovalId: String? = null
    private var cachedIntegrations: List<IntegrationStatus> = emptyList()
    private var lastWorkingWasWeather: Boolean = false
    private var weatherHologramPlaying: Boolean = false

    private val batteryReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context?, intent: Intent?) {
            if (intent == null) return
            val plugged = intent.getIntExtra(BatteryManager.EXTRA_PLUGGED, 0)
            val level = intent.getIntExtra(BatteryManager.EXTRA_LEVEL, -1)
            val scale = intent.getIntExtra(BatteryManager.EXTRA_SCALE, 100)
            isCharging = plugged != 0
            if (level >= 0 && scale > 0) {
                batteryPercent = (level * 100) / scale
            }
            if (isSettingsOpen) {
                updatePowerModeUi(pendingPowerMode)
            }
            evaluatePowerState()
        }
    }

    private val powerTickRunnable = object : Runnable {
        override fun run() {
            evaluatePowerState()
            if (!isPowerSleeping) {
                mainHandler.postDelayed(this, POWER_TICK_MS)
            }
        }
    }

    private val approvalTimeoutRunnable = Runnable {
        if (pendingApprovalId != null) {
            dismissApproval("Approval timed out")
        }
    }

    private val hideToastRunnable = Runnable {
        toastPill.visibility = View.GONE
    }

    private val resumeHandsFreeRunnable = Runnable {
        if (isConnected && !isManualListening && !isSettingsOpen && pendingApprovalId == null && shouldRunHandsFreeMic()) {
            audioEngine.setHandsFreePaused(false)
            if (isFollowupActive) {
                setCompanionVisualState(VisualState.LISTENING)
            }
        }
    }

    private val endFollowupRunnable = Runnable {
        isFollowupActive = false
        if (isConnected && !isManualListening && pendingApprovalId == null) {
            setCompanionVisualState(VisualState.IDLE)
            evaluatePowerState()
        }
    }

    @SuppressLint("ClickableViewAccessibility")
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        setContentView(R.layout.activity_main)

        avatarView = findViewById(R.id.avatarView)
        companionVideoView = findViewById(R.id.companionVideoView)
        offlineDot = findViewById(R.id.offlineDot)
        workingPill = findViewById(R.id.workingPill)
        toastPill = findViewById(R.id.toastPill)

        settingsOverlay = findViewById(R.id.settingsOverlay)
        settingsStatusBadge = findViewById(R.id.settingsStatusBadge)
        handsFreeRow = findViewById(R.id.handsFreeRow)
        settingsHandsFreeSwitch = findViewById(R.id.settingsHandsFreeSwitch)
        powerModeRow = findViewById(R.id.powerModeRow)
        settingsPowerSummary = findViewById(R.id.settingsPowerSummary)
        settingsPowerBadge = findViewById(R.id.settingsPowerBadge)
        integrationsContainer = findViewById(R.id.integrationsContainer)
        openQrButton = findViewById(R.id.openQrButton)
        settingsUrlInput = findViewById(R.id.settingsUrlInput)
        settingsTokenInput = findViewById(R.id.settingsTokenInput)
        settingsSaveButton = findViewById(R.id.settingsSaveButton)
        settingsCloseButton = findViewById(R.id.settingsCloseButton)

        qrOverlay = findViewById(R.id.qrOverlay)
        qrCodeView = findViewById(R.id.qrCodeView)
        qrUrlText = findViewById(R.id.qrUrlText)
        qrCloseButton = findViewById(R.id.qrCloseButton)

        approvalOverlay = findViewById(R.id.approvalOverlay)
        approvalTitle = findViewById(R.id.approvalTitle)
        approvalSummary = findViewById(R.id.approvalSummary)
        approvalRiskBadge = findViewById(R.id.approvalRiskBadge)
        approveButton = findViewById(R.id.approveButton)
        denyButton = findViewById(R.id.denyButton)

        val prefs = getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        val deviceId = prefs.getString("device_id", null) ?: UUID.randomUUID().toString()
            .also { prefs.edit().putString("device_id", it).apply() }

        client = AgentClient(deviceId, this)
        handleConfigIntent(intent)
        avatarView.setCompanion(savedCompanion())

        // Zero-clutter gestures:
        //   Hands-free default = Just say "Hey Nori" or "Hey Pip"
        //   Tap anywhere       = Instant manual Talk / Auto-send / Barge-in
        //   Long-press         = Cancel active turn
        //   Swipe left / right = Switch Byrd companion (Nori <-> Pip)
        //   Swipe down         = Sleek Byrd Settings sheet
        val gestureDetector = GestureDetector(this, object : GestureDetector.SimpleOnGestureListener() {
            override fun onDown(e: MotionEvent): Boolean = true

            override fun onSingleTapUp(e: MotionEvent): Boolean {
                onAvatarTapped()
                return true
            }

            override fun onLongPress(e: MotionEvent) {
                cancelActiveTurn()
            }

            override fun onFling(
                e1: MotionEvent?,
                e2: MotionEvent,
                velocityX: Float,
                velocityY: Float
            ): Boolean {
                val start = e1 ?: return false
                val dx = e2.x - start.x
                val dy = e2.y - start.y
                if (dy > SWIPE_THRESHOLD_PX && abs(dy) > abs(dx) && abs(velocityY) > SWIPE_VELOCITY_THRESHOLD) {
                    openSettingsSheet()
                    return true
                }
                if (abs(dx) > SWIPE_THRESHOLD_PX && abs(dx) > abs(dy) * 1.3f && abs(velocityX) > SWIPE_VELOCITY_THRESHOLD) {
                    cycleCompanion(if (dx < 0) 1 else -1)
                    return true
                }
                return false
            }
        })

        avatarView.setOnTouchListener { _, event -> gestureDetector.onTouchEvent(event) }
        offlineDot.setOnClickListener { openSettingsSheet() }

        handsFreeRow.setOnClickListener {
            settingsHandsFreeSwitch.isChecked = !settingsHandsFreeSwitch.isChecked
        }
        powerModeRow.setOnClickListener {
            val all = PowerMode.values()
            pendingPowerMode = all[(pendingPowerMode.ordinal + 1) % all.size]
            updatePowerModeUi(pendingPowerMode)
            vibrateShort()
        }
        openQrButton.setOnClickListener { requestPhoneSetupQr() }
        qrCloseButton.setOnClickListener {
            qrOverlay.visibility = View.GONE
            if (isConnected) client.sendText(Protocol.getIntegrations())
        }
        settingsCloseButton.setOnClickListener { closeSettingsSheet(save = false) }
        settingsSaveButton.setOnClickListener { closeSettingsSheet(save = true) }

        approveButton.setOnClickListener { resolveApproval(true) }
        denyButton.setOnClickListener { resolveApproval(false) }

        ensureMicPermission()
    }

    override fun onNewIntent(intent: Intent?) {
        super.onNewIntent(intent)
        if (intent != null) {
            handleConfigIntent(intent)
            markRealActivity()
            connectToServer()
        }
    }

    override fun onRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<out String>,
        grantResults: IntArray
    ) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (requestCode == REQ_AUDIO_PERMISSION &&
            grantResults.firstOrNull() == PackageManager.PERMISSION_GRANTED &&
            isConnected
        ) {
            maybeStartHandsFree()
        }
    }

    override fun onStart() {
        super.onStart()
        isPowerSleeping = false
        pendingTalkAfterWake = false
        lastRealActivityMs = SystemClock.uptimeMillis()
        if (!batteryReceiverRegistered) {
            val sticky = registerReceiver(batteryReceiver, IntentFilter(Intent.ACTION_BATTERY_CHANGED))
            batteryReceiverRegistered = true
            batteryReceiver.onReceive(this, sticky)
        }
        avatarView.startAnimation()
        evaluatePowerState()
        mainHandler.removeCallbacks(powerTickRunnable)
        mainHandler.postDelayed(powerTickRunnable, POWER_TICK_MS)
        connectToServer()
    }

    override fun onStop() {
        mainHandler.removeCallbacks(powerTickRunnable)
        mainHandler.removeCallbacks(approvalTimeoutRunnable)
        mainHandler.removeCallbacks(hideToastRunnable)
        mainHandler.removeCallbacks(resumeHandsFreeRunnable)
        mainHandler.removeCallbacks(endFollowupRunnable)
        if (batteryReceiverRegistered) {
            try {
                unregisterReceiver(batteryReceiver)
            } catch (_: IllegalArgumentException) {
            }
            batteryReceiverRegistered = false
        }
        isFollowupActive = false
        lastWorkingWasWeather = false
        stopCompanionActionVideo()
        stopManualListening(sendEnd = false)
        audioEngine.stopHandsFreeMonitor()
        audioEngine.stopPlayback()
        avatarView.stopAnimation()
        client.disconnect()
        super.onStop()
    }

    override fun onDestroy() {
        audioEngine.release()
        super.onDestroy()
    }

    private fun openSettingsSheet() {
        isSettingsOpen = true
        stopCompanionActionVideo()
        markRealActivity()
        audioEngine.stopHandsFreeMonitor()
        stopManualListening(sendEnd = false)

        settingsUrlInput.setText(savedServerUrl())
        settingsTokenInput.setText(savedAuthToken())
        settingsHandsFreeSwitch.isChecked = isHandsFreeEnabled()
        pendingPowerMode = savedPowerMode()
        updatePowerModeUi(pendingPowerMode)
        updateSettingsBadge()
        renderIntegrationsList()
        if (isConnected) {
            client.sendText(Protocol.getIntegrations())
        }

        settingsOverlay.scrollTo(0, 0)
        settingsOverlay.visibility = View.VISIBLE
        vibrateShort()
    }

    private fun renderIntegrationsList() {
        integrationsContainer.removeAllViews()

        val summaryTv = TextView(this).apply {
            textSize = 11.5f
            setLineSpacing(0f, 1.2f)
        }

        if (cachedIntegrations.isEmpty()) {
            summaryTv.text = if (isConnected) "Syncing connected apps..." else "Connect server to view apps"
            summaryTv.setTextColor(Color.rgb(148, 163, 184))
            integrationsContainer.addView(summaryTv)
            return
        }

        val active = cachedIntegrations.filter { it.connected }
        if (active.isEmpty()) {
            summaryTv.text = "No apps active · Scan QR to connect"
            summaryTv.setTextColor(Color.rgb(148, 163, 184))
        } else {
            val names = active.joinToString(" · ") { it.name }
            summaryTv.text = "● $names"
            summaryTv.setTextColor(Color.rgb(52, 211, 153))
        }
        integrationsContainer.addView(summaryTv)
    }

    private fun closeSettingsSheet(save: Boolean) {
        hideKeyboard()
        isSettingsOpen = false
        settingsOverlay.visibility = View.GONE

        if (save) {
            val url = settingsUrlInput.text.toString().trim()
            val token = settingsTokenInput.text.toString().trim()
            val hf = settingsHandsFreeSwitch.isChecked
            val oldUrl = savedServerUrl()
            val oldToken = savedAuthToken()

            getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
                .edit()
                .apply {
                    if (url.isNotEmpty()) putString(KEY_SERVER_URL, url)
                    putString(KEY_AUTH_TOKEN, token)
                    putBoolean(KEY_HANDS_FREE, hf)
                    putString(KEY_POWER_MODE, pendingPowerMode.id)
                }
                .apply()

            vibrateShort()
            markRealActivity()
            if (!shouldRunHandsFreeMic()) audioEngine.stopHandsFreeMonitor()

            if ((url.isNotEmpty() && url != oldUrl) || token != oldToken || !isConnected) {
                connectToServer()
            } else if (shouldRunHandsFreeMic()) {
                maybeStartHandsFree()
                audioEngine.setHandsFreePaused(false)
            }
            showBriefPill("Saved · ${pendingPowerMode.badge}")
        } else {
            markRealActivity()
            if (isConnected && shouldRunHandsFreeMic()) {
                maybeStartHandsFree()
                audioEngine.setHandsFreePaused(false)
            }
        }
    }

    private fun requestPhoneSetupQr() {
        if (!isConnected) {
            showBriefPill("Connect to server first")
            return
        }
        vibrateShort()
        val baseHttp = deriveHttpBaseUrl(savedServerUrl())
        client.sendText(Protocol.getSetupQr(baseHttp))
    }

    private fun deriveHttpBaseUrl(wsUrl: String): String {
        val trimmed = wsUrl.trim()
        val http = when {
            trimmed.startsWith("wss://") -> "https://" + trimmed.removePrefix("wss://")
            trimmed.startsWith("ws://") -> "http://" + trimmed.removePrefix("ws://")
            else -> trimmed
        }
        val slashAfterHost = http.indexOf('/', startIndex = http.indexOf("://").let { if (it >= 0) it + 3 else 0 })
        return if (slashAfterHost > 0) http.substring(0, slashAfterHost) else http
    }

    private fun updateSettingsBadge() {
        if (isConnected) {
            settingsStatusBadge.text = "● ONLINE"
            settingsStatusBadge.setTextColor(Color.rgb(52, 211, 153))
        } else {
            settingsStatusBadge.text = "● OFFLINE"
            settingsStatusBadge.setTextColor(Color.rgb(248, 113, 113))
        }
    }

    private fun hideKeyboard() {
        val imm = getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager ?: return
        currentFocus?.windowToken?.let { imm.hideSoftInputFromWindow(it, 0) }
    }

    private fun showBriefPill(message: String) {
        mainHandler.removeCallbacks(hideToastRunnable)
        toastPill.text = message
        toastPill.visibility = View.VISIBLE
        mainHandler.postDelayed(hideToastRunnable, TOAST_AUTO_HIDE_MS)
    }

    private fun handleConfigIntent(intent: Intent) {
        val editor = getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE).edit()
        var changed = false
        val overrideUrl = intent.getStringExtra("server_url")
        if (!overrideUrl.isNullOrBlank()) {
            editor.putString(KEY_SERVER_URL, overrideUrl.trim())
            changed = true
        }
        if (intent.hasExtra("auth_token")) {
            val token = intent.getStringExtra("auth_token")?.trim() ?: ""
            editor.putString(KEY_AUTH_TOKEN, token)
            changed = true
        }
        if (changed) editor.apply()
    }

    private fun savedServerUrl(): String =
        getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .getString(KEY_SERVER_URL, DEFAULT_URL) ?: DEFAULT_URL

    private fun savedAuthToken(): String =
        getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .getString(KEY_AUTH_TOKEN, "") ?: ""

    private fun isHandsFreeEnabled(): Boolean =
        getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .getBoolean(KEY_HANDS_FREE, true)

    private fun savedPowerMode(): PowerMode {
        val id = getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .getString(KEY_POWER_MODE, PowerMode.AUTO.id)
        return PowerMode.fromId(id)
    }

    private fun effectivePowerMode(): PowerMode {
        val saved = savedPowerMode()
        return if (saved == PowerMode.AUTO && !isCharging && batteryPercent in 1..LOW_BATTERY_PCT) {
            PowerMode.BATTERY_SAVER
        } else {
            saved
        }
    }

    private fun shouldRunHandsFreeMic(): Boolean =
        isHandsFreeEnabled() && effectivePowerMode() != PowerMode.BATTERY_SAVER && !isPowerSleeping

    private fun updatePowerModeUi(mode: PowerMode) {
        settingsPowerBadge.text = mode.badge
        settingsPowerBadge.setTextColor(mode.color)
        val statusSuffix = when {
            isCharging -> " · Charging ($batteryPercent%)"
            batteryPercent in 1..LOW_BATTERY_PCT && mode == PowerMode.AUTO -> " · Low batt ($batteryPercent%)"
            else -> ""
        }
        settingsPowerSummary.text = "${mode.summary}$statusSuffix"
    }

    private fun setCompanionVisualState(vs: VisualState) {
        currentVisualState = vs
        avatarView.setState(vs)
    }

    private fun startWorkingVisual(label: String) {
        val isWeather = label.contains("weather", ignoreCase = true) ||
            label.contains("forecast", ignoreCase = true) ||
            label.contains("rain", ignoreCase = true)
        lastWorkingWasWeather = isWeather
        weatherHologramPlaying = false
        val clean = label.trim()
        if (clean.isNotEmpty()) {
            workingPill.text = clean
            workingPill.visibility = View.VISIBLE
        } else {
            workingPill.visibility = View.GONE
        }
        if (savedCompanion() == AvatarView.Bird.NORI) {
            companionVideoView.playLoop(R.raw.nori_working)
        }
    }

    private fun stopCompanionActionVideo() {
        weatherHologramPlaying = false
        workingPill.visibility = View.GONE
        companionVideoView.stopAndRelease()
    }

    private fun setScreenBrightness(level: Float) {
        val lp = window.attributes
        if (lp.screenBrightness != level) {
            lp.screenBrightness = level
            window.attributes = lp
        }
    }

    private fun setKeepScreenOn(keepOn: Boolean) {
        if (keepOn) {
            window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        } else {
            window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        }
    }

    /**
     * Records a genuine user/companion interaction (tap, swipe, confirmed wake word, speech, approval).
     * Never called on ignored room noise so background TV/chatter cannot keep the watch awake.
     */
    private fun markRealActivity() {
        lastRealActivityMs = SystemClock.uptimeMillis()
        if (isPowerSleeping) {
            isPowerSleeping = false
            avatarView.startAnimation()
            mainHandler.removeCallbacks(powerTickRunnable)
            mainHandler.postDelayed(powerTickRunnable, POWER_TICK_MS)
        }
        evaluatePowerState()
    }

    private fun enterPowerSleep() {
        if (isPowerSleeping) return
        isPowerSleeping = true
        currentPowerState = PowerState.SLEEPING
        isFollowupActive = false
        mainHandler.removeCallbacks(powerTickRunnable)
        mainHandler.removeCallbacks(resumeHandsFreeRunnable)
        mainHandler.removeCallbacks(endFollowupRunnable)

        // Explicitly release every power-hungry resource instead of waiting for Android screen timeout
        lastWorkingWasWeather = false
        stopCompanionActionVideo()
        stopManualListening(sendEnd = false)
        audioEngine.stopHandsFreeMonitor()
        audioEngine.stopPlayback()
        avatarView.setAnimationPower(AvatarView.AnimationPower.SLEEPING_STOPPED)
        setScreenBrightness(0.08f)
        setKeepScreenOn(false)
        offlineDot.visibility = View.GONE
        client.disconnect()
    }

    private fun evaluatePowerState() {
        val now = SystemClock.uptimeMillis()
        val idleMs = (now - lastRealActivityMs).coerceAtLeast(0L)
        val saved = savedPowerMode()
        val effective = effectivePowerMode()

        val isConversationActive = isManualListening ||
            isFollowupActive ||
            isSettingsOpen ||
            qrOverlay.visibility == View.VISIBLE ||
            pendingApprovalId != null ||
            (currentVisualState != VisualState.IDLE && currentVisualState != VisualState.DISCONNECTED)

        if (isConversationActive) {
            currentPowerState = PowerState.ACTIVE
            setKeepScreenOn(true)
            setScreenBrightness(WindowManager.LayoutParams.BRIGHTNESS_OVERRIDE_NONE)
            avatarView.setAnimationPower(AvatarView.AnimationPower.ACTIVE_30FPS)
            return
        }

        if (isCharging && saved == PowerMode.AUTO) {
            if (isPowerSleeping) {
                isPowerSleeping = false
                lastRealActivityMs = now
                avatarView.startAnimation()
                mainHandler.removeCallbacks(powerTickRunnable)
                mainHandler.postDelayed(powerTickRunnable, POWER_TICK_MS)
                if (!isConnected) connectToServer()
            }
            currentPowerState = PowerState.DESK_CHARGING
            setKeepScreenOn(true)
            setScreenBrightness(
                if (idleMs >= DESK_DIM_MS) 0.28f else WindowManager.LayoutParams.BRIGHTNESS_OVERRIDE_NONE
            )
            avatarView.setAnimationPower(AvatarView.AnimationPower.DESK_15FPS)
            if (isConnected && shouldRunHandsFreeMic()) maybeStartHandsFree()
            return
        }

        if (effective == PowerMode.BATTERY_SAVER) {
            audioEngine.stopHandsFreeMonitor()
            if (idleMs >= SAVER_SLEEP_MS) {
                enterPowerSleep()
            } else if (idleMs >= SAVER_RESTING_MS) {
                currentPowerState = PowerState.RESTING
                setKeepScreenOn(true)
                setScreenBrightness(0.12f)
                avatarView.setAnimationPower(AvatarView.AnimationPower.RESTING_BLINK_ONLY)
            } else {
                currentPowerState = PowerState.WARM_IDLE
                setKeepScreenOn(true)
                setScreenBrightness(WindowManager.LayoutParams.BRIGHTNESS_OVERRIDE_NONE)
                avatarView.setAnimationPower(AvatarView.AnimationPower.RESTING_BLINK_ONLY)
            }
            return
        }

        if (effective == PowerMode.ALWAYS_READY) {
            if (idleMs >= AUTO_RESTING_MS) {
                currentPowerState = PowerState.RESTING
                setKeepScreenOn(true)
                setScreenBrightness(0.12f)
                avatarView.setAnimationPower(AvatarView.AnimationPower.RESTING_BLINK_ONLY)
            } else {
                currentPowerState = PowerState.WARM_IDLE
                setKeepScreenOn(true)
                setScreenBrightness(WindowManager.LayoutParams.BRIGHTNESS_OVERRIDE_NONE)
                avatarView.setAnimationPower(AvatarView.AnimationPower.WARM_12FPS)
            }
            if (isConnected && shouldRunHandsFreeMic()) maybeStartHandsFree()
            return
        }

        // AUTO mode on battery (> 15%): Warm Idle (0-20s) -> Resting/Dim (20-60s) -> Sleeping (60s+)
        when {
            idleMs >= AUTO_SLEEP_MS -> enterPowerSleep()
            idleMs >= AUTO_RESTING_MS -> {
                currentPowerState = PowerState.RESTING
                setKeepScreenOn(true)
                setScreenBrightness(0.12f)
                avatarView.setAnimationPower(AvatarView.AnimationPower.RESTING_BLINK_ONLY)
            }
            else -> {
                currentPowerState = PowerState.WARM_IDLE
                setKeepScreenOn(true)
                setScreenBrightness(WindowManager.LayoutParams.BRIGHTNESS_OVERRIDE_NONE)
                avatarView.setAnimationPower(AvatarView.AnimationPower.WARM_12FPS)
            }
        }
    }

    private fun connectToServer() {
        isPowerSleeping = false
        offlineDot.visibility = View.VISIBLE
        setCompanionVisualState(VisualState.DISCONNECTED)
        client.connect(savedServerUrl(), savedAuthToken())
    }

    private fun ensureMicPermission(): Boolean {
        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) {
            return true
        }
        requestPermissions(arrayOf(Manifest.permission.RECORD_AUDIO), REQ_AUDIO_PERMISSION)
        return false
    }

    private fun maybeStartHandsFree() {
        if (!shouldRunHandsFreeMic() || !isConnected || isManualListening || isSettingsOpen) return
        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) return

        audioEngine.startHandsFreeMonitor(
            onSpeechStart = {
                if (!isConnected || isManualListening || isSettingsOpen || pendingApprovalId != null) {
                    false
                } else {
                    val tid = "hf_${System.currentTimeMillis()}"
                    currentTurnId = tid
                    val sent = client.sendText(Protocol.audioStart(tid, handsFree = true))
                    if (sent && isFollowupActive) {
                        mainHandler.removeCallbacks(endFollowupRunnable)
                        mainHandler.post {
                            setCompanionVisualState(VisualState.LISTENING)
                            markRealActivity()
                        }
                    }
                    sent
                }
            },
            onChunk = { pcm -> client.sendAudioChunk(pcm) },
            onAmplitude = { amp ->
                if (isFollowupActive) {
                    mainHandler.post { avatarView.setVoiceLevel(amp) }
                }
            },
            onSpeechEnd = {
                val tid = currentTurnId
                audioEngine.setHandsFreePaused(true)
                if (tid != null) {
                    client.sendText(Protocol.audioEnd(tid, handsFree = true))
                }
            },
            onError = { err ->
                mainHandler.post { showBriefPill(err) }
            }
        )
    }

    private fun onAvatarTapped() {
        if (isSettingsOpen) return
        val wasSleeping = isPowerSleeping
        markRealActivity()
        if (!isConnected) {
            if (wasSleeping && effectivePowerMode() == PowerMode.BATTERY_SAVER) {
                pendingTalkAfterWake = true
            }
            connectToServer()
            showBriefPill(if (wasSleeping) "Waking..." else "Connecting...")
            return
        }
        if (!ensureMicPermission()) return

        if (isManualListening) {
            stopManualListening(sendEnd = true)
        } else {
            startManualListening()
        }
    }

    private fun cancelActiveTurn() {
        if (isSettingsOpen) return
        markRealActivity()
        mainHandler.removeCallbacks(resumeHandsFreeRunnable)
        mainHandler.removeCallbacks(endFollowupRunnable)
        isFollowupActive = false
        lastWorkingWasWeather = false
        stopCompanionActionVideo()
        stopManualListening(sendEnd = false)
        audioEngine.stopPlayback()
        avatarView.setVoiceLevel(0f)
        if (isConnected) {
            client.sendText(Protocol.cancel(currentTurnId))
            maybeStartHandsFree()
            audioEngine.setHandsFreePaused(false)
        }
        vibrateShort()
        setCompanionVisualState(if (isConnected) VisualState.IDLE else VisualState.DISCONNECTED)
        showBriefPill("Cancelled")
        evaluatePowerState()
    }

    private fun startManualListening() {
        mainHandler.removeCallbacks(resumeHandsFreeRunnable)
        mainHandler.removeCallbacks(endFollowupRunnable)
        isFollowupActive = false
        lastWorkingWasWeather = false
        stopCompanionActionVideo()
        audioEngine.stopPlayback()

        val turnId = "t_${System.currentTimeMillis()}"
        currentTurnId = turnId

        if (!client.sendText(Protocol.audioStart(turnId, handsFree = false))) {
            connectToServer()
            showBriefPill("Reconnecting...")
            return
        }

        val started = audioEngine.startRecording(
            onChunk = { pcm -> client.sendAudioChunk(pcm) },
            onAmplitude = { amp -> mainHandler.post { avatarView.setVoiceLevel(amp) } },
            onAutoStop = {
                mainHandler.post {
                    if (isManualListening) {
                        stopManualListening(sendEnd = true)
                    }
                }
            },
            onError = { err ->
                mainHandler.post {
                    isManualListening = false
                    setCompanionVisualState(VisualState.IDLE)
                    showBriefPill(err)
                    maybeStartHandsFree()
                    evaluatePowerState()
                }
            }
        )

        if (started) {
            isManualListening = true
            vibrateShort()
            audioEngine.playWakeChime()
            setCompanionVisualState(VisualState.LISTENING)
            markRealActivity()
        }
    }

    private fun stopManualListening(sendEnd: Boolean) {
        if (!isManualListening) return
        isManualListening = false
        audioEngine.stopRecording()
        avatarView.setVoiceLevel(0f)
        val turnId = currentTurnId
        if (sendEnd && turnId != null) {
            client.sendText(Protocol.audioEnd(turnId, handsFree = false))
            setCompanionVisualState(VisualState.THINKING)
            markRealActivity()
        }
    }

    private fun resolveApproval(approved: Boolean) {
        val id = pendingApprovalId ?: return
        pendingApprovalId = null
        mainHandler.removeCallbacks(approvalTimeoutRunnable)
        approvalOverlay.visibility = View.GONE
        client.sendText(Protocol.approvalDecision(id, approved))
        vibrateShort()
        if (approved) {
            setCompanionVisualState(VisualState.WORKING)
            startWorkingVisual("Working…")
        } else {
            stopCompanionActionVideo()
            setCompanionVisualState(VisualState.THINKING)
        }
        markRealActivity()
    }

    private fun dismissApproval(reason: String) {
        pendingApprovalId = null
        mainHandler.removeCallbacks(approvalTimeoutRunnable)
        approvalOverlay.visibility = View.GONE
        setCompanionVisualState(if (isConnected) VisualState.IDLE else VisualState.DISCONNECTED)
        showBriefPill(reason)
        if (isConnected && !isSettingsOpen && shouldRunHandsFreeMic()) {
            maybeStartHandsFree()
            audioEngine.setHandsFreePaused(false)
        }
        evaluatePowerState()
    }

    @Suppress("DEPRECATION")
    private fun vibrateShort() {
        val vib = getSystemService(Context.VIBRATOR_SERVICE) as? Vibrator ?: return
        vib.vibrate(VibrationEffect.createOneShot(45, VibrationEffect.DEFAULT_AMPLITUDE))
    }

    @Suppress("DEPRECATION")
    private fun vibrateAlert() {
        val vib = getSystemService(Context.VIBRATOR_SERVICE) as? Vibrator ?: return
        vib.vibrate(VibrationEffect.createWaveform(longArrayOf(0, 120, 80, 160), -1))
    }

    // --- AgentClient.Listener callbacks (block bodies returning Unit) ---

    private fun savedCompanion(): AvatarView.Bird {
        val id = getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .getString(KEY_COMPANION, AvatarView.Bird.NORI.id)
        return AvatarView.Bird.fromId(id)
    }

    private fun cycleCompanion(delta: Int) {
        val all = AvatarView.Bird.values()
        val cur = savedCompanion()
        val nextIdx = (cur.ordinal + delta + all.size) % all.size
        val next = all[nextIdx]

        getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .edit()
            .putString(KEY_COMPANION, next.id)
            .apply()

        vibrateShort()
        markRealActivity()
        lastWorkingWasWeather = false
        stopCompanionActionVideo()
        avatarView.setCompanion(next)
        showBriefPill("${next.displayName} · Say \"${next.wakeLabel}\"")

        // Reconnect cleanly so OpenAI Realtime boots directly into the new companion's voice & wake words!
        stopManualListening(sendEnd = false)
        audioEngine.stopPlayback()
        connectToServer()
    }

    override fun onConnected() {
        mainHandler.post {
            isConnected = true
            offlineDot.visibility = View.GONE
            val currentToast = toastPill.text?.toString().orEmpty()
            if (currentToast.startsWith("Offline") ||
                currentToast.startsWith("Connect") ||
                currentToast.startsWith("Reconnect") ||
                currentToast.startsWith("Waking")
            ) {
                toastPill.visibility = View.GONE
            }
            if (isSettingsOpen) updateSettingsBadge()
            client.sendText(Protocol.setCompanion(savedCompanion().id))
            client.sendText(Protocol.getIntegrations())
            setCompanionVisualState(VisualState.IDLE)
            avatarView.triggerHappyPulse()
            markRealActivity()
            if (pendingTalkAfterWake) {
                pendingTalkAfterWake = false
                if (!isSettingsOpen && ensureMicPermission()) {
                    startManualListening()
                    return@post
                }
            }
            if (!isSettingsOpen && shouldRunHandsFreeMic()) {
                maybeStartHandsFree()
                audioEngine.setHandsFreePaused(false)
            }
        }
    }

    override fun onDisconnected(reason: String) {
        mainHandler.post {
            isConnected = false
            isFollowupActive = false
            pendingTalkAfterWake = false
            lastWorkingWasWeather = false
            stopCompanionActionVideo()
            mainHandler.removeCallbacks(resumeHandsFreeRunnable)
            mainHandler.removeCallbacks(endFollowupRunnable)
            if (isSettingsOpen) updateSettingsBadge()
            stopManualListening(sendEnd = false)
            audioEngine.stopHandsFreeMonitor()
            audioEngine.stopPlayback()
            avatarView.setVoiceLevel(0f)
            if (pendingApprovalId != null) {
                dismissApproval("Disconnected")
            }
            if (isPowerSleeping) {
                // Intentional power-saving sleep: stay calm & quiet without flashing an offline alert
                offlineDot.visibility = View.GONE
                setCompanionVisualState(VisualState.IDLE)
                return@post
            }
            offlineDot.visibility = View.VISIBLE
            setCompanionVisualState(VisualState.DISCONNECTED)
            showBriefPill("Offline · Swipe down for settings")
        }
    }

    override fun onState(state: VisualState, label: String) {
        mainHandler.post {
            if (!isManualListening && pendingApprovalId == null) {
                if (state == VisualState.IDLE) {
                    lastWorkingWasWeather = false
                    stopCompanionActionVideo()
                    if (!isFollowupActive) {
                        setCompanionVisualState(VisualState.IDLE)
                    }
                    if (!isSettingsOpen && shouldRunHandsFreeMic()) {
                        maybeStartHandsFree()
                        mainHandler.removeCallbacks(resumeHandsFreeRunnable)
                        mainHandler.postDelayed(resumeHandsFreeRunnable, ECHO_COOLDOWN_MS)
                    }
                    evaluatePowerState()
                } else {
                    setCompanionVisualState(state)
                    markRealActivity()
                    when (state) {
                        VisualState.WORKING -> {
                            startWorkingVisual(label)
                            audioEngine.setHandsFreePaused(true)
                        }
                        VisualState.SPEAKING -> {
                            workingPill.visibility = View.GONE
                            if (lastWorkingWasWeather && savedCompanion() == AvatarView.Bird.NORI) {
                                lastWorkingWasWeather = false
                                weatherHologramPlaying = true
                                companionVideoView.playSegmentLoop(
                                    resId = R.raw.nori_weather_hologram,
                                    startMs = 1_050,
                                    loopStartMs = 3_350,
                                    loopEndMs = 4_900
                                )
                            } else {
                                stopCompanionActionVideo()
                            }
                            audioEngine.setHandsFreePaused(true)
                        }
                        VisualState.THINKING -> {
                            stopCompanionActionVideo()
                            audioEngine.setHandsFreePaused(true)
                        }
                        VisualState.LISTENING -> {
                            lastWorkingWasWeather = false
                            stopCompanionActionVideo()
                        }
                        else -> {}
                    }
                }
            }
        }
    }

    override fun onWakeAck() {
        mainHandler.post {
            lastWorkingWasWeather = false
            stopCompanionActionVideo()
            vibrateShort()
            audioEngine.playWakeChime()
            setCompanionVisualState(VisualState.LISTENING)
            markRealActivity()
        }
    }

    override fun onSleep() {
        mainHandler.post {
            isFollowupActive = false
            lastWorkingWasWeather = false
            stopCompanionActionVideo()
            mainHandler.removeCallbacks(resumeHandsFreeRunnable)
            mainHandler.removeCallbacks(endFollowupRunnable)
            audioEngine.setHandsFreePaused(true)
            audioEngine.stopHandsFreeMonitor()
            avatarView.triggerHappyPulse()
            mainHandler.postDelayed({
                window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                audioEngine.stopPlayback()
                client.disconnect()
                finish()
            }, 1_050L)
        }
    }

    override fun onIntegrationsList(items: List<IntegrationStatus>) {
        mainHandler.post {
            cachedIntegrations = items
            if (isSettingsOpen) {
                renderIntegrationsList()
            }
        }
    }

    override fun onSetupQr(url: String, rows: List<String>) {
        mainHandler.post {
            qrCodeView.setQrRows(rows)
            qrUrlText.text = url
            qrOverlay.visibility = View.VISIBLE
        }
    }

    override fun onTranscript(role: String, text: String) {
        // Pure voice-first companion UI — keep glass completely clean
    }

    override fun onTtsStart(sampleRate: Int) {
        audioEngine.setHandsFreePaused(true)
        mainHandler.removeCallbacks(resumeHandsFreeRunnable)
        mainHandler.post { markRealActivity() }
        if (!audioEngine.startPlayback(sampleRate)) {
            mainHandler.post { showBriefPill("Speaker busy") }
        }
    }

    override fun onTtsAudio(pcm: ByteArray) {
        val rms = audioEngine.writePlaybackChunk(pcm)
        mainHandler.post { avatarView.setVoiceLevel(rms) }
    }

    override fun onTtsEnd(expectFollowup: Boolean) {
        mainHandler.post {
            avatarView.setVoiceLevel(0f)
            stopCompanionActionVideo()
            if (expectFollowup && shouldRunHandsFreeMic()) {
                isFollowupActive = true
                mainHandler.removeCallbacks(endFollowupRunnable)
                mainHandler.postDelayed(endFollowupRunnable, FOLLOWUP_VISUAL_MS)
            } else {
                isFollowupActive = false
                mainHandler.removeCallbacks(endFollowupRunnable)
                setCompanionVisualState(VisualState.IDLE)
            }
            markRealActivity()
            if (!isSettingsOpen && shouldRunHandsFreeMic()) {
                maybeStartHandsFree()
                mainHandler.removeCallbacks(resumeHandsFreeRunnable)
                mainHandler.postDelayed(resumeHandsFreeRunnable, ECHO_COOLDOWN_MS)
            }
        }
    }

    override fun onTaskUpdate(title: String, step: String, status: String) {
        mainHandler.post {
            if (status == "done") {
                avatarView.triggerHappyPulse()
            } else if (status == "failed") {
                showBriefPill("$title failed")
            }
        }
    }

    override fun onApprovalRequest(prompt: ApprovalPrompt) {
        mainHandler.post {
            audioEngine.setHandsFreePaused(true)
            stopCompanionActionVideo()
            pendingApprovalId = prompt.approvalId
            approvalTitle.text = prompt.title
            approvalSummary.text = prompt.summary
            approvalRiskBadge.text = "APPROVAL · ${prompt.risk.uppercase()}"
            approvalOverlay.visibility = View.VISIBLE
            setCompanionVisualState(VisualState.APPROVAL)
            markRealActivity()
            vibrateAlert()
            mainHandler.removeCallbacks(approvalTimeoutRunnable)
            mainHandler.postDelayed(approvalTimeoutRunnable, APPROVAL_FALLBACK_TIMEOUT_MS)
        }
    }

    override fun onApprovalExpired(approvalId: String) {
        mainHandler.post {
            if (pendingApprovalId == approvalId) {
                dismissApproval("Approval expired")
            }
        }
    }

    override fun onError(message: String) {
        mainHandler.post {
            showBriefPill(message)
        }
    }
}
