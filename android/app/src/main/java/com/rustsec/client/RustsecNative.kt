package com.rustsec.client

import android.content.Context

/** What Rust tells the app, from threads of its own. */
interface StreamCallback {
    /** False if the decoder can only go on with a picture that stands on its own. */
    fun onVideoFrame(id: Int, hevc: Boolean, key: Boolean, width: Int, height: Int, data: ByteArray): Boolean
    fun onAudioPcm(pcm16Bytes: ByteArray)
    /** Holds until the next call. */
    fun onGamepadRumble(largeMotor: Int, smallMotor: Int)
    /** Something the user should know, or nothing any more. */
    fun onStatus(text: String)
    fun onStats(line: String)
    fun onDisconnected(reason: String)
}

object RustsecNative {
    init {
        System.loadLibrary("rustsec_android")
    }

    /** Before anything else. */
    external fun nativeStart(context: Context)
    external fun nativeLog(): String

    /** {"secret"} to keep, or {"error"} to show. */
    external fun nativeSignIn(username: String, password: String): String

    /** {"code", "pcs", "trouble"}. Takes a few seconds; `known` is the last list of "pcs". */
    external fun nativeFindPcs(secret: String, known: String): String

    /** `pc` is one of the "pcs". All calls with a handle may also come after the end. */
    external fun nativeStartSession(
        secret: String,
        pc: String,
        name: String,
        hz: Int,
        hevc: Boolean,
        smoothFirst: Boolean,
        callback: StreamCallback
    ): Long

    /** Zero to 65535 across the screen of the PC, and a bit for every button that is down. */
    external fun nativeSendMouse(handle: Long, x: Int, y: Int, buttons: Int, wheelDelta: Int)
    external fun nativeSendKey(handle: Long, vkCode: Int, pressed: Boolean, extended: Boolean)
    external fun nativeSendGamepad(
        handle: Long,
        buttons: Int,
        lt: Int,
        rt: Int,
        lx: Int,
        ly: Int,
        rx: Int,
        ry: Int
    )

    /** This picture is on the screen. */
    external fun nativeShown(handle: Long, id: Int)

    /** Something for the log of the PC. */
    external fun nativeReport(handle: Long, text: String)
    external fun nativeNetworkChanged(handle: Long)
    external fun nativeStopSession(handle: Long)
}
