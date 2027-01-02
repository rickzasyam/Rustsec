package com.rustsec.client

import android.content.Context
import android.graphics.Color
import android.graphics.SurfaceTexture
import android.graphics.Typeface
import android.net.ConnectivityManager
import android.net.Network
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Bundle
import android.text.SpannableStringBuilder
import android.text.Spanned
import android.text.TextUtils
import android.text.style.StyleSpan
import android.view.Gravity
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.Surface
import android.view.TextureView
import android.view.View
import android.view.WindowManager
import android.view.inputmethod.InputMethodManager
import android.widget.FrameLayout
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
 * - The logo at the top left with the menu behind it, as on the PC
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
    private lateinit var controlState: TextView
    private lateinit var soundState: TextView
    private lateinit var statsState: TextView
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

    /** To save power the radio sleeps whenever nothing comes. The next picture then waits up to half a second. */
    private val wakefulWifi by lazy {
        @Suppress("DEPRECATION")
        val mode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) WifiManager.WIFI_MODE_FULL_LOW_LATENCY else WifiManager.WIFI_MODE_FULL_HIGH_PERF
        (applicationContext.getSystemService(Context.WIFI_SERVICE) as WifiManager)
            .createWifiLock(mode, "rustsec")
            .apply { setReferenceCounted(false) }
    }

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

        // 2. The line with the numbers (shows while the menu is open, or always if the user wants it)
        statsStrip = label("Connecting...", 12f).apply {
            setSingleLine()
            ellipsize = TextUtils.TruncateAt.END
            setPadding(dp(16), dp(5), dp(16), dp(6))
            val round = dp(8).toFloat()
            background = box(DARK, DARK, 0).apply {
                cornerRadii = floatArrayOf(0f, 0f, 0f, 0f, round, round, round, round)
                alpha = 235
            }
            visibility = View.GONE
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.TOP or Gravity.CENTER_HORIZONTAL
            ).apply {
                // Never on the button
                marginStart = dp(56)
                marginEnd = dp(56)
            }
        }
        root.addView(statsStrip)

        // What the user should know besides the picture. It can stay for long: under the menu, and where no keyboard covers it
        statusBanner = label("", 14f).apply {
            gravity = Gravity.CENTER
            setPadding(dp(18), dp(12), dp(18), dp(12))
            background = box(DARK, EDGE, 8)
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.TOP or Gravity.CENTER_HORIZONTAL
            ).apply {
                setMargins(dp(56), dp(34), dp(56), 0)
            }
        }
        root.addView(statusBanner)

        // 3. Darkens the picture while the menu is open; a tap outside closes it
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
                topMargin = dp(52)
                leftMargin = dp(12)
                bottomMargin = dp(8)
            }
        }

        val menuScroll = ScrollView(this).apply {
            isVerticalScrollBarEnabled = false
            background = box(DARK, EDGE, 8)
            layoutParams = LinearLayout.LayoutParams(dp(240), LinearLayout.LayoutParams.WRAP_CONTENT)
        }
        val menuList = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(0, dp(6), 0, dp(6))
        }

        menuRow(menuList, R.drawable.ic_hide, "Hide button", "3-finger tap") {
            buttonHidden = true
            logoBtn.visibility = View.GONE
            setMenuOpen(false)
            showHiddenHintBanner()
        }
        controlState = menuRow(menuList, R.drawable.ic_control, "Control") {
            streamView.controlMode = when (streamView.controlMode) {
                TouchControlMode.TRACKPAD -> TouchControlMode.TOUCH_DIRECT
                TouchControlMode.TOUCH_DIRECT -> TouchControlMode.GAME_LOCKED
                TouchControlMode.GAME_LOCKED -> TouchControlMode.TRACKPAD
            }
            updateMenuLabels()
        }
        menuRow(menuList, R.drawable.ic_zoom, "Reset zoom") {
            streamView.resetZoom()
            setMenuOpen(false)
        }
        menuRow(menuList, R.drawable.ic_keyboard, "Show keyboard") {
            setMenuOpen(false)
            toggleSoftKeyboard()
        }
        soundState = menuRow(menuList, R.drawable.ic_sound, "Sound") {
            soundOn = !soundOn
            audioPlayer?.enabled = soundOn
            updateMenuLabels()
        }
        statsState = menuRow(menuList, R.drawable.ic_stats, "Stats") {
            pinStatsBar = !pinStatsBar
            updateMenuLabels()
            refreshStatsVisibility()
        }
        menuRow(menuList, R.drawable.ic_keys, "Quick keys", "\u25B8") {
            quickKeysOpen = !quickKeysOpen
            quickKeysPanel.visibility = if (quickKeysOpen) View.VISIBLE else View.GONE
        }
        menuList.addView(View(this).apply {
            setBackgroundColor(EDGE)
            layoutParams = LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, dp(1)).apply {
                setMargins(dp(14), dp(4), dp(14), dp(4))
            }
        })
        menuRow(menuList, R.drawable.ic_leave, "Disconnect", colour = RED) {
            finish()
        }

        menuScroll.addView(menuList)
        menuHolder.addView(menuScroll)

        // What opens beside the menu
        quickKeysPanel = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            visibility = View.GONE
            setPadding(0, dp(6), 0, dp(6))
            background = box(DARK, EDGE, 8)
            layoutParams = LinearLayout.LayoutParams(dp(210), LinearLayout.LayoutParams.WRAP_CONTENT).apply {
                leftMargin = dp(6)
            }
        }
        menuRow(quickKeysPanel, null, "Esc") { tapVk(0x1B); setMenuOpen(false) }
        menuRow(quickKeysPanel, null, "Windows key") { tapVk(0x5B, extended = true); setMenuOpen(false) }
        menuRow(quickKeysPanel, null, "Tab") { tapVk(0x09); setMenuOpen(false) }
        menuRow(quickKeysPanel, null, "Alt + Tab") { tapCombo(0x12, 0x09); setMenuOpen(false) }
        menuRow(quickKeysPanel, null, "Ctrl + C") { tapCombo(0x11, 0x43); setMenuOpen(false) }
        menuRow(quickKeysPanel, null, "Ctrl + V") { tapCombo(0x11, 0x56); setMenuOpen(false) }
        menuRow(quickKeysPanel, null, "Task manager", "Ctrl+Shift+Esc") {
            tapTriple(0x11, 0x10, 0x1B)
            setMenuOpen(false)
        }
        menuHolder.addView(quickKeysPanel)
        menuScrim.addView(menuHolder)
        root.addView(menuScrim)

        // 4. The logo at the top left opens the menu. It can be hidden.
        logoBtn = FrameLayout(this).apply {
            alpha = 0.78f
            contentDescription = "Menu"
            background = box(DARK, DARK, 8)
            layoutParams = FrameLayout.LayoutParams(dp(36), dp(36), Gravity.TOP or Gravity.START).apply {
                topMargin = dp(10)
                leftMargin = dp(12)
            }
            addView(picture(R.drawable.logo, 22), FrameLayout.LayoutParams(dp(22), dp(22), Gravity.CENTER))
            setOnClickListener {
                setMenuOpen(!menuOpen)
            }
        }
        root.addView(logoBtn)

        // 5. Tells for a moment how the hidden button comes back
        hiddenToastBanner = label("Button hidden for this session.\nTap with 3 fingers or press Back to open the menu.", 13f).apply {
            setPadding(dp(16), dp(10), dp(16), dp(10))
            visibility = View.GONE
            background = box(DARK, EDGE, 8)
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.TOP or Gravity.CENTER_HORIZONTAL
            ).apply {
                topMargin = dp(14)
            }
        }
        root.addView(hiddenToastBanner)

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
        videoDecoder = HardwareVideoDecoder(
            surface = Surface(st),
            onShown = { id -> RustsecNative.nativeShown(sessionHandle, id) },
            onNote = { text -> RustsecNative.nativeReport(sessionHandle, text) }
        )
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
            return
        }
        try {
            wakefulWifi.acquire()
        } catch (e: SecurityException) { // some phones refuse it although the app may
            AppLog.warn("The Wi-Fi may sleep: $e")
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
            wakefulWifi.release()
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
        controlState.text = when (streamView.controlMode) {
            TouchControlMode.TRACKPAD -> "CURSOR"
            TouchControlMode.TOUCH_DIRECT -> "TOUCH"
            TouchControlMode.GAME_LOCKED -> "GAME"
        }
        for ((state, on) in listOf(soundState to soundOn, statsState to pinStatsBar)) {
            state.text = if (on) "ON" else "OFF"
            state.setTextColor(if (on) ORANGE else GREY)
        }
        refreshStatsText()
    }

    private fun refreshStatsText() {
        val modeTag = when (streamView.controlMode) {
            TouchControlMode.TRACKPAD -> "Cursor ${"%.1f".format(currentZoom)}x"
            TouchControlMode.TOUCH_DIRECT -> "Touch ${"%.1f".format(currentZoom)}x"
            TouchControlMode.GAME_LOCKED -> "Game 120Hz"
        }
        // The numbers stand out.
        val line = SpannableStringBuilder()
        for (part in "$statsLine | $modeTag".split(" | ")) {
            if (line.isNotEmpty()) line.append("     ")
            val number = Regex("(^| )\\d").find(part)?.range?.last ?: part.length
            line.append(part, 0, number)
            if (number < part.length) {
                line.append(part.substring(number), StyleSpan(Typeface.BOLD), Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
            }
        }
        statsStrip.text = line
    }

    /** Adds a line to a menu. Returns the place behind its name, which tells what it is set to. */
    private fun menuRow(
        menu: LinearLayout,
        icon: Int?,
        name: String,
        hint: String = "",
        colour: Int = WHITE,
        onClick: () -> Unit
    ): TextView {
        val state = label("", 12f, ORANGE).apply {
            typeface = Typeface.DEFAULT_BOLD
            setPadding(dp(8), 0, 0, 0)
            layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
        }
        menu.addView(LinearLayout(this).apply {
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(14), dp(9), dp(14), dp(9))
            background = touchable(null)
            if (icon != null) addView(picture(icon, 18, colour = colour))
            addView(label(name, 14f, colour).apply { if (icon != null) setPadding(dp(12), 0, 0, 0) })
            addView(state)
            addView(label(hint, 11f, GREY))
            setOnClickListener { onClick() }
        })
        return state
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
}
