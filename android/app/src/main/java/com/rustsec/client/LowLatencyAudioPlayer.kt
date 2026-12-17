package com.rustsec.client

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.util.Log
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Smooth Jitter-Buffered 48 kHz Stereo PCM16 AudioTrack player matching Rustsec's 10 ms IMA-ADPCM frames.
 * - Uses a dedicated high-priority audio thread with blocking writes so WAN jitter never causes crackles.
 * - Pre-buffers 4 frames (40 ms) on startup/underrun and caps max queue depth at 10 frames (100 ms)
 *   so audio stays silky smooth AND tightly synced to live video!
 */
class LowLatencyAudioPlayer {
    private var track: AudioTrack? = null
    private val queue = ArrayBlockingQueue<ByteArray>(32)
    private val running = AtomicBoolean(true)
    private var playThread: Thread? = null

    @Volatile
    var enabled: Boolean = true

    init {
        try {
            val sampleRate = 48_000
            val minBuf = AudioTrack.getMinBufferSize(
                sampleRate,
                AudioFormat.CHANNEL_OUT_STEREO,
                AudioFormat.ENCODING_PCM_16BIT
            )
            // 10ms stereo 48kHz PCM16 = 480 * 2 ch * 2 bytes = 1920 bytes.
            // Use ~80ms AudioTrack buffer so 40-50ms WAN jitter never starves hardware playback!
            val bufBytes = maxOf(minBuf * 2, 1920 * 8)

            val audioTrack = AudioTrack.Builder()
                .setAudioAttributes(
                    AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_MEDIA)
                        .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE)
                        .build()
                )
                .setAudioFormat(
                    AudioFormat.Builder()
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                        .setSampleRate(sampleRate)
                        .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO)
                        .build()
                )
                .setBufferSizeInBytes(bufBytes)
                .setTransferMode(AudioTrack.MODE_STREAM)
                .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
                .build()

            audioTrack.play()
            track = audioTrack

            playThread = Thread({
                var priming = true
                while (running.get()) {
                    try {
                        if (priming) {
                            // Wait for 4 frames (40 ms cushion) before draining after silence/underrun
                            if (queue.size < 4) {
                                Thread.sleep(8)
                                continue
                            }
                            priming = false
                        }
                        val chunk = queue.poll(60, TimeUnit.MILLISECONDS)
                        if (chunk == null) {
                            priming = true
                            continue
                        }
                        if (enabled) {
                            audioTrack.write(chunk, 0, chunk.size, AudioTrack.WRITE_BLOCKING)
                        }
                    } catch (_: InterruptedException) {
                        break
                    } catch (_: Exception) {
                    }
                }
            }, "rustsec-audio-out").apply {
                priority = Thread.MAX_PRIORITY
                start()
            }
        } catch (e: Exception) {
            Log.w("RustsecAudio", "AudioTrack init failed: ${e.message}")
        }
    }

    fun writePcm16(bytes: ByteArray) {
        if (!enabled || bytes.isEmpty() || !running.get()) return
        // Keep max latency bounded (<100ms): drop oldest frame if burst builds up
        while (queue.size >= 10) {
            queue.poll()
        }
        queue.offer(bytes)
    }

    fun release() {
        running.set(false)
        playThread?.interrupt()
        try {
            playThread?.join(200)
        } catch (_: Exception) {
        }
        playThread = null
        queue.clear()
        try {
            track?.stop()
        } catch (_: Exception) {
        }
        try {
            track?.release()
        } catch (_: Exception) {
        }
        track = null
    }
}
