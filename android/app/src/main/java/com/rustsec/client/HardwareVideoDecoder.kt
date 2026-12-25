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
 * - Enables Android 11+ `KEY_LOW_LATENCY`, `KEY_OPERATING_RATE`, real-time `KEY_PRIORITY = 0`,
 *   and MediaTek vendor low-latency flag (`vendor.mtk.ext.vdec.low-latency = 1`).
 * - Renders zero-copy straight to the GPU TextureView Surface for 120fps playback + smooth pinch-to-zoom.
 */
class HardwareVideoDecoder(private val surface: Surface, private val onShown: (id: Int) -> Unit) {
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
                AppLog.warn("The decoder has no room for picture $id (${data.size} bytes)")
            } catch (e: Exception) {
                AppLog.warn("The decoder failed, starting over: ${e.message}")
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

        fun tryStart(useMtkVendorKey: Boolean): MediaCodec? {
            return try {
                val mc = MediaCodec.createDecoderByType(mime)
                val fmt = MediaFormat.createVideoFormat(mime, width, height)
                fmt.setInteger(MediaFormat.KEY_PRIORITY, 0)
                fmt.setInteger(MediaFormat.KEY_OPERATING_RATE, Short.MAX_VALUE.toInt())
                fmt.setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, width * height)

                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    fmt.setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                }
                if (useMtkVendorKey) {
                    fmt.setInteger("vendor.mtk.ext.vdec.low-latency", 1)
                }

                mc.configure(fmt, surface, null, 0)
                mc.start()
                mc
            } catch (e: Exception) {
                AppLog.warn("MediaCodec configure (mtk=$useMtkVendorKey) failed: ${e.message}")
                null
            }
        }

        val mc = tryStart(useMtkVendorKey = true) ?: tryStart(useMtkVendorKey = false) ?: run {
            AppLog.err("MediaCodec failed to initialize for $mime ${width}x${height}")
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
                } catch (_: Exception) {
                    break
                }
            }
        }, "rustsec-mediacodec-out").apply {
            priority = Thread.MAX_PRIORITY
            start()
        }

        AppLog.info("Hardware MediaCodec started: $mime ${width}x${height} (120Hz low-latency)")
        return true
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
