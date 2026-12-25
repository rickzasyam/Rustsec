package com.rustsec.client

import android.content.Context
import android.graphics.Color
import android.graphics.SurfaceTexture
import android.graphics.drawable.GradientDrawable
import android.net.ConnectivityManager
import android.net.Network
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
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import androidx.appcompat.app.AppCompatActivity
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import org.json.JSONObject
import kotlin.math.roundToInt

/**
 * Fullscreen 120Hz Streaming Activity combining:
 * - Parsec-style floating top-left Rustsec Logo button + clean collapsible dark overlay menu + Hide Button
 * - Chrome Remote Desktop center-locked minimalist cursor (Cursor / Touch / Game 120Hz modes)
 * - EasySMX M15 physical gamepad XInput + Rumble support
 */
class StreamActivity : AppCompatActivity(), StreamCallback, TextureView.SurfaceTextureListener {

    private lateinit var streamView: ZoomableStreamView
    private lateinit var cursorOverlay: CursorOverlayView
    private lateinit var logoBtn: FrameLayout
    private lateinit var menuScrim: FrameLayout
    private lateinit var statsStrip: TextView
    private lateinit var quickKeysPanel: LinearLayout
    private lateinit var modeMenuText: TextView
    private lateinit var audioMenuText: TextView
    private lateinit var statsToggleText: TextView
    private lateinit var hiddenToastBanner: TextView
    private lateinit var statusBanner: TextView

    @Volatile
    private var videoDecoder: HardwareVideoDecoder? = null
    @Volatile
    private var audioPlayer: LowLatencyAudioPlayer? = null
    private lateinit var gamepadHandler: GamepadHandler

    @Volatile
    private var sessionHandle: Long = 0L
    private var refreshRate = 60f
    private var soundOn = true
    private var currentZoom = 1.0f
    private var statsLine = "Connecting..."

    private var menuOpen = false
    private var buttonHidden = false
    private var pinStatsBar = false
    private var quickKeysOpen = false

    /** Rust cannot see for itself that the phone went from Wi-Fi to mobile data. */
    private val networkWatcher = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) {
            RustsecNative.nativeNetworkChanged(sessionHandle)
        }

        override fun onLost(network: Network) {
            RustsecNative.nativeNetworkChanged(sessionHandle)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        RustsecNative.nativeStart(applicationContext)

        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        lockHighestRefreshRate120Hz()
        enableImmersiveFullscreen()

        val root = FrameLayout(this).apply {
            setBackgroundColor(Color.BLACK)
            isFocusable = true
            isFocusableInTouchMode = true
        }

        // 1. Zoomable GPU Stream View + Minimalist Desktop Cursor Overlay
        cursorOverlay = CursorOverlayView(this).apply {
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT
            )
        }

        streamView = ZoomableStreamView(
            context = this,
            onMouseEvent = { x, y, btns, wheel ->
                RustsecNative.nativeSendMouse(sessionHandle, x, y, btns, wheel)
            },
            onZoomChanged = { scale ->
                currentZoom = scale
                refreshStatsText()
            },
            onCursorVisualUpdate = { sx, sy, visible ->
                cursorOverlay.updateCursor(sx, sy, visible)
            },
            onThreeFingerMenuToggle = {
                runOnUiThread {
                    if (buttonHidden) {
                        buttonHidden = false
                        logoBtn.visibility = View.VISIBLE
                    }
                    setMenuOpen(!menuOpen)
                }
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

        // 2. Parsec-Style Top Telemetry Bar (hidden by default; shows when menu is open or pinned!)
        statsStrip = TextView(this).apply {
            text = "Connecting..."
            textSize = 11.5f
            setTextColor(Color.parseColor("#E2E8F0"))
            gravity = Gravity.CENTER
            setPadding(dp(14), dp(6), dp(14), dp(6))
            setBackgroundColor(Color.argb(205, 16, 18, 24))
            visibility = View.GONE
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.TOP
            )
        }
        root.addView(statsStrip)

        // 3. Parsec-Style Translucent Overlay Menu Scrim (tap outside menu to dismiss cleanly!)
        menuScrim = FrameLayout(this).apply {
            setBackgroundColor(Color.argb(115, 0, 0, 0))
            visibility = View.GONE
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT
            )
            setOnClickListener { setMenuOpen(false) }
        }

        val menuHolder = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.TOP or Gravity.START
            ).apply {
                topMargin = dp(56)
                leftMargin = dp(12)
                bottomMargin = dp(16)
            }
        }

        // Left Parsec-style vertical menu list
        val menuScroll = ScrollView(this).apply {
            isVerticalScrollBarEnabled = false
            background = GradientDrawable().apply {
                setColor(Color.argb(238, 22, 25, 34))
                cornerRadius = dp(8).toFloat()
                setStroke(dp(1), Color.argb(90, 71, 85, 105))
            }
            layoutParams = LinearLayout.LayoutParams(dp(228), LinearLayout.LayoutParams.WRAP_CONTENT)
        }
        val menuList = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(0, dp(6), 0, dp(6))
        }

        menuList.addView(menuRow("Hide Button", "3-finger tap to restore") {
            buttonHidden = true
            logoBtn.visibility = View.GONE
            setMenuOpen(false)
            showHiddenHintBanner()
        })

        val (modeRow, modeLabel) = menuRowWithRef("Control: Cursor", "Tap to switch") {
            streamView.controlMode = when (streamView.controlMode) {
                TouchControlMode.TRACKPAD -> TouchControlMode.TOUCH_DIRECT
                TouchControlMode.TOUCH_DIRECT -> TouchControlMode.GAME_LOCKED
                TouchControlMode.GAME_LOCKED -> TouchControlMode.TRACKPAD
            }
            updateMenuLabels()
        }
        modeMenuText = modeLabel
        menuList.addView(modeRow)

        menuList.addView(menuRow("Reset Zoom (1.0x)") {
            streamView.resetZoom()
            setMenuOpen(false)
        })

        menuList.addView(menuRow("Show Keyboard") {
            setMenuOpen(false)
            toggleSoftKeyboard()
        })

        val (audioRow, audioLabel) = menuRowWithRef("Sound ON") {
            soundOn = !soundOn
            audioPlayer?.enabled = soundOn
            updateMenuLabels()
        }
        audioMenuText = audioLabel
        menuList.addView(audioRow)

        val (statsRow, statsLabel) = menuRowWithRef("Pin Stats Bar: OFF") {
            pinStatsBar = !pinStatsBar
            updateMenuLabels()
            refreshStatsVisibility()
        }
        statsToggleText = statsLabel
        menuList.addView(statsRow)

        menuList.addView(menuRow("Quick Keys", "▸") {
            quickKeysOpen = !quickKeysOpen
            quickKeysPanel.visibility = if (quickKeysOpen) View.VISIBLE else View.GONE
        })

        // Subtle divider before Disconnect (just like Parsec!)
        menuList.addView(View(this).apply {
            setBackgroundColor(Color.argb(70, 148, 163, 184))
            layoutParams = LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, dp(1)).apply {
                topMargin = dp(4)
                bottomMargin = dp(4)
            }
        })

        menuList.addView(menuRow("Disconnect", "", textColor = "#F87171") {
            finish()
        })

        menuScroll.addView(menuList)
        menuHolder.addView(menuScroll)

        // Sub-menu panel on the right for Quick Keys (Parsec expanding sub-menu style!)
        quickKeysPanel = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            visibility = View.GONE
            setPadding(0, dp(6), 0, dp(6))
            background = GradientDrawable().apply {
                setColor(Color.argb(238, 22, 25, 34))
                cornerRadius = dp(8).toFloat()
                setStroke(dp(1), Color.argb(90, 71, 85, 105))
            }
            layoutParams = LinearLayout.LayoutParams(dp(158), LinearLayout.LayoutParams.WRAP_CONTENT).apply {
                leftMargin = dp(6)
            }
            addView(menuRow("Esc") { tapVk(0x1B); setMenuOpen(false) })
            addView(menuRow("Windows Key") { tapVk(0x5B, extended = true); setMenuOpen(false) })
            addView(menuRow("Tab") { tapVk(0x09); setMenuOpen(false) })
            addView(menuRow("Alt + Tab") { tapCombo(0x12, 0x09); setMenuOpen(false) })
            addView(menuRow("Ctrl + C") { tapCombo(0x11, 0x43); setMenuOpen(false) })
            addView(menuRow("Ctrl + V") { tapCombo(0x11, 0x56); setMenuOpen(false) })
            addView(menuRow("Task Manager", "Ctrl+Shift+Esc") {
                tapTriple(0x11, 0x10, 0x1B)
                setMenuOpen(false)
            })
        }
        menuHolder.addView(quickKeysPanel)
        menuScrim.addView(menuHolder)
        root.addView(menuScrim)

        // 4. Parsec-Style Floating Top-Left Rustsec Logo Button (unobtrusive, hideable!)
        logoBtn = FrameLayout(this).apply {
            alpha = 0.78f
            background = GradientDrawable().apply {
                setColor(Color.argb(215, 20, 24, 34))
                cornerRadius = dp(8).toFloat()
                setStroke(dp(1), Color.argb(120, 96, 165, 250))
            }
            layoutParams = FrameLayout.LayoutParams(dp(36), dp(36), Gravity.TOP or Gravity.START).apply {
                topMargin = dp(10)
                leftMargin = dp(12)
            }
            val icon = ImageView(this@StreamActivity).apply {
                setImageResource(R.mipmap.ic_launcher)
                scaleType = ImageView.ScaleType.FIT_CENTER
                setPadding(dp(5), dp(5), dp(5), dp(5))
                layoutParams = FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    FrameLayout.LayoutParams.MATCH_PARENT
                )
            }
            addView(icon)
            setOnClickListener {
                setMenuOpen(!menuOpen)
            }
        }
        root.addView(logoBtn)

        // 5. Brief Parsec-style blue info toast when hiding the top-left button
        hiddenToastBanner = TextView(this).apply {
            text = "Button hidden for this session.\nTap with 3 fingers or press Back to open the menu."
            textSize = 12f
            setTextColor(Color.WHITE)
            setPadding(dp(16), dp(10), dp(16), dp(10))
            visibility = View.GONE
            background = GradientDrawable().apply {
                setColor(Color.argb(235, 29, 78, 216))
                cornerRadius = dp(8).toFloat()
            }
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.TOP or Gravity.CENTER_HORIZONTAL
            ).apply {
                topMargin = dp(14)
            }
        }
        root.addView(hiddenToastBanner)

        // What the user should know while there is no picture, or a frozen one
        statusBanner = TextView(this).apply {
            textSize = 14f
            setTextColor(Color.WHITE)
            gravity = Gravity.CENTER
            setPadding(dp(18), dp(12), dp(18), dp(12))
            background = GradientDrawable().apply {
                setColor(Color.argb(225, 16, 18, 24))
                cornerRadius = dp(8).toFloat()
            }
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.CENTER
            )
        }
        root.addView(statusBanner)

        setContentView(root)

        // 6. Physical EasySMX M15 Gamepad Handler (only auto-switches when a real gamepad button is pressed!)
        gamepadHandler = GamepadHandler(
            context = this,
            onStateChanged = { buttons, lt, rt, lx, ly, rx, ry ->
                RustsecNative.nativeSendGamepad(sessionHandle, buttons, lt, rt, lx, ly, rx, ry)
            },
            onGamepadDetected = {
                runOnUiThread {
                    if (streamView.controlMode != TouchControlMode.GAME_LOCKED) {
                        streamView.controlMode = TouchControlMode.GAME_LOCKED
                        updateMenuLabels()
                        Toast.makeText(
                            this,
                            "Gamepad detected — 120Hz Game Mode ON",
                            Toast.LENGTH_SHORT
                        ).show()
                    }
                }
            }
        )

        streamView.controlMode = TouchControlMode.TRACKPAD
        updateMenuLabels()
        (getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager).registerDefaultNetworkCallback(networkWatcher)
    }

    private fun setMenuOpen(open: Boolean) {
        menuOpen = open
        if (!open) {
            quickKeysOpen = false
            quickKeysPanel.visibility = View.GONE
        }
        menuScrim.visibility = if (open) View.VISIBLE else View.GONE
        logoBtn.alpha = if (open) 1.0f else 0.78f
        if (open && buttonHidden) {
            logoBtn.visibility = View.VISIBLE
        }
        refreshStatsVisibility()
    }

    private fun refreshStatsVisibility() {
        statsStrip.visibility = if (menuOpen || pinStatsBar) View.VISIBLE else View.GONE
    }

    private fun showHiddenHintBanner() {
        hiddenToastBanner.visibility = View.VISIBLE
        hiddenToastBanner.removeCallbacks(hideBannerRunnable)
        hiddenToastBanner.postDelayed(hideBannerRunnable, 3200)
    }

    private val hideBannerRunnable = Runnable {
        hiddenToastBanner.visibility = View.GONE
    }

    @Suppress("DEPRECATION")
    override fun onBackPressed() {
        if (menuOpen) {
            setMenuOpen(false)
        } else {
            // Back opens the Parsec menu cleanly (restoring hidden button too!) instead of abruptly disconnecting!
            if (buttonHidden) {
                buttonHidden = false
                logoBtn.visibility = View.VISIBLE
            }
            setMenuOpen(true)
        }
    }

    override fun onSurfaceTextureAvailable(st: SurfaceTexture, width: Int, height: Int) {
        videoDecoder = HardwareVideoDecoder(Surface(st)) { id -> RustsecNative.nativeShown(sessionHandle, id) }
        audioPlayer = LowLatencyAudioPlayer().apply { enabled = soundOn }
        startRustsecSession()
    }

    override fun onSurfaceTextureSizeChanged(st: SurfaceTexture, width: Int, height: Int) {}

    override fun onSurfaceTextureDestroyed(st: SurfaceTexture): Boolean {
        stopSession()
        return true
    }

    override fun onSurfaceTextureUpdated(st: SurfaceTexture) {}

    private fun startRustsecSession() {
        val pc = intent.getStringExtra("pc") ?: "{}"
        onStatus("Connecting to ${JSONObject(pc).optString("name", "your PC")}...")
        sessionHandle = RustsecNative.nativeStartSession(
            secret = intent.getStringExtra("secret") ?: "",
            pc = pc,
            name = Build.MODEL,
            hz = refreshRate.roundToInt(),
            hevc = HardwareVideoDecoder.knowsHevc(),
            smoothFirst = intent.getBooleanExtra("smooth_first", false),
            callback = this
        )
        if (sessionHandle == 0L) {
            onDisconnected("This PC is no longer on the list")
        }
    }

    // --- StreamCallback, called from threads of Rust ---

    override fun onVideoFrame(id: Int, hevc: Boolean, key: Boolean, width: Int, height: Int, data: ByteArray): Boolean {
        streamView.setVideoSize(width, height)
        // Without a decoder this screen is about to close.
        return videoDecoder?.feedFrame(id, hevc, key, width, height, data) ?: true
    }

    override fun onAudioPcm(pcm16Bytes: ByteArray) {
        audioPlayer?.writePcm16(pcm16Bytes)
    }

    override fun onGamepadRumble(largeMotor: Int, smallMotor: Int) {
        gamepadHandler.triggerRumble(largeMotor, smallMotor)
    }

    override fun onStatus(text: String) {
        runOnUiThread {
            statusBanner.text = text
            statusBanner.visibility = if (text.isEmpty()) View.GONE else View.VISIBLE
        }
    }

    override fun onStats(line: String) {
        runOnUiThread {
            statsLine = line
            refreshStatsText()
        }
    }

    override fun onDisconnected(reason: String) {
        AppLog.warn(reason)
        runOnUiThread {
            Toast.makeText(this, reason, Toast.LENGTH_LONG).show()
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
        (getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager).unregisterNetworkCallback(networkWatcher)
        stopSession()
        super.onDestroy()
    }

    private fun stopSession() {
        val h = sessionHandle
        sessionHandle = 0L
        if (h != 0L) {
            RustsecNative.nativeStopSession(h)
        }
        gamepadHandler.triggerRumble(0, 0)
        videoDecoder?.release()
        videoDecoder = null
        audioPlayer?.release()
        audioPlayer = null
    }

    // --- Helpers: Xiaomi 11T 120Hz Lock, Hotkeys, Parsec Menu Builders ---

    private fun lockHighestRefreshRate120Hz() {
        try {
            val disp = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) display else {
                @Suppress("DEPRECATION")
                windowManager.defaultDisplay
            }
            val bestMode = disp?.supportedModes?.maxByOrNull { it.refreshRate }
            if (bestMode != null) {
                refreshRate = bestMode.refreshRate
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

    private fun updateMenuLabels() {
        modeMenuText.text = when (streamView.controlMode) {
            TouchControlMode.TRACKPAD -> "Control: Cursor"
            TouchControlMode.TOUCH_DIRECT -> "Control: Touch"
            TouchControlMode.GAME_LOCKED -> "Control: Game 120Hz"
        }
        audioMenuText.text = if (soundOn) "Sound ON" else "Sound OFF"
        statsToggleText.text = if (pinStatsBar) "Pin Stats Bar: ON" else "Pin Stats Bar: OFF"
        refreshStatsText()
    }

    private fun refreshStatsText() {
        val modeTag = when (streamView.controlMode) {
            TouchControlMode.TRACKPAD -> "Cursor ${"%.1f".format(currentZoom)}x"
            TouchControlMode.TOUCH_DIRECT -> "Touch ${"%.1f".format(currentZoom)}x"
            TouchControlMode.GAME_LOCKED -> "Game 120Hz"
        }
        statsStrip.text = "$statsLine | $modeTag"
    }

    private fun menuRow(
        label: String,
        hint: String = "",
        textColor: String = "#F1F5F9",
        onClick: () -> Unit
    ): LinearLayout = menuRowWithRef(label, hint, textColor, onClick).first

    private fun menuRowWithRef(
        label: String,
        hint: String = "",
        textColor: String = "#F1F5F9",
        onClick: () -> Unit
    ): Pair<LinearLayout, TextView> {
        val row = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(14), dp(10), dp(14), dp(10))
            isClickable = true
            isFocusable = true
            setOnClickListener { onClick() }
        }
        val tv = TextView(this).apply {
            text = label
            textSize = 13.5f
            setTextColor(Color.parseColor(textColor))
            layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
        }
        row.addView(tv)
        if (hint.isNotEmpty()) {
            row.addView(TextView(this).apply {
                text = hint
                textSize = 10.5f
                setTextColor(Color.parseColor("#94A3B8"))
                setPadding(dp(8), 0, 0, 0)
            })
        }
        return row to tv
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
        logoBtn.postDelayed({ RustsecNative.nativeSendKey(h, vk, false, extended) }, 30)
    }

    private fun tapCombo(modVk: Int, keyVk: Int) {
        val h = sessionHandle
        if (h == 0L) return
        RustsecNative.nativeSendKey(h, modVk, true, false)
        RustsecNative.nativeSendKey(h, keyVk, true, false)
        logoBtn.postDelayed({
            RustsecNative.nativeSendKey(h, keyVk, false, false)
            RustsecNative.nativeSendKey(h, modVk, false, false)
        }, 40)
    }

    private fun tapTriple(mod1: Int, mod2: Int, keyVk: Int) {
        val h = sessionHandle
        if (h == 0L) return
        RustsecNative.nativeSendKey(h, mod1, true, false)
        RustsecNative.nativeSendKey(h, mod2, true, false)
        RustsecNative.nativeSendKey(h, keyVk, true, false)
        logoBtn.postDelayed({
            RustsecNative.nativeSendKey(h, keyVk, false, false)
            RustsecNative.nativeSendKey(h, mod2, false, false)
            RustsecNative.nativeSendKey(h, mod1, false, false)
        }, 45)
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
        KeyEvent.KEYCODE_APOSTROPHE -> 0xDE to false
        KeyEvent.KEYCODE_LEFT_BRACKET -> 0xDB to false
        KeyEvent.KEYCODE_RIGHT_BRACKET -> 0xDD to false
        KeyEvent.KEYCODE_BACKSLASH -> 0xDC to false
        KeyEvent.KEYCODE_GRAVE -> 0xC0 to false
        else -> null
    }

    private fun dp(v: Int): Int = (v * resources.displayMetrics.density).toInt()
}
