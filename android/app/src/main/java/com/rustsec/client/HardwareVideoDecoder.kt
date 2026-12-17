package com.rustsec.client

import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Build
import android.util.Log
import android.view.Surface
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Ultra-Low-Latency Hardware Video Decoder tuned for Xiaomi 11T (MediaTek Dimensity 1200-Ultra, 120Hz).
 * - Automatically selects HEVC (`video/hevc`) or H.264 (`video/avc`) matching the RTX 3070 host stream.
 * - Enables Android 11+ `KEY_LOW_LATENCY`, `KEY_OPERATING_RATE`, real-time `KEY_PRIORITY = 0`,
 *   and MediaTek vendor low-latency flag (`vendor.mtk.ext.vdec.low-latency = 1`).
 * - Renders zero-copy straight to the GPU TextureView Surface for 120fps playback + smooth pinch-to-zoom.
 */
class HardwareVideoDecoder(private val surface: Surface) {
    private var codec: MediaCodec? = null
    private var currentCodecId: Int = -1
    private var currentWidth: Int = 0
    private var currentHeight: Int = 0
    private var ptsCounter: Long = 0
    private var receivedFirstKeyframe: Boolean = false
    private val running = AtomicBoolean(false)
    private var outputThread: Thread? = null
    private val lock = Any()

    fun feedFrame(
        codecId: Int,
        width: Int,
        height: Int,
        isKeyframe: Boolean,
        data: ByteArray
    ) {
        if (data.isEmpty() || !surface.isValid) return

        synchronized(lock) {
            val frameIsKey = isKeyframe || containsConfigOrIdrNal(codecId, data)
            if (codec == null || codecId != currentCodecId || width != currentWidth || height != currentHeight) {
                if (!frameIsKey) {
                    // Wait for the first complete IDR/VPS/SPS keyframe so MediaTek MediaCodec starts cleanly
                    return
                }
                if (!configure(codecId, width, height)) {
                    return
                }
                receivedFirstKeyframe = false
            }

            if (!receivedFirstKeyframe) {
                if (!frameIsKey) return
                receivedFirstKeyframe = true
            }

            val mc = codec ?: return
            try {
                val inputIndex = mc.dequeueInputBuffer(8_000)
                if (inputIndex >= 0) {
                    val inputBuf = mc.getInputBuffer(inputIndex) ?: return
                    inputBuf.clear()
                    if (data.size <= inputBuf.capacity()) {
                        inputBuf.put(data)
                        val ptsUs = ptsCounter * 8_333L // 120Hz timestamp pacing
                        ptsCounter++
                        val flags = if (frameIsKey) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
                        mc.queueInputBuffer(inputIndex, 0, data.size, ptsUs, flags)
                    }
                }
            } catch (e: Exception) {
                AppLog.warn("Decoder feedFrame error, resetting: ${e.message}")
                releaseLocked()
            }
        }
    }

    /** Inspects Annex-B start codes (`00 00 01` or `00 00 00 01`) for HEVC VPS/SPS/IDR or H.264 SPS/IDR. */
    private fun containsConfigOrIdrNal(codecId: Int, data: ByteArray): Boolean {
        val limit = minOf(data.size - 4, 256)
        var i = 0
        while (i < limit) {
            val is3 = data[i].toInt() == 0 && data[i + 1].toInt() == 0 && data[i + 2].toInt() == 1
            val is4 = i + 4 < data.size && data[i].toInt() == 0 && data[i + 1].toInt() == 0 &&
                data[i + 2].toInt() == 0 && data[i + 3].toInt() == 1
            if (is3 || is4) {
                val nalIdx = if (is4) i + 4 else i + 3
                if (nalIdx < data.size) {
                    val b = data[nalIdx].toInt() and 0xFF
                    if (codecId == 1 || codecId == 2) {
                        val nalType = (b shr 1) and 0x3F
                        // HEVC: 32=VPS, 33=SPS, 34=PPS, 19/20=IDR
                        if (nalType == 32 || nalType == 33 || nalType == 19 || nalType == 20) return true
                    } else if (codecId == 3) {
                        val nalType = b and 0x1F
                        // H.264: 7=SPS, 8=PPS, 5=IDR
                        if (nalType == 7 || nalType == 5) return true
                    }
                }
                i = nalIdx + 1
            } else {
                i++
            }
        }
        return false
    }

    private fun configure(codecId: Int, width: Int, height: Int): Boolean {
        releaseLocked()

        val mime = when (codecId) {
            1, 2 -> MediaFormat.MIMETYPE_VIDEO_HEVC // Hevc10Bit / Hevc444
            3 -> MediaFormat.MIMETYPE_VIDEO_AVC     // H264
            else -> return false
        }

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
        currentCodecId = codecId
        currentWidth = width
        currentHeight = height
        ptsCounter = 0
        running.set(true)

        outputThread = Thread({
            val info = MediaCodec.BufferInfo()
            while (running.get()) {
                try {
                    val outIdx = mc.dequeueOutputBuffer(info, 10_000)
                    if (outIdx >= 0) {
                        // Release immediately for display (render=true) -> zero presentation queue delay!
                        mc.releaseOutputBuffer(outIdx, true)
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
            releaseLocked()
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
        private const val TAG = "RustsecDecoder"
    }
}
