package com.rustsec.client

import android.content.Context
import android.graphics.Color
import android.graphics.SurfaceTexture
import android.graphics.drawable.GradientDrawable
import android.os.Build
import android.os.Bundle
import android.view.Gravity
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.Surface
import android.view.TextureView
import android.view.View
import android.view.WindowManager
import android.view.inputmethod.InputMethodManager
import android.widget.Button
import android.widget.FrameLayout
import android.widget.HorizontalScrollView
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast
import androidx.appcompat.app.AppCompatActivity
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat

/**
 * Fullscreen 120Hz Streaming Activity tuned for Xiaomi 11T (Dimensity 1200-Ultra) + EasySMX M15:
 * - Forces highest display refresh rate (120Hz) on MIUI / HyperOS
 * - Combines Chrome Remote Desktop pinch-to-zoom/pan + trackpad mode with auto EasySMX M15 Game Mode
 * - Floating Telemetry HUD pill + collapsible Quick Hotkey Bar (Esc, Win, Tab, Ctrl, Alt, Keyboard)
 */
class StreamActivity : AppCompatActivity(), StreamCallback, TextureView.SurfaceTextureListener {

    private lateinit var streamView: ZoomableStreamView
    private lateinit var cursorOverlay: CursorOverlayView
    private lateinit var hudPill: TextView
    private lateinit var quickBarScroll: HorizontalScrollView
    private lateinit var modeBtn: Button
    private lateinit var audioBtn: Button

    private var videoDecoder: HardwareVideoDecoder? = null
    private var audioPlayer: LowLatencyAudioPlayer? = null
    private lateinit var gamepadHandler: GamepadHandler

    @Volatile
    private var sessionHandle: Long = 0L
    private var currentZoom = 1.0f
    private var lastHudBase = "Connecting..."
    private var quickBarVisible = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        lockHighestRefreshRate120Hz()
        enableImmersiveFullscreen()

        val root = FrameLayout(this).apply {
            setBackgroundColor(Color.BLACK)
            isFocusable = true
            isFocusableInTouchMode = true
        }

        // 1. Zoomable GPU Stream View + Chrome-RD Virtual Cursor Overlay
        cursorOverlay = CursorOverlayView(this).apply {
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT
            )
        }

        streamView = ZoomableStreamView(
            context = this,
            onMouseEvent = { abs, x, y, btns, wheel ->
                val h = sessionHandle
                if (h != 0L) {
                    RustsecNative.nativeSendMouse(h, abs, x, y, btns, wheel)
                }
            },
            onZoomChanged = { scale ->
                currentZoom = scale
                refreshHudText()
            },
            onCursorVisualUpdate = { sx, sy, visible, dragging ->
                cursorOverlay.updateCursor(sx, sy, visible, dragging)
            },
            onClickFeedback = { isRight ->
                cursorOverlay.triggerClickRipple(isRight)
            }
        ).apply {
            surfaceTextureListener = this@StreamActivity
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT
            )
        }
        root.addView(streamView)
        root.addView(cursorOverlay)

        // 2. Floating Telemetry HUD Pill (tap to toggle Quick Bar!)
        hudPill = TextView(this).apply {
            text = "Connecting... (tap for toolbar)"
            textSize = 11f
            setTextColor(Color.parseColor("#E2E8F0"))
            setPadding(dp(12), dp(5), dp(12), dp(5))
            background = GradientDrawable().apply {
                setColor(Color.argb(175, 11, 17, 32))
                cornerRadius = dp(20).toFloat()
                setStroke(dp(1), Color.argb(120, 96, 165, 250))
            }
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.TOP or Gravity.CENTER_HORIZONTAL
            ).apply {
                topMargin = dp(8)
            }
            setOnClickListener {
                quickBarVisible = !quickBarVisible
                quickBarScroll.visibility = if (quickBarVisible) View.VISIBLE else View.GONE
            }
        }
        root.addView(hudPill)

        // 3. Collapsible Chrome-RD Quick Action Bar (bottom edge)
        val barRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            setPadding(dp(8), dp(6), dp(8), dp(6))
        }

        modeBtn = quickBtn("Mode: Cursor") {
            streamView.controlMode = when (streamView.controlMode) {
                TouchControlMode.TRACKPAD -> TouchControlMode.TOUCH_DIRECT
                TouchControlMode.TOUCH_DIRECT -> TouchControlMode.GAME_LOCKED
                TouchControlMode.GAME_LOCKED -> TouchControlMode.TRACKPAD
            }
            updateModeButtonLabel()
            val hint = when (streamView.controlMode) {
                TouchControlMode.TRACKPAD -> "Cursor Mode: geser=kursor, tap=klik, 2-jari=klik kanan/scroll, cubit=zoom"
                TouchControlMode.TOUCH_DIRECT -> "Touch Mode: tap langsung layar, tahan=klik kanan, cubit=zoom"
                TouchControlMode.GAME_LOCKED -> "Game Mode 120Hz: layar terkunci untuk EasySMX M15"
            }
            Toast.makeText(this, hint, Toast.LENGTH_SHORT).show()
        }
        barRow.addView(modeBtn)

        barRow.addView(quickBtn("Zoom 1x") { streamView.resetZoom() })
        barRow.addView(quickBtn("⌨ Keys") { toggleSoftKeyboard() })
        barRow.addView(quickBtn("Esc") { tapVk(0x1B) })
        barRow.addView(quickBtn("Win") { tapVk(0x5B, extended = true) })
        barRow.addView(quickBtn("Tab") { tapVk(0x09) })
        barRow.addView(quickBtn("Alt+Tab") { tapCombo(0x12, 0x09) })
        barRow.addView(quickBtn("Ctrl+C") { tapCombo(0x11, 0x43) })
        barRow.addView(quickBtn("Ctrl+V") { tapCombo(0x11, 0x56) })

        audioBtn = quickBtn("Audio: ON") {
            val p = audioPlayer
            if (p != null) {
                p.enabled = !p.enabled
                audioBtn.text = if (p.enabled) "Audio: ON" else "Audio: OFF"
            }
        }
        barRow.addView(audioBtn)

        barRow.addView(quickBtn("Disconnect", "#B91C1C") { finish() })

        quickBarScroll = HorizontalScrollView(this).apply {
            isHorizontalScrollBarEnabled = false
            visibility = View.GONE
            background = GradientDrawable().apply {
                setColor(Color.argb(200, 11, 17, 32))
                cornerRadius = dp(12).toFloat()
            }
            addView(barRow)
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.BOTTOM or Gravity.CENTER_HORIZONTAL
            ).apply {
                bottomMargin = dp(10)
            }
        }
        root.addView(quickBarScroll)

        setContentView(root)

        // 4. EasySMX M15 Controller Handler + Auto Game Mode Switch!
        gamepadHandler = GamepadHandler(
            context = this,
            onStateChanged = { buttons, lt, rt, lx, ly, rx, ry ->
                val h = sessionHandle
                if (h != 0L) {
                    RustsecNative.nativeSendGamepad(h, buttons, lt, rt, lx, ly, rx, ry)
                }
            },
            onGamepadDetected = {
                runOnUiThread {
                    if (streamView.controlMode != TouchControlMode.GAME_LOCKED) {
                        streamView.controlMode = TouchControlMode.GAME_LOCKED
                        updateModeButtonLabel()
                        Toast.makeText(
                            this,
                            "EasySMX / Gamepad detected — 120Hz Game Mode ON",
                            Toast.LENGTH_SHORT
                        ).show()
                    }
                }
            }
        )

        // Always start in Chrome-RD Cursor (Trackpad) Mode so touch & mouse ALWAYS work immediately;
        // Game Mode auto-activates only when you press a button/stick on a real physical gamepad (EasySMX M15)!
        streamView.controlMode = TouchControlMode.TRACKPAD
        updateModeButtonLabel()

        audioPlayer = LowLatencyAudioPlayer()
    }

    override fun onSurfaceTextureAvailable(st: SurfaceTexture, width: Int, height: Int) {
        videoDecoder = HardwareVideoDecoder(Surface(st))
        startRustsecSession()
    }

    override fun onSurfaceTextureSizeChanged(st: SurfaceTexture, width: Int, height: Int) {}

    override fun onSurfaceTextureDestroyed(st: SurfaceTexture): Boolean {
        stopSession()
        return true
    }

    override fun onSurfaceTextureUpdated(st: SurfaceTexture) {}

    private fun startRustsecSession() {
        val type = intent.getStringExtra("connect_type") ?: "direct"
        val secret = intent.getStringExtra("secret") ?: "rustsec-dev-token"
        val mode = intent.getIntExtra("mode", 1)

        sessionHandle = if (type == "wan") {
            val sigUrl = intent.getStringExtra("signaling_url") ?: ""
            val hostId = intent.getStringExtra("host_id") ?: ""
            RustsecNative.nativeStartSessionWan(sigUrl, hostId, secret, mode, this)
        } else {
            val hostAddr = intent.getStringExtra("host_addr") ?: "192.168.2.200:47960"
            RustsecNative.nativeStartSessionDirect(hostAddr, secret, mode, this)
        }
    }

    // --- StreamCallback invoked from Rust JNI background thread ---

    override fun onLog(level: String, message: String) {
        AppLog.append(level, message)
    }

    override fun onConnected(pathLabel: String, remoteAddr: String, rttMs: Float) {
        lastHudBase = "$pathLabel · ${"%.1f".format(rttMs)} ms"
        runOnUiThread { refreshHudText() }
    }

    override fun onVideoFrame(
        frameId: Int,
        codec: Int,
        width: Int,
        height: Int,
        isKeyframe: Boolean,
        data: ByteArray
    ) {
        streamView.setVideoSize(width, height)
        videoDecoder?.feedFrame(codec, width, height, isKeyframe, data)
    }

    override fun onAudioPcm(pcm16Bytes: ByteArray) {
        audioPlayer?.writePcm16(pcm16Bytes)
    }

    override fun onGamepadRumble(largeMotor: Int, smallMotor: Int) {
        gamepadHandler.triggerRumble(largeMotor, smallMotor)
    }

    override fun onTelemetry(
        rttMs: Float,
        fps: Float,
        lossPct: Float,
        fecRecoveries: Long,
        pathLabel: String
    ) {
        lastHudBase = "$pathLabel · ${"%.1f".format(rttMs)} ms · ${"%.0f".format(fps)} fps · Loss ${"%.1f".format(lossPct)}%"
        runOnUiThread { refreshHudText() }
    }

    override fun onDisconnected(reason: String) {
        AppLog.warn("Disconnected: $reason")
        runOnUiThread {
            Toast.makeText(
                this,
                "$reason (see Settings -> Activity Logs)",
                Toast.LENGTH_LONG
            ).show()
            finish()
        }
    }

    // --- Gamepad (EasySMX M15) + Soft Keyboard Input Dispatch ---

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (gamepadHandler.handleKeyEvent(event)) {
            return true
        }
        val h = sessionHandle
        if (h != 0L && event.keyCode != KeyEvent.KEYCODE_BACK &&
            event.keyCode != KeyEvent.KEYCODE_VOLUME_UP &&
            event.keyCode != KeyEvent.KEYCODE_VOLUME_DOWN
        ) {
            val vk = androidKeyToVk(event.keyCode)
            if (vk != null) {
                val pressed = event.action == KeyEvent.ACTION_DOWN
                RustsecNative.nativeSendKey(h, vk.first, pressed, vk.second)
                return true
            }
        }
        return super.dispatchKeyEvent(event)
    }

    override fun dispatchGenericMotionEvent(ev: MotionEvent): Boolean {
        if (gamepadHandler.handleMotionEvent(ev)) {
            return true
        }
        return super.dispatchGenericMotionEvent(ev)
    }

    override fun onDestroy() {
        stopSession()
        super.onDestroy()
    }

    private fun stopSession() {
        val h = sessionHandle
        sessionHandle = 0L
        if (h != 0L) {
            RustsecNative.nativeStopSession(h)
        }
        videoDecoder?.release()
        videoDecoder = null
        audioPlayer?.release()
        audioPlayer = null
    }

    // --- Helpers: Xiaomi 11T 120Hz Lock, Hotkeys, Soft Keyboard, HUD ---

    private fun lockHighestRefreshRate120Hz() {
        try {
            val disp = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) display else {
                @Suppress("DEPRECATION")
                windowManager.defaultDisplay
            }
            val bestMode = disp?.supportedModes?.maxByOrNull { it.refreshRate }
            if (bestMode != null) {
                val lp = window.attributes
                lp.preferredDisplayModeId = bestMode.modeId
                window.attributes = lp
            }
        } catch (_: Exception) {
        }
    }

    private fun enableImmersiveFullscreen() {
        WindowCompat.setDecorFitsSystemWindows(window, false)
        val controller = WindowInsetsControllerCompat(window, window.decorView)
        controller.hide(WindowInsetsCompat.Type.systemBars())
        controller.systemBarsBehavior =
            WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
    }

    private fun updateModeButtonLabel() {
        modeBtn.text = when (streamView.controlMode) {
            TouchControlMode.TRACKPAD -> "Mode: Cursor"
            TouchControlMode.TOUCH_DIRECT -> "Mode: Touch"
            TouchControlMode.GAME_LOCKED -> "Mode: Game 120Hz"
        }
        refreshHudText()
    }

    private fun refreshHudText() {
        val modeTag = when (streamView.controlMode) {
            TouchControlMode.TRACKPAD -> "Cursor ${"%.1f".format(currentZoom)}x"
            TouchControlMode.TOUCH_DIRECT -> "Touch ${"%.1f".format(currentZoom)}x"
            TouchControlMode.GAME_LOCKED -> "Game 120Hz"
        }
        hudPill.text = "$lastHudBase · $modeTag"
    }

    private fun toggleSoftKeyboard() {
        val imm = getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager ?: return
        streamView.requestFocus()
        @Suppress("DEPRECATION")
        imm.toggleSoftInput(InputMethodManager.SHOW_FORCED, 0)
    }

    private fun tapVk(vk: Int, extended: Boolean = false) {
        val h = sessionHandle
        if (h == 0L) return
        RustsecNative.nativeSendKey(h, vk, true, extended)
        hudPill.postDelayed({ RustsecNative.nativeSendKey(h, vk, false, extended) }, 30)
    }

    private fun tapCombo(modVk: Int, keyVk: Int) {
        val h = sessionHandle
        if (h == 0L) return
        RustsecNative.nativeSendKey(h, modVk, true, false)
        RustsecNative.nativeSendKey(h, keyVk, true, false)
        hudPill.postDelayed({
            RustsecNative.nativeSendKey(h, keyVk, false, false)
            RustsecNative.nativeSendKey(h, modVk, false, false)
        }, 40)
    }

    private fun quickBtn(label: String, bgHex: String = "#1E293B", onClick: () -> Unit): Button =
        Button(this).apply {
            text = label
            textSize = 11f
            isAllCaps = false
            setTextColor(Color.WHITE)
            setPadding(dp(10), dp(4), dp(10), dp(4))
            minWidth = 0
            minimumWidth = 0
            minHeight = dp(32)
            minimumHeight = dp(32)
            background = GradientDrawable().apply {
                setColor(Color.parseColor(bgHex))
                cornerRadius = dp(8).toFloat()
            }
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT,
                LinearLayout.LayoutParams.WRAP_CONTENT
            ).apply {
                marginEnd = dp(6)
            }
            setOnClickListener { onClick() }
        }

    private fun androidKeyToVk(keyCode: Int): Pair<Int, Boolean>? = when (keyCode) {
        in KeyEvent.KEYCODE_A..KeyEvent.KEYCODE_Z -> (0x41 + (keyCode - KeyEvent.KEYCODE_A)) to false
        in KeyEvent.KEYCODE_0..KeyEvent.KEYCODE_9 -> (0x30 + (keyCode - KeyEvent.KEYCODE_0)) to false
        KeyEvent.KEYCODE_ENTER -> 0x0D to false
        KeyEvent.KEYCODE_DEL -> 0x08 to false
        KeyEvent.KEYCODE_SPACE -> 0x20 to false
        KeyEvent.KEYCODE_TAB -> 0x09 to false
        KeyEvent.KEYCODE_ESCAPE -> 0x1B to false
        KeyEvent.KEYCODE_SHIFT_LEFT, KeyEvent.KEYCODE_SHIFT_RIGHT -> 0x10 to false
        KeyEvent.KEYCODE_CTRL_LEFT, KeyEvent.KEYCODE_CTRL_RIGHT -> 0x11 to false
        KeyEvent.KEYCODE_ALT_LEFT, KeyEvent.KEYCODE_ALT_RIGHT -> 0x12 to false
        KeyEvent.KEYCODE_DPAD_LEFT -> 0x25 to true
        KeyEvent.KEYCODE_DPAD_UP -> 0x26 to true
        KeyEvent.KEYCODE_DPAD_RIGHT -> 0x27 to true
        KeyEvent.KEYCODE_DPAD_DOWN -> 0x28 to true
        KeyEvent.KEYCODE_MINUS -> 0xBD to false
        KeyEvent.KEYCODE_EQUALS -> 0xBB to false
        KeyEvent.KEYCODE_COMMA -> 0xBC to false
        KeyEvent.KEYCODE_PERIOD -> 0xBE to false
        KeyEvent.KEYCODE_SLASH -> 0xBF to false
        KeyEvent.KEYCODE_SEMICOLON -> 0xBA to false
        else -> null
    }

    private fun dp(v: Int): Int = (v * resources.displayMetrics.density).toInt()
}
