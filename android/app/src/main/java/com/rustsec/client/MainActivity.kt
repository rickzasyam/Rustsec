package com.rustsec.client

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.net.wifi.WifiManager
import android.os.Bundle
import android.text.InputType
import android.text.SpannableStringBuilder
import android.text.Spanned
import android.text.style.ForegroundColorSpan
import android.view.Gravity
import android.view.View
import android.widget.Button
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.ImageView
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
 * Parsec-inspired minimalist Android UI:
 * - Sign in once with the same username and password as on the PC
 * - "Computers" with Reload and 1-tap Connect cards
 * - Bottom navigation: Computers | Settings | Sign Out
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
        rootContainer = FrameLayout(this).apply {
            setBackgroundColor(Color.parseColor("#111318"))
        }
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

    // ==================== 1. PARSEC-STYLE SIGN IN SCREEN ====================

    private fun buildLoginView(): View {
        val scroll = ScrollView(this).apply {
            setBackgroundColor(Color.parseColor("#0E1117"))
            isFillViewport = true
        }
        val wrap = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER
            setPadding(dp(28), dp(48), dp(28), dp(48))
        }
        scroll.addView(wrap)

        val logo = ImageView(this).apply {
            setImageResource(R.mipmap.ic_launcher)
            layoutParams = LinearLayout.LayoutParams(dp(84), dp(84)).apply {
                bottomMargin = dp(14)
            }
        }
        wrap.addView(logo)

        wrap.addView(TextView(this).apply {
            text = "RUSTSEC"
            textSize = 26f
            setTextColor(Color.WHITE)
            paint.isFakeBoldText = true
            gravity = Gravity.CENTER
        })
        wrap.addView(TextView(this).apply {
            text = "Sign in with the same account as your PC"
            textSize = 13f
            setTextColor(Color.parseColor("#94A3B8"))
            gravity = Gravity.CENTER
            setPadding(0, dp(4), 0, dp(28))
        })

        val card = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(20), dp(20), dp(20), dp(20))
            background = roundedBg("#161B26", "#263043", 14)
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT
            )
        }

        val userEdit = cleanInput("Username", prefs.getString("last_user", "") ?: "")
        val passEdit = cleanInput("Password", "", password = true)

        card.addView(fieldLabel("Username"))
        card.addView(userEdit)
        card.addView(fieldLabel("Password"))
        card.addView(passEdit)
        card.addView(TextView(this).apply {
            text = "There is no server that knows your account. All your devices need exactly the same username and password, with at least 10 characters."
            textSize = 11.5f
            setTextColor(Color.parseColor("#64748B"))
            setPadding(0, dp(2), 0, dp(6))
        })

        val signInBtn = Button(this).apply {
            text = "Sign In"
            isAllCaps = false
            textSize = 15f
            setTextColor(Color.WHITE)
            background = roundedBg("#2563EB", "#3B82F6", 10)
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                dp(48)
            ).apply { topMargin = dp(10) }
            setOnClickListener {
                val u = userEdit.text.toString().trim()
                val answer = JSONObject(RustsecNative.nativeSignIn(u, passEdit.text.toString()))
                if (answer.has("error")) {
                    Toast.makeText(this@MainActivity, answer.getString("error"), Toast.LENGTH_LONG).show()
                    return@setOnClickListener
                }
                prefs.edit()
                    .putString("last_user", u)
                    .putString("login_secret", answer.getString("secret"))
                    .remove("pcs")
                    .apply()
                activeTab = 0
                renderCurrentScreen()
            }
        }
        card.addView(signInBtn)
        wrap.addView(card)

        return scroll
    }

    // ==================== 2. MAIN PARSEC-STYLE SHELL ====================

    private fun buildMainShell(): View {
        val shell = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(Color.parseColor("#181A1F"))
        }

        // Top Account Header Bar (matches Parsec mobile top-right badge!)
        val topBar = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL or Gravity.END
            setBackgroundColor(Color.parseColor("#121419"))
            setPadding(dp(16), dp(12), dp(18), dp(12))
        }
        val miniLogo = ImageView(this).apply {
            setImageResource(R.mipmap.ic_launcher)
            layoutParams = LinearLayout.LayoutParams(dp(22), dp(22)).apply {
                marginEnd = dp(8)
            }
        }
        val userLabel = TextView(this).apply {
            text = prefs.getString("last_user", "")
            textSize = 14f
            setTextColor(Color.WHITE)
            paint.isFakeBoldText = true
        }
        topBar.addView(miniLogo)
        topBar.addView(userLabel)
        shell.addView(topBar)

        // Content area (Computers or Settings)
        val contentScroll = ScrollView(this).apply {
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                0,
                1f
            )
            isFillViewport = true
        }
        contentScroll.addView(if (activeTab == 0) buildComputersTab() else buildSettingsTab())
        shell.addView(contentScroll)

        // Bottom Navigation Bar (Computers | Settings | Sign Out)
        val bottomBar = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER
            setBackgroundColor(Color.parseColor("#121419"))
            setPadding(dp(12), dp(10), dp(12), dp(14))
        }
        bottomBar.addView(navButton("Computers", activeTab == 0, "#38BDF8") {
            activeTab = 0
            renderCurrentScreen()
        })
        bottomBar.addView(navButton("Settings", activeTab == 1, "#38BDF8") {
            activeTab = 1
            renderCurrentScreen()
        })
        bottomBar.addView(navButton("Sign Out", false, "#F87171") {
            prefs.edit().remove("login_secret").remove("pcs").apply()
            renderCurrentScreen()
        })
        shell.addView(bottomBar)

        return shell
    }

    // ==================== 3. COMPUTERS TAB (PARSEC STYLE) ====================

    private fun buildComputersTab(): View {
        val col = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(20), dp(22), dp(20), dp(24))
        }

        col.addView(TextView(this).apply {
            text = "Computers"
            textSize = 34f
            setTextColor(Color.WHITE)
        })
        col.addView(TextView(this).apply {
            text = "Connect to your computer in low-latency gaming & desktop mode."
            textSize = 14f
            setTextColor(Color.parseColor("#9CA3AF"))
            setPadding(0, dp(6), 0, dp(16))
        })

        // Divider
        col.addView(View(this).apply {
            setBackgroundColor(Color.parseColor("#2A2E37"))
            layoutParams = LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, dp(1)).apply {
                bottomMargin = dp(16)
            }
        })

        col.addView(TextView(this).apply {
            text = "Reload"
            textSize = 15f
            setTextColor(Color.parseColor("#38BDF8"))
            paint.isFakeBoldText = true
            setPadding(0, 0, dp(12), dp(14))
            setOnClickListener { refreshComputers() }
        })

        // 1-Tap In-App Update Banner (only shown when a newer GitHub Release is available!)
        val updBox = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(14), dp(12), dp(14), dp(12))
            background = roundedBg("#0F2438", "#0284C7", 10)
            visibility = if (availableUpdate != null) View.VISIBLE else View.GONE
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT
            ).apply { bottomMargin = dp(14) }
        }
        val updLbl = TextView(this).apply {
            textSize = 12.5f
            setTextColor(Color.parseColor("#E0F2FE"))
        }
        val updBtn = Button(this).apply {
            text = "Update Now"
            isAllCaps = false
            textSize = 13f
            setTextColor(Color.WHITE)
            background = roundedBg("#0284C7", "#38BDF8", 8)
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                dp(40)
            ).apply { topMargin = dp(8) }
            setOnClickListener {
                availableUpdate?.let { startInAppUpdate(it) }
            }
        }
        updBox.addView(updLbl)
        updBox.addView(updBtn)
        updateBannerBox = updBox
        updateStatusLabel = updLbl
        updateActionBtn = updBtn
        refreshUpdateUi()
        col.addView(updBox)

        // Computer Cards Container
        val listBox = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
        }
        computerListView = listBox
        renderComputerCards()
        col.addView(listBox)

        val hint = TextView(this).apply {
            textSize = 12f
            setTextColor(Color.parseColor("#6B7280"))
            setPadding(0, dp(10), 0, 0)
        }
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
            val card = LinearLayout(this).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
                setPadding(dp(16), dp(18), dp(16), dp(18))
                background = roundedBg("#1F232B", "#323846", 8)
                layoutParams = LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT
                ).apply { bottomMargin = dp(12) }
            }

            val icon = ImageView(this).apply {
                setImageResource(R.mipmap.ic_launcher)
                layoutParams = LinearLayout.LayoutParams(dp(38), dp(38)).apply {
                    marginEnd = dp(14)
                }
            }
            card.addView(icon)

            val infoCol = LinearLayout(this).apply {
                orientation = LinearLayout.VERTICAL
                layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
                    marginEnd = dp(10)
                }
            }
            infoCol.addView(TextView(this).apply {
                text = pc.getString("name")
                textSize = 15f
                setTextColor(Color.WHITE)
                paint.isFakeBoldText = true
            })
            infoCol.addView(TextView(this).apply {
                text = when {
                    !pc.isNull("near") -> "On this network"
                    pc.getBoolean("online") -> "Online"
                    else -> "Offline"
                }
                textSize = 12f
                setTextColor(Color.parseColor("#9CA3AF"))
                setPadding(0, dp(2), 0, 0)
            })
            card.addView(infoCol)

            // Crisp outlined Parsec-style Connect button!
            val connectBtn = Button(this).apply {
                text = "Connect"
                isAllCaps = false
                textSize = 14f
                setTextColor(Color.WHITE)
                paint.isFakeBoldText = true
                setPadding(dp(18), dp(6), dp(18), dp(6))
                minHeight = dp(40)
                minimumHeight = dp(40)
                background = roundedBg("#232833", "#D1D5DB", 6)
                setOnClickListener { connectToComputer(pc) }
            }
            card.addView(connectBtn)

            box.addView(card)
        }
    }

    private fun connectToComputer(pc: JSONObject) {
        startActivity(Intent(this, StreamActivity::class.java).apply {
            putExtra("secret", prefs.getString("login_secret", ""))
            putExtra("pc", pc.toString())
            putExtra("smooth_first", prefs.getBoolean("smooth_first", false))
        })
    }

    // ==================== 4. CLEAN SETTINGS TAB ====================

    private fun buildSettingsTab(): View {
        val col = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(20), dp(22), dp(20), dp(28))
        }

        col.addView(TextView(this).apply {
            text = "Settings"
            textSize = 30f
            setTextColor(Color.WHITE)
            setPadding(0, 0, 0, dp(16))
        })

        // Profile Card (vertical RadioButtons -> zero ugly text wrapping!)
        val profileCard = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(16), dp(16), dp(16), dp(16))
            background = roundedBg("#1F232B", "#323846", 10)
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT
            ).apply { bottomMargin = dp(14) }
        }
        profileCard.addView(fieldLabel("When the internet is slow"))
        val group = RadioGroup(this).apply { orientation = RadioGroup.VERTICAL }
        val smooth = prefs.getBoolean("smooth_first", false)
        group.addView(settingRadio("Keep it sharp (work and most games)", 1, !smooth))
        group.addView(settingRadio("Keep it smooth (fast games)", 2, smooth))
        group.setOnCheckedChangeListener { _, checkedId ->
            prefs.edit().putBoolean("smooth_first", checkedId == 2).apply()
        }
        profileCard.addView(group)
        col.addView(profileCard)

        // ==================== APP VERSION & IN-APP OTA UPDATER ====================
        val updateCard = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(16), dp(16), dp(16), dp(16))
            background = roundedBg("#1F232B", "#323846", 10)
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT
            ).apply { topMargin = dp(14) }
        }
        updateCard.addView(fieldLabel("Version"))
        val verStatus = TextView(this).apply {
            text = availableUpdate?.let {
                "This is version ${BuildConfig.VERSION_NAME}. Version ${it.versionName} is available."
            } ?: "This is version ${BuildConfig.VERSION_NAME} (build ${BuildConfig.VERSION_CODE})."
            textSize = 13f
            setTextColor(Color.parseColor("#CBD5E1"))
            setPadding(0, 0, 0, dp(10))
        }
        updateStatusLabel = verStatus
        updateCard.addView(verStatus)

        val checkUpdBtn = Button(this).apply {
            text = availableUpdate?.let { "Update to ${it.versionName}" } ?: "Check for Updates"
            isAllCaps = false
            setTextColor(Color.WHITE)
            background = roundedBg("#0284C7", "#38BDF8", 8)
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                dp(44)
            )
            setOnClickListener {
                val existing = availableUpdate
                if (existing != null) {
                    startInAppUpdate(existing)
                } else {
                    isEnabled = false
                    text = "Checking GitHub Releases..."
                    AppUpdater.checkForUpdate { info, err ->
                        runOnUiThread {
                            isEnabled = true
                            if (info != null) {
                                availableUpdate = info
                                verStatus.text = "Version ${info.versionName} is available."
                                text = "Update to ${info.versionName}"
                            } else if (err != null) {
                                verStatus.text = "Could not check for updates: $err"
                                text = "Check for Updates"
                            } else {
                                verStatus.text = "Version ${BuildConfig.VERSION_NAME} is the newest."
                                text = "Check for Updates"
                            }
                        }
                    }
                }
            }
        }
        updateActionBtn = checkUpdBtn
        updateCard.addView(checkUpdBtn)
        col.addView(updateCard)

        // ==================== ACTIVITY & ERROR LOGS PANEL ====================
        val logCard = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(16), dp(16), dp(16), dp(16))
            background = roundedBg("#1F232B", "#323846", 10)
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT
            ).apply { topMargin = dp(14) }
        }
        logCard.addView(fieldLabel("Log"))

        val actionRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT
            ).apply { bottomMargin = dp(10) }
        }

        val copyBtn = smallActionBtn("Copy Logs", "#2563EB") {
            val cm = getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
            cm?.setPrimaryClip(ClipData.newPlainText("Rustsec Logs", AppLog.exportText() + "\n" + RustsecNative.nativeLog()))
            Toast.makeText(this, "Logs copied to clipboard!", Toast.LENGTH_SHORT).show()
        }

        val clearBtn = smallActionBtn("Clear", "#475569") {
            AppLog.clear()
            AppLog.info("Logs cleared.")
        }

        actionRow.addView(copyBtn)
        actionRow.addView(clearBtn)
        logCard.addView(actionRow)

        val logText = TextView(this).apply {
            typeface = Typeface.MONOSPACE
            textSize = 11f
            setTextColor(Color.parseColor("#CBD5E1"))
            setPadding(dp(10), dp(10), dp(10), dp(10))
            setTextIsSelectable(true)
            background = roundedBg("#0B0E14", "#1E293B", 8)
            minHeight = dp(180)
        }
        logConsoleView = logText
        refreshLogConsole()
        AppLog.onUpdated = { runOnUiThread { refreshLogConsole() } }

        logCard.addView(logText)
        col.addView(logCard)

        return col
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
                "ERR", "ERROR" -> Color.parseColor("#F87171")
                "WARN" -> Color.parseColor("#FBBF24")
                else -> Color.parseColor("#CBD5E1")
            }
            sb.setSpan(ForegroundColorSpan(color), start, sb.length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        }
        sb.append(RustsecNative.nativeLog())
        tv.text = sb
    }

    private fun smallActionBtn(label: String, bgHex: String, onClick: () -> Unit): Button =
        Button(this).apply {
            text = label
            isAllCaps = false
            textSize = 12f
            setTextColor(Color.WHITE)
            setPadding(dp(8), dp(4), dp(8), dp(4))
            minHeight = dp(36)
            minimumHeight = dp(36)
            background = roundedBg(bgHex, bgHex, 6)
            layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
                marginEnd = dp(6)
            }
            setOnClickListener { onClick() }
        }

    // ==================== HELPERS ====================

    private fun navButton(label: String, active: Boolean, colorHex: String, onClick: () -> Unit): TextView =
        TextView(this).apply {
            text = label
            textSize = 13f
            gravity = Gravity.CENTER
            paint.isFakeBoldText = active
            setTextColor(if (active) Color.parseColor(colorHex) else Color.parseColor("#9CA3AF"))
            setPadding(dp(18), dp(8), dp(18), dp(8))
            if (active) {
                background = roundedBg("#1E293B", "#38BDF8", 20)
            }
            layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
                marginStart = dp(4)
                marginEnd = dp(4)
            }
            setOnClickListener { onClick() }
        }

    private fun fieldLabel(text: String): TextView = TextView(this).apply {
        this.text = text
        textSize = 12f
        setTextColor(Color.parseColor("#94A3B8"))
        setPadding(0, dp(4), 0, dp(6))
    }

    private fun cleanInput(hint: String, initial: String, password: Boolean = false): EditText =
        EditText(this).apply {
            this.hint = hint
            setText(initial)
            setTextColor(Color.WHITE)
            setHintTextColor(Color.parseColor("#64748B"))
            textSize = 14f
            setSingleLine(true)
            if (password) {
                inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD
            }
            setPadding(dp(12), dp(10), dp(12), dp(10))
            background = roundedBg("#0E1117", "#334155", 8)
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT
            ).apply { bottomMargin = dp(10) }
        }

    private fun settingRadio(label: String, idVal: Int, checked: Boolean): RadioButton =
        RadioButton(this).apply {
            id = idVal
            text = label
            isChecked = checked
            setTextColor(Color.parseColor("#E5E7EB"))
            textSize = 13f
            setPadding(dp(4), dp(6), dp(4), dp(6))
        }

    private fun roundedBg(fillHex: String, strokeHex: String, radiusDp: Int): GradientDrawable =
        GradientDrawable().apply {
            setColor(Color.parseColor(fillHex))
            cornerRadius = dp(radiusDp).toFloat()
            setStroke(dp(1), Color.parseColor(strokeHex))
        }

    private fun dp(v: Int): Int = (v * resources.displayMetrics.density).toInt()
}
