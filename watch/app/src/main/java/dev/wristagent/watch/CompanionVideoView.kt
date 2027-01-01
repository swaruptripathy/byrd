package dev.wristagent.watch

import android.content.Context
import android.graphics.Matrix
import android.graphics.SurfaceTexture
import android.media.MediaPlayer
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.util.AttributeSet
import android.view.Surface
import android.view.TextureView
import android.view.View

/**
 * Hardware-decoded, zero-idle-battery video overlay for Byrd action states
 * (e.g. Nori's calm Byrd laptop typing loop while an MCP/tool call runs,
 * and her 3D wing-hologram projection during weather readouts).
 *
 * Uses a TextureView so alpha crossfades, pure-#000000 AMOLED blending, and
 * z-ordering under overlays/pills work cleanly on Wear OS API 28+ without
 * SurfaceView black-hole artifacts. MediaPlayer is completely released the
 * moment playback stops so idle battery draw is strictly zero.
 */
class CompanionVideoView @JvmOverloads constructor(
    context: Context,
    attrs: AttributeSet? = null
) : TextureView(context, attrs), TextureView.SurfaceTextureListener {

    private data class Request(
        val resId: Int,
        val startMs: Int,
        val loopStartMs: Int,
        val loopEndMs: Int
    )

    private val mainHandler = Handler(Looper.getMainLooper())
    private var mediaPlayer: MediaPlayer? = null
    private var renderSurface: Surface? = null
    private var activeRequest: Request? = null
    private var pendingRequest: Request? = null
    private var videoWidth: Int = 0
    private var videoHeight: Int = 0
    private var isVisibleTarget: Boolean = false

    private val segmentLoopPoller = object : Runnable {
        override fun run() {
            val req = activeRequest ?: return
            val mp = mediaPlayer ?: return
            if (req.loopEndMs <= req.loopStartMs) return
            try {
                if (mp.isPlaying && mp.currentPosition >= req.loopEndMs) {
                    mp.seekTo(req.loopStartMs)
                }
            } catch (_: IllegalStateException) {
                return
            }
            mainHandler.postDelayed(this, 80L)
        }
    }

    init {
        isClickable = false
        isFocusable = false
        isOpaque = false
        alpha = 0f
        visibility = View.GONE
        surfaceTextureListener = this
    }

    /**
     * Plays a seamless full-clip loop (e.g. calm Byrd laptop typing while a tool runs).
     */
    fun playLoop(resId: Int) {
        val req = Request(resId = resId, startMs = 0, loopStartMs = 0, loopEndMs = 0)
        startOrQueue(req)
    }

    /**
     * Plays from [startMs] into an active hologram pose, then smoothly loops
     * [loopStartMs]..[loopEndMs] until [stopAndRelease] is called.
     */
    fun playSegmentLoop(resId: Int, startMs: Int, loopStartMs: Int, loopEndMs: Int) {
        val req = Request(
            resId = resId,
            startMs = startMs,
            loopStartMs = loopStartMs,
            loopEndMs = loopEndMs
        )
        startOrQueue(req)
    }

    /**
     * Smoothly fades out and immediately releases MediaPlayer + Surface resources.
     */
    fun stopAndRelease() {
        isVisibleTarget = false
        activeRequest = null
        pendingRequest = null
        mainHandler.removeCallbacks(segmentLoopPoller)
        animate().cancel()
        if (visibility == View.VISIBLE && alpha > 0.02f) {
            animate()
                .alpha(0f)
                .setDuration(180L)
                .withEndAction {
                    if (!isVisibleTarget) {
                        releasePlayerOnly()
                        visibility = View.GONE
                    }
                }
                .start()
        } else {
            alpha = 0f
            releasePlayerOnly()
            visibility = View.GONE
        }
    }

    private fun startOrQueue(req: Request) {
        if (isVisibleTarget && activeRequest == req && mediaPlayer != null) {
            return
        }
        isVisibleTarget = true
        pendingRequest = req
        animate().cancel()
        if (visibility != View.VISIBLE) {
            alpha = 0f
            visibility = View.VISIBLE
        }
        val st = surfaceTexture
        if (isAvailable && st != null) {
            startPlayback(req, st)
        }
    }

    private fun startPlayback(req: Request, st: SurfaceTexture) {
        releasePlayerOnly()
        activeRequest = req
        pendingRequest = null

        val uri = Uri.parse("android.resource://${context.packageName}/${req.resId}")
        val surface = Surface(st)
        renderSurface = surface

        val mp = MediaPlayer()
        mediaPlayer = mp
        try {
            mp.setDataSource(context, uri)
            mp.setSurface(surface)
            mp.setVolume(0f, 0f)
            mp.isLooping = req.loopEndMs <= req.loopStartMs
            mp.setOnVideoSizeChangedListener { _, w, h ->
                videoWidth = w
                videoHeight = h
                applyBottomFitTransform()
            }
            mp.setOnInfoListener { _, what, _ ->
                if (what == MediaPlayer.MEDIA_INFO_VIDEO_RENDERING_START && isVisibleTarget) {
                    animate().cancel()
                    animate().alpha(1f).setDuration(200L).start()
                }
                false
            }
            mp.setOnErrorListener { _, _, _ ->
                stopAndRelease()
                true
            }
            mp.setOnPreparedListener { player ->
                if (player !== mediaPlayer || !isVisibleTarget) return@setOnPreparedListener
                videoWidth = player.videoWidth
                videoHeight = player.videoHeight
                applyBottomFitTransform()
                if (req.startMs > 0) {
                    player.seekTo(req.startMs)
                }
                player.start()
                // Fallback fade-in in case a device ROM omits MEDIA_INFO_VIDEO_RENDERING_START
                mainHandler.postDelayed({
                    if (isVisibleTarget && activeRequest == req && alpha < 0.99f) {
                        animate().cancel()
                        animate().alpha(1f).setDuration(200L).start()
                    }
                }, 140L)
                if (req.loopEndMs > req.loopStartMs) {
                    mainHandler.removeCallbacks(segmentLoopPoller)
                    mainHandler.postDelayed(segmentLoopPoller, 100L)
                }
            }
            mp.prepareAsync()
        } catch (_: Exception) {
            stopAndRelease()
        }
    }

    private fun releasePlayerOnly() {
        mainHandler.removeCallbacks(segmentLoopPoller)
        val mp = mediaPlayer
        mediaPlayer = null
        if (mp != null) {
            try {
                if (mp.isPlaying) mp.stop()
            } catch (_: Exception) {
            }
            try {
                mp.reset()
            } catch (_: Exception) {
            }
            try {
                mp.release()
            } catch (_: Exception) {
            }
        }
        val surf = renderSurface
        renderSurface = null
        try {
            surf?.release()
        } catch (_: Exception) {
        }
    }

    /**
     * Scales the 1:1 pure-AMOLED video uniformly to fit watch width without clipping
     * outstretched wings or laptop edges, anchoring cleanly to the bottom bezel on
     * tall watches so the laptop/chest bleeds off the bottom glass while pure #000000
     * extends seamlessly above Nori's crest.
     */
    private fun applyBottomFitTransform() {
        val vw = width.toFloat()
        val vh = height.toFloat()
        if (vw <= 0f || vh <= 0f || videoWidth <= 0 || videoHeight <= 0) return

        val vidW = videoWidth.toFloat()
        val vidH = videoHeight.toFloat()
        val scale = if (vh >= vw * (vidH / vidW)) {
            vw / vidW
        } else {
            vh / vidH
        }
        val scaledW = vidW * scale
        val scaledH = vidH * scale
        val dx = (vw - scaledW) * 0.5f
        val dy = (vh - scaledH).coerceAtLeast(0f)

        val matrix = Matrix()
        matrix.setScale(scaledW / vw, scaledH / vh)
        matrix.postTranslate(dx, dy)
        setTransform(matrix)
    }

    override fun onSurfaceTextureAvailable(surface: SurfaceTexture, width: Int, height: Int) {
        applyBottomFitTransform()
        val req = pendingRequest ?: activeRequest
        if (isVisibleTarget && req != null) {
            startPlayback(req, surface)
        }
    }

    override fun onSurfaceTextureSizeChanged(surface: SurfaceTexture, width: Int, height: Int) {
        applyBottomFitTransform()
    }

    override fun onSurfaceTextureDestroyed(surface: SurfaceTexture): Boolean {
        releasePlayerOnly()
        return true
    }

    override fun onSurfaceTextureUpdated(surface: SurfaceTexture) {
        // No-op
    }

    override fun onDetachedFromWindow() {
        isVisibleTarget = false
        activeRequest = null
        pendingRequest = null
        releasePlayerOnly()
        super.onDetachedFromWindow()
    }
}
