package com.rustsec.client

import android.content.Intent
import android.graphics.Color
import android.graphics.drawable.GradientDrawable
import android.os.Bundle
import android.text.InputType
import android.view.Gravity
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.RadioButton
import android.widget.RadioGroup
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import androidx.appcompat.app.AppCompatActivity
import org.json.JSONArray

class MainActivity : AppCompatActivity() {

    private lateinit var directAddrEdit: EditText
    private lateinit var secretEdit: EditText
    private lateinit var signalingEdit: EditText
    private lateinit var statusText: TextView
    private lateinit var hostListContainer: LinearLayout
    private lateinit var modeGroup: RadioGroup

    private val prefs by lazy { getSharedPreferences("rustsec_prefs", MODE_PRIVATE) }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        val root = ScrollView(this).apply {
            setBackgroundColor(Color.parseColor("#0B1120"))
        }

        val col = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(20), dp(24), dp(20), dp(32))
        }
        root.addView(col)

        // Header
        col.addView(TextView(this).apply {
            text = "RUSTSEC"
            textSize = 28f
            setTextColor(Color.parseColor("#60A5FA"))
            paint.isFakeBoldText = true
        })
        col.addView(TextView(this).apply {
            text = "Zero-VPN Remote Gaming & Desktop · 120Hz · EasySMX M15 + Chrome-RD Zoom"
            textSize = 13f
            setTextColor(Color.parseColor("#94A3B8"))
            setPadding(0, dp(2), 0, dp(16))
        })

        // Profile selector
        col.addView(sectionLabel("Streaming Profile"))
        modeGroup = RadioGroup(this).apply {
            orientation = RadioGroup.HORIZONTAL
            setPadding(0, dp(4), 0, dp(12))
        }
        val rbGameLan = radioChip("Game LAN 120Hz", 1, true)
        val rbGameWan = radioChip("Game WAN 4G/5G", 2, false)
        val rbWork = radioChip("Work 4:4:4", 0, false)
        modeGroup.addView(rbGameLan)
        modeGroup.addView(rbGameWan)
        modeGroup.addView(rbWork)
        col.addView(modeGroup)

        // Direct LAN / IP Quick Connect Card
        val quickCard = cardBox()
        quickCard.addView(sectionLabel("Direct Connect (LAN / IP:Port)"))
        directAddrEdit = styledInput(
            hint = "192.168.2.200:47960",
            initial = prefs.getString("direct_addr", "192.168.2.200:47960") ?: "192.168.2.200:47960"
        )
        quickCard.addView(directAddrEdit)

        secretEdit = styledInput(
            hint = "Account / Pair Secret",
            initial = prefs.getString("secret", "rustsec-dev-token") ?: "rustsec-dev-token",
            password = true
        )
        quickCard.addView(secretEdit)

        quickCard.addView(actionButton("Connect Direct", "#2563EB") {
            val addr = directAddrEdit.text.toString().trim()
            val sec = secretEdit.text.toString()
            if (addr.isEmpty() || !addr.contains(":")) {
                Toast.makeText(this, "Enter IP:Port (e.g. 192.168.2.200:47960)", Toast.LENGTH_SHORT).show()
                return@actionButton
            }
            savePrefs()
            launchDirectStream(addr, sec)
        })
        col.addView(quickCard)

        // Optional WAN Signaling Card
        val wanCard = cardBox()
        wanCard.addView(sectionLabel("Zero-VPN WAN Signaling Server (Optional)"))
        signalingEdit = styledInput(
            hint = "ws://your-jakarta-vps:8443",
            initial = prefs.getString("signaling_url", "") ?: ""
        )
        wanCard.addView(signalingEdit)

        wanCard.addView(actionButton("Scan LAN & WAN Computers", "#0F766E") {
            savePrefs()
            scanHosts()
        })
        col.addView(wanCard)

        // Status + Discovered Computers List
        statusText = TextView(this).apply {
            text = "Scanning home Wi-Fi for Rustsec Hosts..."
            textSize = 13f
            setTextColor(Color.parseColor("#CBD5E1"))
            setPadding(0, dp(12), 0, dp(8))
        }
        col.addView(statusText)

        hostListContainer = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
        }
        col.addView(hostListContainer)

        setContentView(root)
        scanHosts()
    }

    private fun selectedModeInt(): Int {
        return when (modeGroup.checkedRadioButtonId) {
            0 -> 0
            2 -> 2
            else -> 1
        }
    }

    private fun savePrefs() {
        prefs.edit()
            .putString("direct_addr", directAddrEdit.text.toString().trim())
            .putString("secret", secretEdit.text.toString())
            .putString("signaling_url", signalingEdit.text.toString().trim())
            .apply()
    }

    private fun scanHosts() {
        statusText.text = "Scanning LAN (<1ms) & WAN..."
        hostListContainer.removeAllViews()
        val sigUrl = signalingEdit.text.toString().trim()
        val token = secretEdit.text.toString()

        Thread {
            val lanJson = try {
                RustsecNative.nativeDiscoverLanHosts(1600)
            } catch (_: Throwable) {
                "[]"
            }
            val wanJson = if (sigUrl.isNotEmpty()) {
                try {
                    RustsecNative.nativeFetchWanHosts(sigUrl, token)
                } catch (_: Throwable) {
                    "[]"
                }
            } else {
                "[]"
            }

            runOnUiThread {
                hostListContainer.removeAllViews()
                var total = 0

                val lanArr = JSONArray(lanJson)
                for (i in 0 until lanArr.length()) {
                    val obj = lanArr.getJSONObject(i)
                    val name = obj.optString("display_name", "Rustsec PC")
                    val addr = obj.optString("addr", "")
                    val gpu = obj.optString("gpu_name", "GPU")
                    total++
                    addHostCard(
                        title = "$name  [LAN <1ms]",
                        subtitle = "$addr · $gpu · HEVC 10-bit",
                        buttonLabel = "Connect LAN",
                        accentHex = "#16A34A"
                    ) {
                        savePrefs()
                        directAddrEdit.setText(addr)
                        launchDirectStream(addr, secretEdit.text.toString())
                    }
                }

                val wanArr = JSONArray(wanJson)
                for (i in 0 until wanArr.length()) {
                    val obj = wanArr.getJSONObject(i)
                    val name = obj.optString("display_name", "Remote PC")
                    val peerId = obj.optString("peer_id", "")
                    val nat = obj.optString("nat_type", "Unknown")
                    val caps = obj.optJSONObject("capabilities")
                    val gpu = caps?.optString("gpu_name", "GPU") ?: "GPU"
                    total++
                    addHostCard(
                        title = "$name  [WAN Zero-VPN P2P]",
                        subtitle = "$gpu · NAT: $nat",
                        buttonLabel = "Connect WAN",
                        accentHex = "#2563EB"
                    ) {
                        savePrefs()
                        launchWanStream(sigUrl, peerId, secretEdit.text.toString())
                    }
                }

                val padStatus = if (GamepadHandler.hasConnectedGamepad()) {
                    " · EasySMX/Gamepad READY!"
                } else {
                    ""
                }
                statusText.text = if (total == 0) {
                    "No auto-discovered hosts yet$padStatus. Start Host in rustsec.exe on your PC or use Direct Connect above."
                } else {
                    "Found $total host(s)$padStatus"
                }
            }
        }.start()
    }

    private fun addHostCard(
        title: String,
        subtitle: String,
        buttonLabel: String,
        accentHex: String,
        onClick: () -> Unit
    ) {
        val card = cardBox()
        card.addView(TextView(this).apply {
            text = title
            textSize = 16f
            setTextColor(Color.WHITE)
            paint.isFakeBoldText = true
        })
        card.addView(TextView(this).apply {
            text = subtitle
            textSize = 12f
            setTextColor(Color.parseColor("#94A3B8"))
            setPadding(0, dp(2), 0, dp(8))
        })
        card.addView(actionButton(buttonLabel, accentHex, onClick))
        hostListContainer.addView(card)
    }

    private fun launchDirectStream(addr: String, secret: String) {
        val intent = Intent(this, StreamActivity::class.java).apply {
            putExtra("connect_type", "direct")
            putExtra("host_addr", addr)
            putExtra("secret", secret)
            putExtra("mode", selectedModeInt())
        }
        startActivity(intent)
    }

    private fun launchWanStream(sigUrl: String, hostId: String, secret: String) {
        val intent = Intent(this, StreamActivity::class.java).apply {
            putExtra("connect_type", "wan")
            putExtra("signaling_url", sigUrl)
            putExtra("host_id", hostId)
            putExtra("secret", secret)
            putExtra("mode", selectedModeInt())
        }
        startActivity(intent)
    }

    private fun sectionLabel(label: String): TextView = TextView(this).apply {
        text = label
        textSize = 14f
        setTextColor(Color.parseColor("#E2E8F0"))
        paint.isFakeBoldText = true
        setPadding(0, dp(4), 0, dp(6))
    }

    private fun cardBox(): LinearLayout = LinearLayout(this).apply {
        orientation = LinearLayout.VERTICAL
        setPadding(dp(14), dp(14), dp(14), dp(14))
        background = GradientDrawable().apply {
            setColor(Color.parseColor("#111C33"))
            cornerRadius = dp(12).toFloat()
            setStroke(dp(1), Color.parseColor("#1E293B"))
        }
        layoutParams = LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT,
            LinearLayout.LayoutParams.WRAP_CONTENT
        ).apply {
            bottomMargin = dp(12)
        }
    }

    private fun styledInput(hint: String, initial: String, password: Boolean = false): EditText =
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
            background = GradientDrawable().apply {
                setColor(Color.parseColor("#0B1120"))
                cornerRadius = dp(8).toFloat()
                setStroke(dp(1), Color.parseColor("#334155"))
            }
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT
            ).apply {
                bottomMargin = dp(8)
            }
        }

    private fun actionButton(label: String, colorHex: String, onClick: () -> Unit): Button =
        Button(this).apply {
            text = label
            setTextColor(Color.WHITE)
            isAllCaps = false
            textSize = 14f
            background = GradientDrawable().apply {
                setColor(Color.parseColor(colorHex))
                cornerRadius = dp(8).toFloat()
            }
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT
            )
            setOnClickListener { onClick() }
        }

    private fun radioChip(label: String, modeId: Int, checked: Boolean): RadioButton =
        RadioButton(this).apply {
            id = modeId
            text = label
            isChecked = checked
            setTextColor(Color.parseColor("#E2E8F0"))
            textSize = 12f
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(4), 0, dp(10), 0)
        }

    private fun dp(v: Int): Int = (v * resources.displayMetrics.density).toInt()
}
