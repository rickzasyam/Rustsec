package com.rustsec.client

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.graphics.Typeface
import android.net.wifi.WifiManager
import android.os.Bundle
import android.text.InputType
import android.text.SpannableStringBuilder
import android.text.Spanned
import android.text.style.ForegroundColorSpan
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.Button
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.RadioButton
import android.widget.RadioGroup
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import androidx.appcompat.app.AppCompatActivity
import org.json.JSONArray
import org.json.JSONObject

/**
 * The main screen, laid out like the window on the PC:
 * - Sign in once with the same username and password as on the PC
 * - "Computers" with Reload and one Connect button each
 * - At the bottom: Computers | Settings | Sign out
 */
class MainActivity : AppCompatActivity() {

    private val prefs by lazy { getSharedPreferences("rustsec_prefs", MODE_PRIVATE) }

    private lateinit var rootContainer: FrameLayout
    private var activeTab: Int = 0 // 0 = Computers, 1 = Settings

    private var computerListView: LinearLayout? = null
    private var statusHintView: TextView? = null
    private var logConsoleView: TextView? = null
    private var availableUpdate: AppUpdateInfo? = null
    private var isDownloadingUpdate: Boolean = false
    private var updateBannerBox: LinearLayout? = null
    private var updateStatusLabel: TextView? = null
    private var updateActionBtn: Button? = null
    private var searching = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        AppLog.info("Rustsec Android v${BuildConfig.VERSION_NAME} (build ${BuildConfig.VERSION_CODE}) started (Gamepad=${GamepadHandler.hasConnectedGamepad()})")
        RustsecNative.nativeStart(applicationContext)
        // Left by versions before 0.3. They sent this secret to a server, so it is not used any more.
        prefs.edit().remove("account_user").remove("account_secret").remove("signaling_url")
            .remove("manual_ip").remove("manual_name").remove("stream_mode").apply()
        rootContainer = FrameLayout(this)
        setContentView(rootContainer)
        renderCurrentScreen()
        checkUpdatesSilently()
    }

    private fun checkUpdatesSilently() {
        AppUpdater.checkForUpdate { info, _ ->
            if (info != null) {
                runOnUiThread {
                    availableUpdate = info
                    refreshUpdateUi()
                }
            }
        }
    }

    private fun refreshUpdateUi() {
        val upd = availableUpdate
        val banner = updateBannerBox
        if (banner != null) {
            banner.visibility = if (upd != null) View.VISIBLE else View.GONE
        }
        if (upd != null) {
            updateStatusLabel?.text = "Version ${upd.versionName} is available. Your settings stay."
            if (!isDownloadingUpdate) {
                updateActionBtn?.text = "Update to ${upd.versionName}"
                updateActionBtn?.isEnabled = true
            }
        }
    }

    private fun startInAppUpdate(upd: AppUpdateInfo) {
        if (isDownloadingUpdate) return
        isDownloadingUpdate = true
        updateActionBtn?.isEnabled = false
        updateActionBtn?.text = "Downloading..."
        AppUpdater.downloadAndInstall(
            activity = this,
            info = upd,
            onProgress = { pct, text ->
                updateStatusLabel?.text = text
                updateActionBtn?.text = "Downloading $pct%"
            },
            onDone = { err ->
                isDownloadingUpdate = false
                if (err != null) {
                    updateStatusLabel?.text = "Update status: $err"
                    updateActionBtn?.text = "Try again"
                    updateActionBtn?.isEnabled = true
                } else {
                    updateStatusLabel?.text = "Android asks whether to install version ${upd.versionName}. Tap Update there."
                    updateActionBtn?.text = "Install v${upd.versionName}"
                    updateActionBtn?.isEnabled = true
                }
            }
        )
    }

    override fun onDestroy() {
        AppLog.onUpdated = null
        super.onDestroy()
    }

    override fun onResume() {
        super.onResume()
        if (isSignedIn() && activeTab == 0) {
            refreshComputers()
        }
    }

    private fun isSignedIn(): Boolean = !prefs.getString("login_secret", "").isNullOrBlank()

    private fun renderCurrentScreen() {
        rootContainer.removeAllViews()
        if (!isSignedIn()) {
            rootContainer.addView(buildLoginView())
        } else {
            rootContainer.addView(buildMainShell())
            if (activeTab == 0) {
                refreshComputers()
            }
        }
    }

    // ==================== 1. SIGN IN ====================

    private fun buildLoginView(): View {
        val scroll = ScrollView(this).apply {
            isFillViewport = true
        }
        val wrap = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER
            setPadding(dp(28), dp(48), dp(28), dp(48))
        }
        scroll.addView(wrap)

        wrap.addView(picture(R.drawable.logo, 64))
        wrap.addView(label("Rustsec", 34f).apply {
            typeface = LIGHT
            gravity = Gravity.CENTER
            setPadding(0, dp(12), 0, dp(4))
        })
        wrap.addView(label("Sign in with the same account as on your PC.", 14f, GREY).apply {
            gravity = Gravity.CENTER
            setPadding(0, 0, 0, dp(28))
        })

        val userEdit = cleanInput("Username", prefs.getString("last_user", "") ?: "")
        val passEdit = cleanInput("Password", "", password = true)
        wrap.addView(userEdit)
        wrap.addView(passEdit)

        wrap.addView(button("Sign in", true, 48) {
            val u = userEdit.text.toString().trim()
            val answer = JSONObject(RustsecNative.nativeSignIn(u, passEdit.text.toString()))
            if (answer.has("error")) {
                Toast.makeText(this, answer.getString("error"), Toast.LENGTH_LONG).show()
                return@button
            }
            prefs.edit()
                .putString("last_user", u)
                .putString("login_secret", answer.getString("secret"))
                .remove("pcs")
                .apply()
            activeTab = 0
            renderCurrentScreen()
        })
        wrap.addView(label("There is no server that knows your account. All your devices need exactly the same username and password, with at least 10 characters.", 12f, GREY).apply {
            gravity = Gravity.CENTER
            setPadding(0, dp(18), 0, 0)
        })

        return scroll
    }

    // ==================== 2. WHAT IS AROUND EVERY PAGE ====================

    private fun buildMainShell(): View {
        val shell = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
        }

        // The logo on the left, whose account this is on the right
        val user = prefs.getString("last_user", "") ?: ""
        val topBar = LinearLayout(this).apply {
            gravity = Gravity.CENTER_VERTICAL
            setBackgroundColor(DARK)
            setPadding(dp(20), dp(12), dp(20), dp(12))
        }
        topBar.addView(picture(R.drawable.logo, 24))
        topBar.addView(View(this), LinearLayout.LayoutParams(0, 0, 1f))
        topBar.addView(label(user.take(1).uppercase(), 13f, INK).apply {
            typeface = Typeface.DEFAULT_BOLD
            gravity = Gravity.CENTER
            background = box(ORANGE, ORANGE, 13)
            layoutParams = LinearLayout.LayoutParams(dp(26), dp(26)).apply { marginEnd = dp(8) }
        })
        topBar.addView(label(user, 14f).apply { typeface = Typeface.DEFAULT_BOLD })
        shell.addView(topBar)
        shell.addView(divider())

        // Content area (Computers or Settings)
        val contentScroll = ScrollView(this).apply {
            layoutParams = LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f)
            isFillViewport = true
        }
        contentScroll.addView(if (activeTab == 0) buildComputersTab() else buildSettingsTab())
        shell.addView(contentScroll)
        shell.addView(divider())

        // Bottom Navigation Bar (Computers | Settings | Sign out)
        val bottomBar = LinearLayout(this).apply {
            setBackgroundColor(DARK)
        }
        bottomBar.addView(navButton(R.drawable.ic_computers, "Computers", activeTab == 0) {
            activeTab = 0
            renderCurrentScreen()
        })
        bottomBar.addView(navButton(R.drawable.ic_settings, "Settings", activeTab == 1) {
            activeTab = 1
            renderCurrentScreen()
        })
        bottomBar.addView(navButton(R.drawable.ic_leave, "Sign out", false, RED) {
            prefs.edit().remove("login_secret").remove("pcs").apply()
            renderCurrentScreen()
        })
        shell.addView(bottomBar)

        return shell
    }

    // ==================== 3. COMPUTERS ====================

    private fun buildComputersTab(): View {
        val col = page("Computers", "Connect to your computers, for work and for games.")

        col.addView(label("Reload", 15f, ORANGE).apply {
            typeface = Typeface.DEFAULT_BOLD
            setPadding(dp(24), dp(2), 0, dp(16))
            layoutParams = LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { gravity = Gravity.END }
            setOnClickListener { refreshComputers() }
        })

        // Only shown when GitHub has a newer version
        val updBox = card(col).apply {
            background = box(CARD, ORANGE, 8)
            visibility = if (availableUpdate != null) View.VISIBLE else View.GONE
        }
        val updLbl = label("", 14f)
        val updBtn = button("Update", true, 42) {
            availableUpdate?.let { startInAppUpdate(it) }
        }
        updBox.addView(updLbl)
        updBox.addView(updBtn)
        updateBannerBox = updBox
        updateStatusLabel = updLbl
        updateActionBtn = updBtn
        refreshUpdateUi()

        // One card for each PC
        val listBox = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
        }
        computerListView = listBox
        renderComputerCards()
        col.addView(listBox)

        val hint = label("", 13f, GREY)
        statusHintView = hint
        col.addView(hint)

        return col
    }

    private fun refreshComputers() {
        val secret = prefs.getString("login_secret", "") ?: ""
        if (secret.isEmpty()) return
        statusHintView?.text = "Looking for your PCs..."
        if (searching) return
        searching = true
        Thread {
            // Without this many phones do not hear what a PC on the same Wi-Fi calls out.
            val wifi = applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
            val ears = wifi?.createMulticastLock("rustsec")
            ears?.acquire()
            val found = try {
                JSONObject(RustsecNative.nativeFindPcs(secret, prefs.getString("pcs", "[]") ?: "[]"))
            } finally {
                ears?.release()
            }
            runOnUiThread {
                searching = false
                if (secret != prefs.getString("login_secret", "")) {
                    // Someone else has signed in meanwhile.
                    refreshComputers()
                } else {
                    val pcs = found.getJSONArray("pcs")
                    prefs.edit().putString("pcs", pcs.toString()).apply()
                    renderComputerCards()
                    val code = found.getString("code")
                    val trouble = found.getString("trouble")
                    statusHintView?.text = when {
                        trouble.isNotEmpty() -> trouble
                        pcs.length() == 0 -> "No PC yet. Open Rustsec there and sign in with the same username and password; it must show the login code $code."
                        else -> "Login code $code. Your PCs show the same one."
                    }
                }
            }
        }.start()
    }

    private fun renderComputerCards() {
        val box = computerListView ?: return
        box.removeAllViews()

        val pcs = JSONArray(prefs.getString("pcs", "[]") ?: "[]")
        for (i in 0 until pcs.length()) {
            val pc = pcs.getJSONObject(i)
            val on = !pc.isNull("near") || pc.getBoolean("online")
            val card = card(box).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
            }
            card.addView(picture(if (on) R.drawable.pc_on else R.drawable.pc_off, 65, 40))

            val infoCol = LinearLayout(this).apply {
                orientation = LinearLayout.VERTICAL
                setPadding(dp(14), 0, dp(10), 0)
                layoutParams = LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f)
            }
            infoCol.addView(label(pc.getString("name"), 15f).apply { typeface = Typeface.DEFAULT_BOLD })
            infoCol.addView(label(
                when {
                    !pc.isNull("near") -> "On this network"
                    on -> "Online"
                    else -> "Offline"
                }, 12.5f, GREY
            ))
            card.addView(infoCol)
            card.addView(button("Connect", false, 42) { connectToComputer(pc) }.apply {
                layoutParams = LinearLayout.LayoutParams(WRAP_CONTENT, dp(42))
            })
        }
    }

    private fun connectToComputer(pc: JSONObject) {
        startActivity(Intent(this, StreamActivity::class.java).apply {
            putExtra("secret", prefs.getString("login_secret", ""))
            putExtra("pc", pc.toString())
            putExtra("smooth_first", prefs.getBoolean("smooth_first", false))
        })
    }

    // ==================== 4. SETTINGS ====================

    private fun buildSettingsTab(): View {
        val col = page("Settings", "Changes count from the next connection on.")

        val lineCard = card(col, "When the line is slow")
        val group = RadioGroup(this)
        val smooth = prefs.getBoolean("smooth_first", false)
        group.addView(settingRadio("Keep it sharp (work and most games)", 1, !smooth))
        group.addView(settingRadio("Constant FPS (fast games)", 2, smooth))
        group.setOnCheckedChangeListener { _, checkedId ->
            prefs.edit().putBoolean("smooth_first", checkedId == 2).apply()
        }
        lineCard.addView(group)

        val updateCard = card(col, "Version")
        val newer = availableUpdate
        val verStatus = label(
            if (newer != null) "This is version ${BuildConfig.VERSION_NAME}. Version ${newer.versionName} is available."
            else "This is version ${BuildConfig.VERSION_NAME} (build ${BuildConfig.VERSION_CODE}).", 14f
        )
        updateStatusLabel = verStatus
        updateCard.addView(verStatus)
        val updateBtn = button(if (newer != null) "Update to ${newer.versionName}" else "Check for updates", newer != null, 42) {
            val found = availableUpdate
            if (found != null) startInAppUpdate(found) else lookForUpdate(it, verStatus)
        }
        updateActionBtn = updateBtn
        updateCard.addView(updateBtn)

        val logCard = card(col, "Log")
        logCard.addView(label("What Rustsec did, for when something is wrong. It contains names and network addresses, but no password.", 13f, GREY))
        val actionRow = LinearLayout(this)
        actionRow.addView(button("Copy log", false, 42) {
            val cm = getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
            cm?.setPrimaryClip(ClipData.newPlainText("Rustsec Logs", AppLog.exportText() + "\n" + RustsecNative.nativeLog()))
            Toast.makeText(this, "The log is copied", Toast.LENGTH_SHORT).show()
        }.apply { layoutParams = LinearLayout.LayoutParams(0, dp(42), 1f).apply { marginEnd = dp(10) } })
        actionRow.addView(button("Clear", false, 42) {
            AppLog.clear()
            AppLog.info("Logs cleared.")
        }.apply { layoutParams = LinearLayout.LayoutParams(0, dp(42), 1f) })
        logCard.addView(actionRow, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { setMargins(0, dp(12), 0, dp(12)) })

        val logText = label("", 11f).apply {
            typeface = Typeface.MONOSPACE
            setPadding(dp(10), dp(10), dp(10), dp(10))
            setTextIsSelectable(true)
            background = box(DARK, EDGE, 6)
            minHeight = dp(180)
        }
        logConsoleView = logText
        refreshLogConsole()
        AppLog.onUpdated = { runOnUiThread { refreshLogConsole() } }
        logCard.addView(logText)

        return col
    }

    private fun lookForUpdate(asked: Button, status: TextView) {
        asked.isEnabled = false
        asked.text = "Looking for updates..."
        AppUpdater.checkForUpdate { info, err ->
            runOnUiThread {
                if (info != null) {
                    availableUpdate = info
                    refreshUpdateUi()
                } else {
                    asked.isEnabled = true
                    asked.text = "Check for updates"
                    status.text = if (err != null) "Could not look for updates: $err" else "Version ${BuildConfig.VERSION_NAME} is the newest one."
                }
            }
        }
    }

    private fun refreshLogConsole() {
        val tv = logConsoleView ?: return
        val entries = AppLog.snapshot()
        val sb = SpannableStringBuilder()
        // Show newest logs at top so errors are immediately visible without scrolling!
        for (entry in entries.asReversed().take(80)) {
            val start = sb.length
            val line = "[${entry.time}] [${entry.level}] ${entry.message}\n"
            sb.append(line)
            val color = when (entry.level) {
                "ERR", "ERROR" -> RED
                "WARN" -> ORANGE
                else -> WHITE
            }
            sb.setSpan(ForegroundColorSpan(color), start, sb.length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        }
        sb.append(RustsecNative.nativeLog())
        tv.text = sb
    }

    // ==================== HELPERS ====================

    /** A page with its title. The rest is put below. */
    private fun page(title: String, about: String): LinearLayout = LinearLayout(this).apply {
        orientation = LinearLayout.VERTICAL
        setPadding(dp(20), dp(20), dp(20), dp(24))
        addView(label(title, 36f).apply { typeface = LIGHT })
        addView(label(about, 14f).apply { setPadding(0, dp(2), 0, dp(14)) })
        addView(divider())
        addView(View(context), LinearLayout.LayoutParams(0, dp(14)))
    }

    private fun divider(): View = View(this).apply {
        setBackgroundColor(EDGE)
        layoutParams = LinearLayout.LayoutParams(MATCH_PARENT, dp(1))
    }

    private fun card(page: LinearLayout, name: String = ""): LinearLayout {
        val card = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(16), dp(16), dp(16), dp(16))
            background = box(CARD, EDGE, 8)
        }
        if (name.isNotEmpty()) {
            card.addView(label(name, 15f).apply {
                typeface = Typeface.DEFAULT_BOLD
                setPadding(0, 0, 0, dp(6))
            })
        }
        page.addView(card, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { bottomMargin = dp(14) })
        return card
    }

    /** An orange one is for what most people want next. */
    private fun button(name: String, main: Boolean, height: Int, onClick: (Button) -> Unit): Button = Button(this).apply {
        text = name
        isAllCaps = false
        textSize = 14f
        typeface = Typeface.DEFAULT_BOLD
        stateListAnimator = null
        setTextColor(if (main) INK else WHITE)
        background = touchable(if (main) box(ORANGE, ORANGE, 6) else box(CARD, WHITE, 6))
        setPadding(dp(18), 0, dp(18), 0)
        layoutParams = LinearLayout.LayoutParams(MATCH_PARENT, dp(height)).apply { topMargin = dp(12) }
        setOnClickListener { onClick(this) }
    }

    private fun navButton(icon: Int, name: String, active: Boolean, colour: Int = WHITE, onClick: () -> Unit): LinearLayout =
        LinearLayout(this).apply {
            val shown = if (active) ORANGE else colour
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER
            isSelected = active
            setPadding(0, dp(10), 0, dp(10))
            background = touchable(null)
            layoutParams = LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f)
            addView(picture(icon, 22, colour = shown))
            addView(label(name, 12f, shown).apply {
                gravity = Gravity.CENTER
                setPadding(0, dp(4), 0, 0)
            })
            setOnClickListener { onClick() }
        }

    private fun cleanInput(name: String, initial: String, password: Boolean = false): EditText =
        EditText(this).apply {
            hint = name
            setText(initial)
            setTextColor(WHITE)
            setHintTextColor(GREY)
            textSize = 15f
            setSingleLine(true)
            if (password) {
                inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD
            }
            setPadding(dp(14), dp(13), dp(14), dp(13))
            background = box(DARK, EDGE, 6)
            layoutParams = LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { bottomMargin = dp(12) }
        }

    private fun settingRadio(name: String, idVal: Int, checked: Boolean): RadioButton =
        RadioButton(this).apply {
            id = idVal
            text = name
            isChecked = checked
            setTextColor(WHITE)
            textSize = 14f
            setPadding(dp(6), dp(8), dp(4), dp(8))
        }
}
