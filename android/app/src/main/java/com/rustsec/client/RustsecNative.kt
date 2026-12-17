package com.rustsec.client

interface StreamCallback {
    fun onLog(level: String, message: String)
    fun onConnected(pathLabel: String, remoteAddr: String, rttMs: Float)
    fun onVideoFrame(
        frameId: Int,
        codec: Int,
        width: Int,
        height: Int,
        isKeyframe: Boolean,
        data: ByteArray
    )
    fun onAudioPcm(pcm16Bytes: ByteArray)
    fun onGamepadRumble(largeMotor: Int, smallMotor: Int)
    fun onTelemetry(
        rttMs: Float,
        fps: Float,
        lossPct: Float,
        fecRecoveries: Long,
        pathLabel: String
    )
    fun onDisconnected(reason: String)
}

object RustsecNative {
    init {
        System.loadLibrary("rustsec_android")
    }

    external fun nativeDeriveAccountSecret(username: String, password: String): String
    external fun nativeProbeNetwork(): String
    external fun nativeDiscoverLanHosts(timeoutMs: Int): String
    external fun nativeFetchWanHosts(signalingUrl: String, token: String): String

    external fun nativeStartSessionDirect(
        hostAddr: String,
        secret: String,
        mode: Int,
        callback: StreamCallback
    ): Long

    external fun nativeStartSessionWan(
        signalingUrl: String,
        hostId: String,
        secret: String,
        mode: Int,
        callback: StreamCallback
    ): Long

    external fun nativeSendMouse(
        handle: Long,
        absolute: Boolean,
        x: Int,
        y: Int,
        buttons: Int,
        wheelDelta: Int
    )

    external fun nativeSendKey(
        handle: Long,
        vkCode: Int,
        pressed: Boolean,
        extended: Boolean
    )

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

    external fun nativeStopSession(handle: Long)
}
