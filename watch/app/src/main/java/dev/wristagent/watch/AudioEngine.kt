package dev.wristagent.watch

import android.annotation.SuppressLint
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.AudioTrack
import android.media.MediaRecorder
import android.util.Log
import java.util.ArrayDeque
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.math.max
import kotlin.math.sqrt

/**
 * Low-level 16 kHz mono PCM microphone capture (manual tap-to-talk + auto-calibrating
 * hands-free energy VAD with 600ms pre-roll & guaranteed silence endpointing) and
 * dynamic-rate PCM speaker playback with live RMS metering for beak lip-sync.
 */
class AudioEngine {

    companion object {
        private const val TAG = "ByrdAudio"
        const val CAPTURE_SAMPLE_RATE = 16_000
        private const val CHUNK_BYTES = 3_200 // 100 ms of 16 kHz 16-bit mono PCM
        private const val CALIBRATION_CHUNKS = 7 // 700 ms room noise-floor calibration on arm/resume
        private const val PREROLL_CHUNKS = 6     // 600 ms pre-roll so "Hey Nori" is never clipped
        private const val SPEECH_CONFIRM_CHUNKS = 2
        private const val SILENCE_END_CHUNKS = 6 // ~0.6 s of silence ends utterance snappily
        private const val MAX_UTTERANCE_CHUNKS = 100 // 10 s cap per hands-free utterance
    }

    private val recording = AtomicBoolean(false)
    private var recordThread: Thread? = null

    private val handsFreeRunning = AtomicBoolean(false)
    private val handsFreePaused = AtomicBoolean(false)
    private var handsFreeThread: Thread? = null

    @Volatile
    private var audioTrack: AudioTrack? = null
    private val trackLock = Any()

    @SuppressLint("MissingPermission")
    fun startRecording(
        onChunk: (ByteArray) -> Unit,
        onAmplitude: (Float) -> Unit,
        onAutoStop: () -> Unit,
        onError: (String) -> Unit
    ): Boolean {
        stopHandsFreeMonitor()
        if (!recording.compareAndSet(false, true)) return false

        val recorder = createRecorder(onError) ?: run {
            recording.set(false)
            return false
        }

        recordThread = Thread({
            val buf = ByteArray(CHUNK_BYTES)
            var heardVoice = false
            var silentChunks = 0
            var totalChunks = 0
            var noiseFloor = 0.005f

            try {
                while (recording.get()) {
                    val read = recorder.read(buf, 0, buf.size)
                    if (read > 0) {
                        val slice = buf.copyOf(read)
                        val rawRms = computeRawRms(slice)
                        onChunk(slice)
                        onAmplitude(micVisualAmplitude(rawRms))
                        totalChunks++

                        val speechThr = max(noiseFloor * 2.2f, noiseFloor + 0.006f)
                        val silenceThr = max(noiseFloor * 1.45f, noiseFloor + 0.0025f)

                        if (!heardVoice) {
                            if (rawRms >= speechThr) {
                                heardVoice = true
                                silentChunks = 0
                            } else {
                                noiseFloor = (noiseFloor * 0.90f + rawRms * 0.10f).coerceIn(0.0015f, 0.06f)
                                // Auto-cancel if user tapped and said nothing for 5 seconds
                                if (totalChunks >= 50) {
                                    recording.set(false)
                                    onAutoStop()
                                    break
                                }
                            }
                        } else {
                            if (rawRms <= silenceThr) {
                                silentChunks++
                            } else {
                                silentChunks = 0
                            }
                            // Auto-send after ~0.8s of silence once user finishes speaking (or 15s max)
                            if (silentChunks >= 8 || totalChunks >= 150) {
                                Log.d(TAG, "Manual tap auto-stop chunks=$totalChunks silent=$silentChunks")
                                recording.set(false)
                                onAutoStop()
                                break
                            }
                        }
                    } else if (read < 0) {
                        recording.set(false)
                        onError("Mic read error ($read)")
                        break
                    }
                }
            } finally {
                releaseRecorder(recorder)
            }
        }, "ByrdManualRecord").apply { start() }

        return true
    }

    fun stopRecording() {
        if (recording.compareAndSet(true, false)) {
            recordThread?.join(350)
            recordThread = null
        }
    }

    /**
     * Auto-calibrating (<1% CPU) edge energy VAD.
     * Calibrates to your room's actual ambient noise floor for 700ms on arm/resume, sends ZERO
     * audio while quiet, streams 600ms pre-roll + speech once voice rises clearly above room noise,
     * and reliably ends after ~0.9s of silence.
     */
    @SuppressLint("MissingPermission")
    fun startHandsFreeMonitor(
        onSpeechStart: () -> Boolean,
        onChunk: (ByteArray) -> Unit,
        onAmplitude: (Float) -> Unit,
        onSpeechEnd: () -> Unit,
        onError: (String) -> Unit
    ): Boolean {
        if (recording.get()) return false
        if (!handsFreeRunning.compareAndSet(false, true)) return true
        handsFreePaused.set(false)

        val recorder = createRecorder(onError) ?: run {
            handsFreeRunning.set(false)
            return false
        }

        handsFreeThread = Thread({
            val buf = ByteArray(CHUNK_BYTES)
            val preRoll = ArrayDeque<ByteArray>(PREROLL_CHUNKS + 1)

            var calibratingLeft = CALIBRATION_CHUNKS
            var calibrationSum = 0f
            var noiseFloor = 0.015f

            var wasPaused = false
            var inSpeech = false
            var loudStreak = 0
            var silentStreak = 0
            var speechChunks = 0

            try {
                while (handsFreeRunning.get()) {
                    val read = recorder.read(buf, 0, buf.size)
                    if (read < 0) {
                        handsFreeRunning.set(false)
                        onError("Mic read error ($read)")
                        break
                    }
                    if (read == 0) continue

                    if (handsFreePaused.get()) {
                        wasPaused = true
                        if (inSpeech) {
                            inSpeech = false
                            loudStreak = 0
                            silentStreak = 0
                            speechChunks = 0
                            onAmplitude(0f)
                        }
                        preRoll.clear()
                        continue
                    }

                    // Re-calibrate briefly after coming back from TTS playback / pause
                    if (wasPaused) {
                        wasPaused = false
                        calibratingLeft = CALIBRATION_CHUNKS
                        calibrationSum = 0f
                        preRoll.clear()
                    }

                    val slice = buf.copyOf(read)
                    val rawRms = computeRawRms(slice)

                    if (calibratingLeft > 0) {
                        calibrationSum += rawRms
                        calibratingLeft--
                        if (preRoll.size >= PREROLL_CHUNKS) preRoll.removeFirst()
                        preRoll.addLast(slice)
                        if (calibratingLeft == 0) {
                            noiseFloor = (calibrationSum / CALIBRATION_CHUNKS).coerceIn(0.0015f, 0.08f)
                            Log.d(TAG, "VAD calibrated noiseFloor=$noiseFloor")
                        }
                        continue
                    }

                    // Tuned to OW19W8 mic curve (~0.004 quiet floor -> ~0.010 start / ~0.0065 end)
                    val startThreshold = max(noiseFloor * 2.2f, noiseFloor + 0.006f)
                    val endThreshold = max(noiseFloor * 1.45f, noiseFloor + 0.0025f)

                    if (!inSpeech) {
                        if (preRoll.size >= PREROLL_CHUNKS) preRoll.removeFirst()
                        preRoll.addLast(slice)

                        if (rawRms >= startThreshold) {
                            loudStreak++
                            if (loudStreak >= SPEECH_CONFIRM_CHUNKS) {
                                if (onSpeechStart()) {
                                    Log.d(TAG, "VAD speech start rms=$rawRms floor=$noiseFloor thr=$startThreshold")
                                    inSpeech = true
                                    silentStreak = 0
                                    speechChunks = 0
                                    while (preRoll.isNotEmpty()) {
                                        onChunk(preRoll.removeFirst())
                                        speechChunks++
                                    }
                                    onAmplitude(micVisualAmplitude(rawRms))
                                } else {
                                    loudStreak = 0
                                }
                            }
                        } else {
                            loudStreak = 0
                            // Track gradual room noise changes smoothly
                            noiseFloor = (noiseFloor * 0.92f + rawRms * 0.08f).coerceIn(0.0015f, 0.08f)
                        }
                    } else {
                        onChunk(slice)
                        onAmplitude(micVisualAmplitude(rawRms))
                        speechChunks++

                        if (rawRms <= endThreshold) {
                            silentStreak++
                        } else {
                            silentStreak = 0
                        }

                        if (silentStreak >= SILENCE_END_CHUNKS || speechChunks >= MAX_UTTERANCE_CHUNKS) {
                            Log.d(TAG, "VAD speech end chunks=$speechChunks silentStreak=$silentStreak")
                            inSpeech = false
                            loudStreak = 0
                            silentStreak = 0
                            speechChunks = 0
                            preRoll.clear()
                            onAmplitude(0f)
                            onSpeechEnd()
                        }
                    }
                }
            } finally {
                releaseRecorder(recorder)
            }
        }, "ByrdHandsFreeVAD").apply { start() }

        return true
    }

    fun setHandsFreePaused(paused: Boolean) {
        handsFreePaused.set(paused)
    }

    fun stopHandsFreeMonitor() {
        if (handsFreeRunning.compareAndSet(true, false)) {
            handsFreeThread?.join(350)
            handsFreeThread = null
        }
    }

    @SuppressLint("MissingPermission")
    private fun createRecorder(onError: (String) -> Unit): AudioRecord? {
        val recorder = try {
            val minBuf = AudioRecord.getMinBufferSize(
                CAPTURE_SAMPLE_RATE,
                AudioFormat.CHANNEL_IN_MONO,
                AudioFormat.ENCODING_PCM_16BIT
            )
            if (minBuf <= 0) {
                onError("Mic buffer unavailable")
                return null
            }

            AudioRecord(
                MediaRecorder.AudioSource.MIC,
                CAPTURE_SAMPLE_RATE,
                AudioFormat.CHANNEL_IN_MONO,
                AudioFormat.ENCODING_PCM_16BIT,
                minBuf.coerceAtLeast(CHUNK_BYTES * 2)
            )
        } catch (t: Throwable) {
            onError(t.message ?: "Mic init failed")
            return null
        }

        if (recorder.state != AudioRecord.STATE_INITIALIZED) {
            recorder.release()
            onError("Mic not initialized")
            return null
        }

        return try {
            recorder.startRecording()
            recorder
        } catch (t: Throwable) {
            recorder.release()
            onError(t.message ?: "Mic busy")
            null
        }
    }

    private fun releaseRecorder(recorder: AudioRecord) {
        try {
            recorder.stop()
        } catch (_: Throwable) {
        }
        recorder.release()
    }

    fun startPlayback(sampleRate: Int): Boolean {
        synchronized(trackLock) {
            stopPlaybackLocked()
            return try {
                val minBuf = AudioTrack.getMinBufferSize(
                    sampleRate,
                    AudioFormat.CHANNEL_OUT_MONO,
                    AudioFormat.ENCODING_PCM_16BIT
                )
                if (minBuf <= 0) return false

                val track = AudioTrack.Builder()
                    .setAudioAttributes(
                        AudioAttributes.Builder()
                            .setUsage(AudioAttributes.USAGE_ASSISTANT)
                            .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                            .build()
                    )
                    .setAudioFormat(
                        AudioFormat.Builder()
                            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                            .setSampleRate(sampleRate)
                            .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                            .build()
                    )
                    .setBufferSizeInBytes(minBuf.coerceAtLeast(8192) * 2)
                    .setTransferMode(AudioTrack.MODE_STREAM)
                    .build()

                track.play()
                audioTrack = track
                true
            } catch (_: Throwable) {
                audioTrack = null
                false
            }
        }
    }

    /** Writes a PCM chunk to the watch speaker and returns normalized loudness (0..1) for lip-sync. */
    fun writePlaybackChunk(pcm: ByteArray): Float {
        val amp = visualAmplitude(computeRawRms(pcm))
        synchronized(trackLock) {
            try {
                audioTrack?.write(pcm, 0, pcm.size)
            } catch (_: Throwable) {
            }
        }
        return amp
    }

    fun stopPlayback() {
        synchronized(trackLock) {
            stopPlaybackLocked()
        }
    }

    /**
     * Plays a crisp, pleasant 140ms rising two-note Alexa/bird wake chime directly on the watch
     * (0ms network latency, synthesized in memory with smooth fade envelopes).
     */
    fun playWakeChime() {
        Thread({
            val sr = 16_000
            val notes = arrayOf(783.99 to 0.065, 1174.66 to 0.095) // G5 -> D6 bright warm fifth
            val totalSamples = notes.sumOf { (sr * it.second).toInt() }
            val pcm = ByteArray(totalSamples * 2)
            var outIdx = 0
            for ((freq, secs) in notes) {
                val n = (sr * secs).toInt()
                for (i in 0 until n) {
                    val t = i.toDouble() / sr
                    val attack = (i / (sr * 0.008)).coerceAtMost(1.0)
                    val decay = (1.0 - i.toDouble() / n).coerceIn(0.0, 1.0)
                    val env = attack * decay * decay
                    val s = (kotlin.math.sin(2.0 * Math.PI * freq * t) * env * 0.35 * Short.MAX_VALUE)
                        .toInt()
                        .coerceIn(Short.MIN_VALUE.toInt(), Short.MAX_VALUE.toInt())
                    pcm[outIdx++] = (s and 0xFF).toByte()
                    pcm[outIdx++] = ((s shr 8) and 0xFF).toByte()
                }
            }

            try {
                val minBuf = AudioTrack.getMinBufferSize(
                    sr,
                    AudioFormat.CHANNEL_OUT_MONO,
                    AudioFormat.ENCODING_PCM_16BIT
                ).coerceAtLeast(pcm.size)

                val track = AudioTrack.Builder()
                    .setAudioAttributes(
                        AudioAttributes.Builder()
                            .setUsage(AudioAttributes.USAGE_ASSISTANCE_SONIFICATION)
                            .setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION)
                            .build()
                    )
                    .setAudioFormat(
                        AudioFormat.Builder()
                            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                            .setSampleRate(sr)
                            .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                            .build()
                    )
                    .setBufferSizeInBytes(minBuf)
                    .setTransferMode(AudioTrack.MODE_STATIC)
                    .build()

                track.write(pcm, 0, pcm.size)
                track.play()
                Thread.sleep(210L)
                track.stop()
                track.release()
            } catch (_: Throwable) {
            }
        }, "ByrdWakeChime").start()
    }

    private fun stopPlaybackLocked() {
        audioTrack?.let { track ->
            try {
                track.pause()
                track.flush()
                track.stop()
            } catch (_: Throwable) {
            }
            track.release()
        }
        audioTrack = null
    }

    fun release() {
        stopRecording()
        stopHandsFreeMonitor()
        stopPlayback()
    }

    /** Raw normalized RMS in 0..1 (unscaled, suitable for adaptive noise-floor VAD). */
    private fun computeRawRms(pcm: ByteArray): Float {
        var sum = 0.0
        var count = 0
        var i = 0
        while (i + 1 < pcm.size) {
            val lo = pcm[i].toInt() and 0xFF
            val hi = pcm[i + 1].toInt() shl 8
            val sample = (hi or lo).toShort().toDouble() / 32768.0
            sum += sample * sample
            count++
            i += 2
        }
        if (count == 0) return 0f
        return sqrt(sum / count).toFloat().coerceIn(0f, 1f)
    }

    private fun micVisualAmplitude(rawRms: Float): Float = (rawRms * 14.0f).coerceIn(0f, 1f)

    private fun visualAmplitude(rawRms: Float): Float = (rawRms * 4.5f).coerceIn(0f, 1f)
}
