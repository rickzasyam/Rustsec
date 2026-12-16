package com.rustsec.client

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.util.Log

/**
 * Low-latency 48 kHz Stereo PCM16 AudioTrack player matching Rustsec's 10 ms IMA-ADPCM frames.
 */
class LowLatencyAudioPlayer {
    private var track: AudioTrack? = null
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
            // Keep tight low-latency buffer (~20-30ms) so game audio stays locked to video
            val bufBytes = maxOf(minBuf, 1920 * 2)

            val audioTrack = AudioTrack.Builder()
                .setAudioAttributes(
                    AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_GAME)
                        .setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION)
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
        } catch (e: Exception) {
            Log.w("RustsecAudio", "AudioTrack init failed: ${e.message}")
        }
    }

    fun writePcm16(bytes: ByteArray) {
        if (!enabled || bytes.isEmpty()) return
        try {
            track?.write(bytes, 0, bytes.size, AudioTrack.WRITE_NON_BLOCKING)
        } catch (_: Exception) {
        }
    }

    fun release() {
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
