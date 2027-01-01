package dev.wristagent.watch

import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.RectF
import android.util.AttributeSet
import android.view.View
import kotlin.math.abs
import kotlin.math.cos
import kotlin.math.min
import kotlin.math.sin
import kotlin.random.Random

/**
 * Byrd Living Companion View — featuring Nori (first of the Nori / Pip / Oona flock).
 *
 * Uses an anatomical 8x8 `canvas.drawBitmapMesh` rig (zero per-frame allocations, zero extra RAM)
 * so Nori's crest feathers flutter independently, her head cocks curiously around her neck pivot,
 * her fluffy chest breathes organically, and she does occasional parrot wing/crest ruffles —
 * on top of 6 pixel-locked Pixar 3D expression frames and live TTS beak lip-sync.
 */
class AvatarView @JvmOverloads constructor(
    context: Context,
    attrs: AttributeSet? = null
) : View(context, attrs) {

    companion object {
        private const val MESH_W = 8
        private const val MESH_H = 8
        private const val VERTS_COUNT = (MESH_W + 1) * (MESH_H + 1)
    }

    enum class Bird(
        val id: String,
        val displayName: String,
        val wakeLabel: String,
        val cropScale: Float,
        val centerXRatio: Float,
        val topOffsetRatio: Float,
        val neckU: Float,
        val neckV: Float
    ) {
        NORI(
            id = "nori",
            displayName = "Nori",
            wakeLabel = "Hey Nori",
            cropScale = 1.54f,
            centerXRatio = 0.485f,
            topOffsetRatio = -0.0847f,
            neckU = 0.49f,
            neckV = 0.58f
        ),
        PIP(
            id = "pip",
            displayName = "Pip",
            wakeLabel = "Hey Pip",
            cropScale = 1.34f,
            centerXRatio = 0.515f,
            topOffsetRatio = 0.075f,
            neckU = 0.51f,
            neckV = 0.53f
        );

        companion object {
            fun fromId(id: String?): Bird =
                values().firstOrNull { it.id.equals(id, ignoreCase = true) } ?: NORI
        }
    }

    private enum class Frame {
        IDLE, BLINK, LISTENING, THINKING, SPEAK_MID, SPEAKING, ALERT
    }

    private var activeCompanion: Bird = Bird.NORI
    private var bitmaps: Map<Frame, Bitmap> = loadCompanionBitmaps(Bird.NORI)

    fun setCompanion(companion: Bird) {
        if (companion == activeCompanion) return
        val oldBitmaps = bitmaps
        activeCompanion = companion
        bitmaps = loadCompanionBitmaps(companion)
        oldBitmaps.values.forEach { bmp ->
            if (!bmp.isRecycled) bmp.recycle()
        }
        currentFrame = targetFrameFor(state)
        previousFrame = currentFrame
        blendProgress = 1f
        triggerHappyPulse()
        invalidate()
    }

    private fun loadCompanionBitmaps(companion: Bird): Map<Frame, Bitmap> = when (companion) {
        Bird.NORI -> mapOf(
            Frame.IDLE to decodeClean(R.drawable.nori_idle),
            Frame.BLINK to decodeClean(R.drawable.nori_blink),
            Frame.LISTENING to decodeClean(R.drawable.nori_listening),
            Frame.THINKING to decodeClean(R.drawable.nori_thinking),
            Frame.SPEAKING to decodeClean(R.drawable.nori_speaking),
            Frame.ALERT to decodeClean(R.drawable.nori_alert)
        )
        Bird.PIP -> mapOf(
            Frame.IDLE to decodeClean(R.drawable.pip_idle),
            Frame.BLINK to decodeClean(R.drawable.pip_blink),
            Frame.LISTENING to decodeClean(R.drawable.pip_listening),
            Frame.THINKING to decodeClean(R.drawable.pip_thinking),
            Frame.SPEAK_MID to decodeClean(R.drawable.pip_speaking_mid),
            Frame.SPEAKING to decodeClean(R.drawable.pip_speaking),
            Frame.ALERT to decodeClean(R.drawable.pip_alert)
        )
    }

    private var state: VisualState = VisualState.DISCONNECTED
    private var phase: Float = 0f
    private var voiceLevel: Float = 0f
    private var targetVoiceLevel: Float = 0f
    private var happyPulse: Float = 0f

    // Smooth expression crossfade
    private var currentFrame: Frame = Frame.IDLE
    private var previousFrame: Frame = Frame.IDLE
    private var blendProgress: Float = 1f

    // Natural randomized blinking
    private var framesUntilNextBlink: Int = 80
    private var blinkFramesLeft: Int = 0

    // Organic parrot head-cock while idle
    private var headTiltDeg: Float = 0f
    private var targetHeadTiltDeg: Float = 0f
    private var framesUntilHeadMove: Int = 95

    private var animating: Boolean = false

    private val basePaint = Paint(Paint.ANTI_ALIAS_FLAG or Paint.FILTER_BITMAP_FLAG)
    private val overlayPaint = Paint(Paint.ANTI_ALIAS_FLAG or Paint.FILTER_BITMAP_FLAG)
    private val wavePaint = Paint(Paint.ANTI_ALIAS_FLAG).apply { style = Paint.Style.FILL }
    private val barRect = RectF()

    // Pre-allocated mesh vertex buffer (ZERO GC allocations inside onDraw!)
    private val meshVerts = FloatArray(VERTS_COUNT * 2)

    private val tick = object : Runnable {
        override fun run() {
            if (!animating) return
            stepAnimation()
            invalidate()
            postDelayed(this, 33L) // Smooth 30 fps, gentle on Wear 3100 CPU & battery
        }
    }

    fun setState(newState: VisualState) {
        if (state == newState) return
        state = newState
        if (newState != VisualState.LISTENING && newState != VisualState.SPEAKING) {
            targetVoiceLevel = 0f
        }
        // Trigger an expressive subtle head reaction on state change
        when (newState) {
            VisualState.LISTENING -> {
                targetHeadTiltDeg = if (Random.nextBoolean()) 4.5f else -4.5f
            }
            VisualState.THINKING, VisualState.WORKING -> {
                targetHeadTiltDeg = 6.5f
            }
            VisualState.APPROVAL, VisualState.IDLE -> {
                targetHeadTiltDeg = 0f
            }
            else -> {}
        }

        val nextFrame = targetFrameFor(newState)
        if (nextFrame != currentFrame) {
            previousFrame = currentFrame
            currentFrame = nextFrame
            blendProgress = 0f
        }
        invalidate()
    }

    fun setVoiceLevel(normAmplitude: Float) {
        targetVoiceLevel = normAmplitude.coerceIn(0f, 1f)
    }

    fun triggerHappyPulse() {
        happyPulse = 1f
    }

    fun startAnimation() {
        if (animating) return
        animating = true
        post(tick)
    }

    fun stopAnimation() {
        animating = false
        removeCallbacks(tick)
    }

    override fun onDetachedFromWindow() {
        stopAnimation()
        super.onDetachedFromWindow()
    }

    private fun targetFrameFor(vs: VisualState): Frame = when (vs) {
        VisualState.DISCONNECTED, VisualState.IDLE -> Frame.IDLE
        VisualState.LISTENING -> Frame.LISTENING
        VisualState.THINKING, VisualState.WORKING -> Frame.THINKING
        VisualState.SPEAKING -> Frame.IDLE // Base is IDLE; SPEAKING blends over it via voiceLevel
        VisualState.APPROVAL -> Frame.ALERT
    }

    private fun stepAnimation() {
        phase += when (state) {
            VisualState.LISTENING -> 0.13f
            VisualState.THINKING, VisualState.WORKING -> 0.11f
            VisualState.SPEAKING -> 0.19f
            VisualState.APPROVAL -> 0.16f
            else -> 0.065f
        }

        // Fast attack / smooth decay voice metering for natural beak lip-sync
        val lerp = if (targetVoiceLevel > voiceLevel) 0.52f else 0.24f
        voiceLevel += (targetVoiceLevel - voiceLevel) * lerp
        if (state == VisualState.SPEAKING) {
            targetVoiceLevel *= 0.84f
        }

        if (happyPulse > 0f) {
            happyPulse = (happyPulse - 0.025f).coerceAtLeast(0f)
        }

        if (blendProgress < 1f) {
            blendProgress = (blendProgress + 0.25f).coerceAtMost(1f)
        }

        // Randomized natural blinking while IDLE
        if (state == VisualState.IDLE && happyPulse <= 0.05f) {
            if (blinkFramesLeft > 0) {
                blinkFramesLeft--
            } else {
                framesUntilNextBlink--
                if (framesUntilNextBlink <= 0) {
                    blinkFramesLeft = 5
                    framesUntilNextBlink = if (Random.nextFloat() < 0.22f) 12 else Random.nextInt(75, 185)
                }
            }
        } else {
            blinkFramesLeft = 0
        }

        // Curious periodic parrot head-cock while IDLE
        if (state == VisualState.IDLE) {
            framesUntilHeadMove--
            if (framesUntilHeadMove <= 0) {
                targetHeadTiltDeg = when {
                    abs(targetHeadTiltDeg) > 1.5f -> 0f // Return upright after holding a curious tilt
                    Random.nextFloat() < 0.72f -> (if (Random.nextBoolean()) 1f else -1f) * (4.5f + Random.nextFloat() * 3.5f)
                    else -> 0f
                }
                framesUntilHeadMove = Random.nextInt(55, 145)
            }
        } else if (state == VisualState.SPEAKING) {
            // Lively conversational head micro-nods while speaking
            targetHeadTiltDeg = sin((phase * 0.9).toDouble()).toFloat() * (2.2f + voiceLevel * 3.5f)
        }
        headTiltDeg += (targetHeadTiltDeg - headTiltDeg) * 0.10f
    }

    /**
     * Populates `meshVerts` with anatomical per-zone deformation:
     * - Crest feathers (v < 0.28): gentle independent breeze sway + ruffle flutter + listening perk
     * - Head/Face (v < 0.58): clean rigid parrot head-cock around neck pivot (zero eye/beak distortion)
     * - Chest & Wings (v >= 0.55): warm breathing expansion + occasional wing-edge feather ruffle
     */
    private fun updateAnatomicalMesh(left: Float, top: Float, size: Float) {
        val breathe = sin((phase * 0.75).toDouble()).toFloat()
        val breathExpand = 0.016f * breathe + (if (state == VisualState.SPEAKING) voiceLevel * 0.022f else 0f)
        val breathLift = 0.010f * breathe

        val crestSway = sin((phase * 1.15).toDouble()).toFloat() * 0.014f
        val crestLift = if (state == VisualState.LISTENING) 0.022f + voiceLevel * 0.018f else 0f

        val happyHop = -sin((happyPulse * Math.PI)).toFloat() * 0.026f
        val chirpBob = if (state == VisualState.SPEAKING) -voiceLevel * 0.016f else 0f
        val happyWiggle = if (happyPulse > 0.05f) sin((happyPulse * Math.PI * 2.0)).toFloat() * 3.0f else 0f

        val totalHeadRad = Math.toRadians((headTiltDeg + happyWiggle).toDouble()).toFloat()
        val cosH = cos(totalHeadRad.toDouble()).toFloat()
        val sinH = sin(totalHeadRad.toDouble()).toFloat()

        // Neck pivot in normalized bitmap coordinates (just below beak & cheeks)
        val neckU = activeCompanion.neckU
        val neckV = activeCompanion.neckV

        var idx = 0
        for (row in 0..MESH_H) {
            val v = row.toFloat() / MESH_H
            // Smooth head-rotation influence: 1.0 across full face & crest, smoothly easing to 0 across shoulders
            val wHead = ((0.64f - v) / 0.16f).coerceIn(0f, 1f)
            val wHeadSmooth = wHead * wHead * (3f - 2f * wHead)

            // Crest feather sway influence (top 28% only)
            val wCrestRaw = ((0.28f - v) / 0.28f).coerceIn(0f, 1f)
            val wCrest = wCrestRaw * wCrestRaw

            // Breathing chest & wing influence (lower 48%)
            val wChest = ((v - 0.52f) / 0.48f).coerceIn(0f, 1f)

            for (col in 0..MESH_W) {
                val u = col.toFloat() / MESH_W

                // 1. Rigid neck-pivot parrot head tilt (blended smoothly into shoulders)
                val du = u - neckU
                val dv = v - neckV
                val rotU = neckU + (du * cosH - dv * sinH)
                val rotV = neckV + (du * sinH + dv * cosH)
                var nu = u + (rotU - u) * wHeadSmooth
                var nv = v + (rotV - v) * wHeadSmooth

                // 2. Independent colorful crest feather flutter & perk-up
                nu += crestSway * wCrest
                nv -= crestLift * wCrest

                // 3. Organic chest breathing
                val fromCenter = u - 0.50f
                nu += fromCenter * breathExpand * wChest
                nv -= breathLift * (0.4f + 0.6f * wChest)

                // 4. Whole-body happy hop & lively chirp bounce
                nv += happyHop + chirpBob * (0.35f + 0.65f * wHeadSmooth)

                meshVerts[idx++] = left + nu * size
                meshVerts[idx++] = top + nv * size
            }
        }
    }

    override fun onDraw(canvas: Canvas) {
        super.onDraw(canvas)
        val w = width.toFloat()
        val h = height.toFloat()
        if (w <= 0f || h <= 0f) return

        // Full-bleed half-body hero crop tailored per companion so head size & eye line match cleanly
        val minDim = min(w, h)
        val size = minDim * activeCompanion.cropScale
        val left = w * activeCompanion.centerXRatio - size * 0.5f
        val top = minDim * activeCompanion.topOffsetRatio

        updateAnatomicalMesh(left, top, size)

        val masterAlpha = if (state == VisualState.DISCONNECTED) 115 else 255

        when {
            happyPulse > 0.25f && state == VisualState.IDLE -> {
                basePaint.alpha = masterAlpha
                drawMeshFrame(canvas, Frame.BLINK, basePaint)
            }
            blinkFramesLeft > 0 && state == VisualState.IDLE -> {
                basePaint.alpha = masterAlpha
                drawMeshFrame(canvas, Frame.BLINK, basePaint)
            }
            state == VisualState.SPEAKING -> {
                basePaint.alpha = masterAlpha
                if (bitmaps.containsKey(Frame.SPEAK_MID)) {
                    // Crisp opaque 3-viseme lip-sync (closed -> half-open -> wide-open) with zero ghosting
                    val syllable = 0.72f + 0.28f * sin((phase * 2.8).toDouble()).toFloat()
                    val mouthEnergy = (voiceLevel * 1.45f * syllable).coerceIn(0f, 1f)
                    val mouthFrame = when {
                        mouthEnergy < 0.14f -> Frame.IDLE
                        mouthEnergy < 0.56f -> Frame.SPEAK_MID
                        else -> Frame.SPEAKING
                    }
                    drawMeshFrame(canvas, mouthFrame, basePaint)
                } else {
                    drawMeshFrame(canvas, Frame.IDLE, basePaint)
                    val beakOpen = (voiceLevel * 2.0f).coerceIn(0f, 1f)
                    if (beakOpen > 0.04f) {
                        overlayPaint.alpha = (beakOpen * masterAlpha).toInt()
                        drawMeshFrame(canvas, Frame.SPEAKING, overlayPaint)
                    }
                }
            }
            blendProgress < 1f -> {
                basePaint.alpha = masterAlpha
                drawMeshFrame(canvas, previousFrame, basePaint)
                overlayPaint.alpha = (blendProgress * masterAlpha).toInt()
                drawMeshFrame(canvas, currentFrame, overlayPaint)
            }
            else -> {
                basePaint.alpha = masterAlpha
                drawMeshFrame(canvas, currentFrame, basePaint)
            }
        }

        // Sleek floating micro-waveform near bottom edge ONLY while active
        drawVoiceIndicator(canvas, w * 0.5f, h * 0.92f, w, h * 0.08f)
    }

    private fun drawMeshFrame(canvas: Canvas, frame: Frame, paint: Paint) {
        val bmp = bitmaps[frame] ?: return
        canvas.drawBitmapMesh(bmp, MESH_W, MESH_H, meshVerts, 0, null, 0, paint)
    }

    private fun drawVoiceIndicator(
        canvas: Canvas,
        cx: Float,
        cy: Float,
        width: Float,
        zoneH: Float
    ) {
        when (state) {
            VisualState.LISTENING, VisualState.SPEAKING -> {
                val color = if (state == VisualState.LISTENING) {
                    Color.rgb(52, 211, 153)
                } else if (activeCompanion == Bird.PIP) {
                    Color.rgb(251, 146, 60)
                } else {
                    Color.rgb(56, 217, 255)
                }
                wavePaint.color = color
                val barW = width * 0.025f
                val gap = width * 0.050f
                val maxBarH = zoneH * 0.90f
                val minBarH = zoneH * 0.30f
                for (i in -2..2) {
                    val weight = 1f - abs(i) * 0.20f
                    val wave = (sin((phase * 2.4 + i * 0.9).toDouble()).toFloat() + 1f) * 0.5f
                    val h = minBarH + (maxBarH - minBarH) * (voiceLevel * weight * 0.72f + wave * 0.28f)
                    val bx = cx + i * gap
                    barRect.set(bx - barW * 0.5f, cy - h * 0.5f, bx + barW * 0.5f, cy + h * 0.5f)
                    canvas.drawRoundRect(barRect, barW, barW, wavePaint)
                }
            }
            VisualState.THINKING, VisualState.WORKING -> {
                val color = if (state == VisualState.WORKING) {
                    Color.rgb(251, 191, 36)
                } else {
                    Color.rgb(167, 139, 250)
                }
                val dotR = zoneH * 0.15f
                val gap = width * 0.055f
                for (i in -1..1) {
                    val pulse = (sin((phase * 2.2 - i * 0.85).toDouble()).toFloat() + 1f) * 0.5f
                    wavePaint.color = Color.argb((90 + pulse * 165).toInt(), Color.red(color), Color.green(color), Color.blue(color))
                    canvas.drawCircle(cx + i * gap, cy, dotR * (0.75f + pulse * 0.45f), wavePaint)
                }
            }
            VisualState.APPROVAL -> {
                val pulse = (sin((phase * 2.5).toDouble()).toFloat() + 1f) * 0.5f
                wavePaint.color = Color.argb((130 + pulse * 125).toInt(), 251, 146, 60)
                val barW = width * 0.22f
                val barH = zoneH * 0.22f
                barRect.set(cx - barW * 0.5f, cy - barH * 0.5f, cx + barW * 0.5f, cy + barH * 0.5f)
                canvas.drawRoundRect(barRect, barH, barH, wavePaint)
            }
            else -> {}
        }
    }

    private fun decodeClean(resId: Int): Bitmap {
        val opts = BitmapFactory.Options().apply {
            inPreferredConfig = Bitmap.Config.ARGB_8888
        }
        return BitmapFactory.decodeResource(resources, resId, opts)
    }
}
