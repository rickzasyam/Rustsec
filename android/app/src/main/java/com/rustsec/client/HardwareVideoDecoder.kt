package com.rustsec.client

import android.media.MediaCodec
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.view.Surface
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Ultra-Low-Latency Hardware Video Decoder tuned for Xiaomi 11T (MediaTek Dimensity 1200-Ultra, 120Hz).
 * - Decodes H.265 or H.264, whichever the PC sends.
 * - Asks for real-time `KEY_PRIORITY = 0` and low latency: `KEY_LOW_LATENCY` (Android 11+) and
 *   `vdec-lowlatency` (MediaTek's own). No `KEY_OPERATING_RATE` at its maximum: a decoder that has to
 *   keep a rate it cannot reach may crash.
 * - Renders zero-copy straight to the GPU TextureView Surface for 120fps playback + smooth pinch-to-zoom.
 */
class HardwareVideoDecoder(
    private val surface: Surface,
    private val onShown: (id: Int) -> Unit,
    /** Something for the log of the PC. */
    private val onNote: (text: String) -> Unit
) {
    private var codec: MediaCodec? = null
    private var currentHevc = false
    private var currentWidth = 0
    private var currentHeight = 0
    private var lastId = 0
    private var released = false
    private val running = AtomicBoolean(false)
    private var outputThread: Thread? = null
    private val lock = Any()

    /** False if a picture that stands on its own has to come first. */
    fun feedFrame(id: Int, hevc: Boolean, key: Boolean, width: Int, height: Int, data: ByteArray): Boolean {
        synchronized(lock) {
            // The last picture may still be on its way when the screen closes.
            if (released) return true
            // The numbers start again with every connection.
            if (codec == null || id <= lastId || hevc != currentHevc || width != currentWidth || height != currentHeight) {
                if (!key || !surface.isValid || !configure(hevc, width, height)) return false
            }
            val mc = codec ?: return false
            try {
                // Better late than left out: every picture builds on the one before it. A decoder may
                // need a moment to get going, and starting it again would take even longer.
                val input = mc.dequeueInputBuffer(2_000_000)
                val buffer = if (input >= 0) mc.getInputBuffer(input) else null
                if (buffer != null && data.size <= buffer.capacity()) {
                    buffer.clear()
                    buffer.put(data)
                    val flags = if (key) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
                    // The time only carries the number to the other end of the decoder.
                    mc.queueInputBuffer(input, 0, data.size, id * MICROS_PER_PICTURE, flags)
                    lastId = id
                    return true
                }
                note("The decoder has no room for picture $id (${data.size} bytes)")
            } catch (e: Exception) {
                note("The decoder failed, starting over: ${e.message}")
            }
            releaseLocked()
            return false
        }
    }

    private fun configure(hevc: Boolean, width: Int, height: Int): Boolean {
        releaseLocked()
        val mime = if (hevc) MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC

        // Request 120Hz frame rate directly on the surface (Android 11+ / Xiaomi 11T!)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            try {
                surface.setFrameRate(120f, Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE)
            } catch (_: Exception) {
            }
        }

        fun tryStart(quick: Boolean): MediaCodec? {
            var mc: MediaCodec? = null
            return try {
                mc = MediaCodec.createDecoderByType(mime)
                val fmt = MediaFormat.createVideoFormat(mime, width, height)
                fmt.setInteger(MediaFormat.KEY_PRIORITY, 0)
                fmt.setInteger(MediaFormat.KEY_FRAME_RATE, 120)
                fmt.setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, width * height)

                if (quick) {
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                        fmt.setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                    }
                    fmt.setInteger("vdec-lowlatency", 1)
                }

                mc.configure(fmt, surface, null, 0)
                mc.start()
                val promised = mc.codecInfo.getCapabilitiesForType(mime).isFeatureSupported("low-latency")
                note("${mc.name} started: ${width}x${height}, quick=$quick, promised=$promised", AppLog::info)
                mc
            } catch (e: Exception) {
                note("MediaCodec configure (quick=$quick) failed: ${e.message}")
                mc?.release()
                null
            }
        }

        // A phone that knows H.265 gets H.264 only after the other one failed: nothing special any more.
        val careful = !hevc && knowsHevc()
        val mc = (if (careful) null else tryStart(quick = true)) ?: tryStart(quick = false) ?: run {
            note("MediaCodec failed to initialize for $mime ${width}x${height}", AppLog::err)
            return false
        }
        codec = mc
        currentHevc = hevc
        currentWidth = width
        currentHeight = height
        running.set(true)

        outputThread = Thread({
            val info = MediaCodec.BufferInfo()
            while (running.get()) {
                try {
                    val outIdx = mc.dequeueOutputBuffer(info, 10_000)
                    if (outIdx >= 0) {
                        // Release immediately for display (render=true) -> zero presentation queue delay!
                        mc.releaseOutputBuffer(outIdx, true)
                        onShown((info.presentationTimeUs / MICROS_PER_PICTURE).toInt())
                    }
                } catch (e: Exception) {
                    if (running.get()) note("The decoder stopped: ${e.message}")
                    break
                }
            }
        }, "rustsec-mediacodec-out").apply {
            priority = Thread.MAX_PRIORITY
            start()
        }

        return true
    }

    private fun note(text: String, log: (String) -> Unit = AppLog::warn) {
        log(text)
        onNote(text)
    }

    fun release() {
        synchronized(lock) {
            released = true
            releaseLocked()
            surface.release()
        }
    }

    private fun releaseLocked() {
        running.set(false)
        try {
            outputThread?.join(150)
        } catch (_: Exception) {
        }
        outputThread = null
        try {
            codec?.stop()
        } catch (_: Exception) {
        }
        try {
            codec?.release()
        } catch (_: Exception) {
        }
        codec = null
    }

    companion object {
        private const val MICROS_PER_PICTURE = 8_333L

        /** Whether this phone decodes H.265 in hardware, which looks better than H.264 at the same speed. */
        fun knowsHevc(): Boolean = MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos.any { codec ->
            !codec.isEncoder &&
                codec.supportedTypes.any { it.equals(MediaFormat.MIMETYPE_VIDEO_HEVC, ignoreCase = true) } &&
                (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q || codec.isHardwareAccelerated)
        }
    }
}
