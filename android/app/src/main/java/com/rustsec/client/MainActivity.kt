package com.rustsec.client

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.os.Bundle
import android.text.Editable
import android.text.InputType
import android.text.SpannableStringBuilder
import android.text.Spanned
import android.text.TextWatcher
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

data class DiscoveredComputer(
    val displayName: String,
    val subtitle: String,
    val isWan: Boolean,
    val directAddr: String,
    val peerId: String
)

/**
 * Parsec-inspired minimalist Android UI:
 * - Sign In once with Username + Password (automatically pairs with rustsec.exe using the same account!)
 * - Clean "Computers" Home Screen with Search, Reload, VPN warning banner, and 1-tap Connect cards
 * - Bottom navigation: Computers | Settings | Sign Out
 */
class MainActivity : AppCompatActivity() {

    private val prefs by lazy { getSharedPreferences("rustsec_prefs", MODE_PRIVATE) }

    private lateinit var rootContainer: FrameLayout
    private var allComputers: List<DiscoveredComputer> = emptyList()
    private var searchFilter: String = ""
    private var activeTab: Int = 0 // 0 = Computers, 1 = Settings

    private var computerListView: LinearLayout? = null
    private var statusHintView: TextView? = null
    private var logConsoleView: TextView? = null
    private var availableUpdate: AppUpdateInfo? = null
    private var isDownloadingUpdate: Boolean = false
    private var updateBannerBox: LinearLayout? = null
    private var updateStatusLabel: TextView? = null
    private var updateActionBtn: Button? = null
    @Volatile private var resolvedSignalingUrl: String = ""

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        AppLog.info("Rustsec Android v${BuildConfig.VERSION_NAME} (build ${BuildConfig.VERSION_CODE}) started (VPN=${isAndroidVpnActive()}, Gamepad=${GamepadHandler.hasConnectedGamepad()})")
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
            updateStatusLabel?.text = "Update baru tersedia: v${upd.versionName} (build ${upd.versionCode}) — tap untuk update langsung tanpa uninstall!"
            if (!isDownloadingUpdate) {
                updateActionBtn?.text = "Update ke v${upd.versionName}"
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
                    updateActionBtn?.text = "Coba Update Lagi"
                    updateActionBtn?.isEnabled = true
                } else {
                    updateStatusLabel?.text = "Installer terbuka — tap Update untuk pasang v${upd.versionName}!"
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

    private fun isSignedIn(): Boolean =
        !prefs.getString("account_user", "").isNullOrBlank() &&
            !prefs.getString("account_secret", "").isNullOrBlank()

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

        val userEdit = cleanInput("Username (e.g. Rickzasyam)", prefs.getString("last_user", "Rickzasyam") ?: "Rickzasyam")
        val passEdit = cleanInput("Password / Pair PIN", "", password = true)

        card.addView(fieldLabel("Username"))
        card.addView(userEdit)
        card.addView(fieldLabel("Password"))
        card.addView(passEdit)
        card.addView(TextView(this).apply {
            text = "LAN & WAN Signaling configured automatically — just sign in like Parsec."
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
                val p = passEdit.text.toString()
                if (u.isEmpty() || p.isEmpty()) {
                    Toast.makeText(this@MainActivity, "Please enter Username & Password", Toast.LENGTH_SHORT).show()
                    return@setOnClickListener
                }
                val derived = try {
                    RustsecNative.nativeDeriveAccountSecret(u, p)
                } catch (_: Throwable) {
                    "$u:$p"
                }
                prefs.edit()
                    .putString("account_user", u)
                    .putString("last_user", u)
                    .putString("account_secret", derived)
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
        val userName = prefs.getString("account_user", "User") ?: "User"
        val userLabel = TextView(this).apply {
            text = userName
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
            prefs.edit().remove("account_user").remove("account_secret").apply()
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

        // Search + Reload row (just like Parsec!)
        val searchRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT
            ).apply { bottomMargin = dp(16) }
        }
        val searchEdit = EditText(this).apply {
            hint = "Search Computers"
            setText(searchFilter)
            setTextColor(Color.WHITE)
            setHintTextColor(Color.parseColor("#6B7280"))
            textSize = 14f
            setSingleLine(true)
            setPadding(dp(12), dp(9), dp(12), dp(9))
            background = roundedBg("#121419", "#374151", 6)
            layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
                marginEnd = dp(14)
            }
            addTextChangedListener(object : TextWatcher {
                override fun beforeTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) {}
                override fun onTextChanged(s: CharSequence?, start: Int, before: Int, count: Int) {
                    searchFilter = s?.toString()?.trim()?.lowercase() ?: ""
                    renderComputerCards()
                }
                override fun afterTextChanged(s: Editable?) {}
            })
        }
        val reloadBtn = TextView(this).apply {
            text = "Reload"
            textSize = 15f
            setTextColor(Color.parseColor("#38BDF8"))
            paint.isFakeBoldText = true
            setPadding(dp(8), dp(8), dp(4), dp(8))
            setOnClickListener { refreshComputers() }
        }
        searchRow.addView(searchEdit)
        searchRow.addView(reloadBtn)
        col.addView(searchRow)

        // Proactive Android VPN warning banner (saves hours of debugging LAN timeouts!)
        if (isAndroidVpnActive()) {
            col.addView(TextView(this).apply {
                text = "⚠ VPN aktif di HP kamu — sebagian VPN memblokir koneksi LAN lokal. Jika gagal konek, matikan VPN sementara atau aktifkan LAN bypass."
                textSize = 12f
                setTextColor(Color.parseColor("#FDE68A"))
                setPadding(dp(12), dp(10), dp(12), dp(10))
                background = roundedBg("#2B2311", "#854D0E", 8)
                layoutParams = LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT
                ).apply { bottomMargin = dp(14) }
            })
        }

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
        col.addView(listBox)

        // Subtle footer hint (EasySMX status + manual IP info)
        val hint = TextView(this).apply {
            text = "Searching your network..."
            textSize = 12f
            setTextColor(Color.parseColor("#6B7280"))
            setPadding(0, dp(10), 0, 0)
        }
        statusHintView = hint
        col.addView(hint)

        return col
    }

    private fun resolveEffectiveSignalingUrl(): String {
        val custom = prefs.getString("signaling_url", "")?.trim() ?: ""
        // If user entered a permanent self-hosted custom URL (not an ephemeral trycloudflare tunnel), respect it.
        if (custom.isNotEmpty() && !custom.contains(".trycloudflare.com", ignoreCase = true)) {
            resolvedSignalingUrl = custom
            return custom
        }
        // Otherwise auto-fetch the live Zero-Config Rustsec signaling server URL!
        val autoUrl = AppUpdater.fetchAutoSignalingUrl()
        if (!autoUrl.isNullOrBlank()) {
            if (resolvedSignalingUrl != autoUrl) {
                AppLog.info("Auto-Signaling ready: $autoUrl")
            }
            resolvedSignalingUrl = autoUrl
            return autoUrl
        }
        // Offline / fallback to cached URL if GitHub is momentarily unreachable
        val fallback = resolvedSignalingUrl.ifEmpty { custom }
        return fallback
    }

    private fun refreshComputers() {
        statusHintView?.text = "Scanning LAN (<1ms) & WAN..."
        val secret = prefs.getString("account_secret", "") ?: ""

        Thread {
            val sigUrl = resolveEffectiveSignalingUrl()
            val discovered = mutableListOf<DiscoveredComputer>()

            // 1. Auto-discover LAN PCs (<1ms)
            try {
                val lanArr = JSONArray(RustsecNative.nativeDiscoverLanHosts(1500))
                AppLog.info("LAN scan found ${lanArr.length()} host(s) (VPN=${isAndroidVpnActive()})")
                for (i in 0 until lanArr.length()) {
                    val o = lanArr.getJSONObject(i)
                    val name = o.optString("display_name", "PC Rumah")
                    val addr = o.optString("addr", "")
                    val gpu = o.optString("gpu_name", "RTX GPU")
                    if (addr.isNotEmpty()) {
                        discovered.add(
                            DiscoveredComputer(
                                displayName = name,
                                subtitle = "Your Computer · Direct LAN ($gpu)",
                                isWan = false,
                                directAddr = addr,
                                peerId = o.optString("peer_id", "")
                            )
                        )
                    }
                }
            } catch (e: Throwable) {
                AppLog.err("LAN scan exception: ${e.message}")
            }

            // 2. Auto-fetch Online WAN PCs if Signaling URL configured
            if (sigUrl.isNotEmpty()) {
                try {
                    val raw = RustsecNative.nativeFetchWanHosts(sigUrl, secret)
                    val resp = JSONObject(raw)
                    val err = resp.optString("error", "")
                    if (err.isNotEmpty() && err != "null") {
                        AppLog.err("WAN Signaling ($sigUrl) error: $err")
                    }
                    val wanArr = resp.optJSONArray("hosts") ?: JSONArray()
                    AppLog.info("WAN Signaling ($sigUrl) returned ${wanArr.length()} online host(s)")
                    for (i in 0 until wanArr.length()) {
                        val o = wanArr.getJSONObject(i)
                        val pid = o.optString("peer_id", "")
                        if (discovered.none { it.peerId == pid }) {
                            val name = o.optString("display_name", "Remote PC")
                            val nat = o.optString("nat_type", "P2P")
                            discovered.add(
                                DiscoveredComputer(
                                    displayName = name,
                                    subtitle = "Your Computer · WAN Zero-VPN ($nat)",
                                    isWan = true,
                                    directAddr = "",
                                    peerId = pid
                                )
                            )
                        }
                    }
                } catch (e: Throwable) {
                    AppLog.err("WAN Signaling exception: ${e.message}")
                }
            }

            // 3. Fallback card for saved Manual PC IP (if router isolates UDP broadcast)
            val savedIp = prefs.getString("manual_ip", "192.168.2.200:47960")?.trim() ?: ""
            if (discovered.isEmpty() && savedIp.contains(":")) {
                discovered.add(
                    DiscoveredComputer(
                        displayName = prefs.getString("manual_name", "PC-RUMAH-RTX3070") ?: "PC-RUMAH-RTX3070",
                        subtitle = "Your Computer · Direct ($savedIp)",
                        isWan = false,
                        directAddr = savedIp,
                        peerId = "saved-manual"
                    )
                )
            }

            runOnUiThread {
                allComputers = discovered
                renderComputerCards()
                val pad = if (GamepadHandler.hasConnectedGamepad()) " · EasySMX M15 Ready" else ""
                val modeName = modeLabel(prefs.getInt("stream_mode", 1))
                statusHintView?.text = "Profile: $modeName$pad · Tap Settings to change IP or Profile"
            }
        }.start()
    }

    private fun renderComputerCards() {
        val box = computerListView ?: return
        box.removeAllViews()

        val filtered = allComputers.filter {
            searchFilter.isEmpty() || it.displayName.lowercase().contains(searchFilter)
        }

        for (pc in filtered) {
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
                text = pc.displayName
                textSize = 15f
                setTextColor(Color.WHITE)
                paint.isFakeBoldText = true
            })
            infoCol.addView(TextView(this).apply {
                text = pc.subtitle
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

    private fun connectToComputer(pc: DiscoveredComputer) {
        val secret = prefs.getString("account_secret", "") ?: ""
        val mode = prefs.getInt("stream_mode", 1)
        val intent = Intent(this, StreamActivity::class.java).apply {
            if (pc.isWan) {
                val activeSig = resolvedSignalingUrl.ifEmpty {
                    prefs.getString("signaling_url", "")?.trim() ?: ""
                }
                putExtra("connect_type", "wan")
                putExtra("signaling_url", activeSig)
                putExtra("host_id", pc.peerId)
            } else {
                putExtra("connect_type", "direct")
                putExtra("host_addr", pc.directAddr)
            }
            putExtra("secret", secret)
            putExtra("mode", mode)
        }
        startActivity(intent)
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
        profileCard.addView(fieldLabel("Streaming Profile"))
        val savedMode = prefs.getInt("stream_mode", 1)
        val group = RadioGroup(this).apply { orientation = RadioGroup.VERTICAL }
        group.addView(settingRadio("Game LAN 120Hz (Ultra-Low Latency Wi-Fi)", 1, savedMode == 1))
        group.addView(settingRadio("Game WAN 4G/5G (Adaptive Bitrate + FEC)", 2, savedMode == 2))
        group.addView(settingRadio("Work 4:4:4 (Sharp Text & Desktop Zoom)", 0, savedMode == 0))
        group.setOnCheckedChangeListener { _, checkedId ->
            prefs.edit().putInt("stream_mode", checkedId).apply()
        }
        profileCard.addView(group)
        col.addView(profileCard)

        // Network & Fallback Card
        val netCard = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(16), dp(16), dp(16), dp(16))
            background = roundedBg("#1F232B", "#323846", 10)
        }
        netCard.addView(fieldLabel("Fallback Direct PC Address (LAN IP:Port)"))
        val ipEdit = cleanInput("192.168.2.200:47960", prefs.getString("manual_ip", "192.168.2.200:47960") ?: "192.168.2.200:47960")
        netCard.addView(ipEdit)

        netCard.addView(fieldLabel("Custom Signaling Server (Optional — leave blank for Auto)"))
        val savedSig = prefs.getString("signaling_url", "")?.trim() ?: ""
        val displayCustomSig = if (savedSig.contains(".trycloudflare.com", ignoreCase = true)) "" else savedSig
        val sigEdit = cleanInput("Auto (Zero-Config Parsec Mode)", displayCustomSig)
        netCard.addView(sigEdit)
        if (resolvedSignalingUrl.isNotEmpty()) {
            netCard.addView(TextView(this).apply {
                text = "Active WAN Signaling: $resolvedSignalingUrl"
                textSize = 11f
                setTextColor(Color.parseColor("#38BDF8"))
                setPadding(0, 0, 0, dp(8))
            })
        }

        val saveBtn = Button(this).apply {
            text = "Save Settings"
            isAllCaps = false
            setTextColor(Color.WHITE)
            background = roundedBg("#2563EB", "#3B82F6", 8)
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                dp(44)
            ).apply { topMargin = dp(8) }
            setOnClickListener {
                prefs.edit()
                    .putString("manual_ip", ipEdit.text.toString().trim())
                    .putString("signaling_url", sigEdit.text.toString().trim())
                    .apply()
                Toast.makeText(this@MainActivity, "Settings saved!", Toast.LENGTH_SHORT).show()
                activeTab = 0
                renderCurrentScreen()
            }
        }
        netCard.addView(saveBtn)
        col.addView(netCard)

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
        updateCard.addView(fieldLabel("App Version & In-App Auto-Update"))
        val verStatus = TextView(this).apply {
            text = availableUpdate?.let {
                "Versi sekarang: v${BuildConfig.VERSION_NAME} · Tersedia v${it.versionName}!"
            } ?: "Versi sekarang: v${BuildConfig.VERSION_NAME} (build ${BuildConfig.VERSION_CODE})"
            textSize = 13f
            setTextColor(Color.parseColor("#CBD5E1"))
            setPadding(0, 0, 0, dp(10))
        }
        updateStatusLabel = verStatus
        updateCard.addView(verStatus)

        val checkUpdBtn = Button(this).apply {
            text = availableUpdate?.let { "Update ke v${it.versionName}" } ?: "Check for Updates"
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
                                verStatus.text = "Update baru ditemukan: v${info.versionName} (build ${info.versionCode})!"
                                text = "Update ke v${info.versionName}"
                                Toast.makeText(this@MainActivity, "Rustsec v${info.versionName} siap diupdate!", Toast.LENGTH_SHORT).show()
                            } else if (err != null) {
                                verStatus.text = "Gagal cek update: $err"
                                text = "Check for Updates"
                            } else {
                                verStatus.text = "Sudah versi paling baru (v${BuildConfig.VERSION_NAME}, build ${BuildConfig.VERSION_CODE})."
                                text = "Check for Updates"
                                Toast.makeText(this@MainActivity, "Rustsec sudah versi terbaru!", Toast.LENGTH_SHORT).show()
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
        logCard.addView(fieldLabel("Activity & Error Logs (Auto-Captured)"))

        val actionRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT
            ).apply { bottomMargin = dp(10) }
        }

        val probeBtn = smallActionBtn("Test STUN/NAT", "#0F766E") {
            AppLog.info("Running STUN / NAT probe from this phone...")
            Thread {
                val raw = try {
                    RustsecNative.nativeProbeNetwork()
                } catch (e: Throwable) {
                    """{"nat_type":"Error","verdict":"${e.message}"}"""
                }
                try {
                    val j = JSONObject(raw)
                    AppLog.info("Phone LAN IP : ${j.optString("lan_ip", "-")}")
                    AppLog.info("Public STUN  : ${j.optString("public_addr", "Unreachable")} (RTT ${j.optDouble("stun_rtt_ms", 0.0).toInt()} ms)")
                    AppLog.info("NAT Type     : ${j.optString("nat_type", "Unknown")}")
                    AppLog.info("Verdict      : ${j.optString("verdict", "-")}")
                } catch (_: Throwable) {
                    AppLog.info("Probe raw: $raw")
                }
            }.start()
        }

        val copyBtn = smallActionBtn("Copy Logs", "#2563EB") {
            val cm = getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
            cm?.setPrimaryClip(ClipData.newPlainText("Rustsec Logs", AppLog.exportText()))
            Toast.makeText(this, "Logs copied to clipboard!", Toast.LENGTH_SHORT).show()
        }

        val clearBtn = smallActionBtn("Clear", "#475569") {
            AppLog.clear()
            AppLog.info("Logs cleared.")
        }

        actionRow.addView(probeBtn)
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
        if (entries.isEmpty()) {
            tv.text = "No activity logged yet."
            return
        }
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

    private fun isAndroidVpnActive(): Boolean {
        return try {
            val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager ?: return false
            val net = cm.activeNetwork ?: return false
            val caps = cm.getNetworkCapabilities(net) ?: return false
            caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN)
        } catch (_: Exception) {
            false
        }
    }

    private fun modeLabel(mode: Int): String = when (mode) {
        0 -> "Work 4:4:4"
        2 -> "Game WAN 4G/5G"
        else -> "Game LAN 120Hz"
    }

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
