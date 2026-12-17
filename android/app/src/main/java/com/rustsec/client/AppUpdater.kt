package com.rustsec.client

import android.app.Activity
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.Settings
import android.widget.Toast
import androidx.core.content.FileProvider
import org.json.JSONObject
import java.io.File
import java.io.FileOutputStream
import java.net.HttpURLConnection
import java.net.URL

data class AppUpdateInfo(
    val versionCode: Int,
    val versionName: String,
    val apkUrl: String,
    val notes: String
)

/**
 * 1-Tap In-App OTA Updater for Rustsec Android:
 * - Checks `version.json` on GitHub Release `android-latest`
 * - Downloads the consistently-signed Release APK with live progress %
 * - Launches Android's native in-place Package Installer via FileProvider (ZERO uninstall, preserves login & settings!)
 */
object AppUpdater {
    private const val VERSION_JSON_URL =
        "https://github.com/rickzasyam/Rustsec/releases/download/android-latest/version.json"
    private const val DEFAULT_APK_URL =
        "https://github.com/rickzasyam/Rustsec/releases/download/android-latest/rustsec-android.apk"
    private const val SIGNAL_JSON_URL =
        "https://github.com/rickzasyam/Rustsec/releases/download/windows-latest/signal.json"

    /**
     * Zero-config Parsec-style WAN Signaling bootstrap:
     * Fetches the active Rustsec signaling server URL automatically so users never need
     * to manually paste a `wss://...` URL on their phone.
     */
    fun fetchAutoSignalingUrl(): String? {
        return try {
            val url = "$SIGNAL_JSON_URL?t=${System.currentTimeMillis()}"
            val conn = openWithRedirects(url, connectTimeoutMs = 6_000, readTimeoutMs = 8_000)
            val code = conn.responseCode
            if (code !in 200..299) {
                conn.disconnect()
                return null
            }
            val body = conn.inputStream.bufferedReader().use { it.readText() }.removePrefix("\uFEFF")
            conn.disconnect()
            val j = JSONObject(body)
            val sig = j.optString("signalingUrl", "").trim()
            if (sig.startsWith("ws://") || sig.startsWith("wss://")) sig else null
        } catch (e: Exception) {
            AppLog.warn("Auto signaling lookup failed: ${e.message}")
            null
        }
    }

    private fun openWithRedirects(initialUrl: String, connectTimeoutMs: Int = 8_000, readTimeoutMs: Int = 15_000): HttpURLConnection {
        var current = initialUrl
        for (hop in 0 until 6) {
            val conn = (URL(current).openConnection() as HttpURLConnection).apply {
                instanceFollowRedirects = false
                connectTimeout = connectTimeoutMs
                readTimeout = readTimeoutMs
                setRequestProperty("User-Agent", "Rustsec-Android/${BuildConfig.VERSION_NAME}")
                setRequestProperty("Cache-Control", "no-cache")
            }
            val code = conn.responseCode
            if (code == HttpURLConnection.HTTP_MOVED_PERM ||
                code == HttpURLConnection.HTTP_MOVED_TEMP ||
                code == HttpURLConnection.HTTP_SEE_OTHER ||
                code == 307 || code == 308
            ) {
                val loc = conn.getHeaderField("Location")
                conn.disconnect()
                if (loc.isNullOrBlank()) throw IllegalStateException("Redirect without Location header")
                current = URL(URL(current), loc).toString()
                continue
            }
            return conn
        }
        throw IllegalStateException("Too many redirects")
    }

    fun checkForUpdate(
        onResult: (update: AppUpdateInfo?, error: String?) -> Unit
    ) {
        Thread {
            try {
                val url = "$VERSION_JSON_URL?t=${System.currentTimeMillis()}"
                val conn = openWithRedirects(url)
                val code = conn.responseCode
                if (code !in 200..299) {
                    conn.disconnect()
                    onResult(null, "HTTP $code")
                    return@Thread
                }
                val body = conn.inputStream.bufferedReader().use { it.readText() }.removePrefix("\uFEFF")
                conn.disconnect()

                val j = JSONObject(body)
                val remoteCode = j.optInt("versionCode", 0)
                val remoteName = j.optString("versionName", "")
                val apkUrl = j.optString("apkUrl", DEFAULT_APK_URL).ifBlank { DEFAULT_APK_URL }
                val notes = j.optString("notes", "")

                if (remoteCode > BuildConfig.VERSION_CODE && remoteName.isNotEmpty()) {
                    val info = AppUpdateInfo(remoteCode, remoteName, apkUrl, notes)
                    AppLog.info("Update available: v$remoteName (build $remoteCode > current ${BuildConfig.VERSION_CODE})")
                    onResult(info, null)
                } else {
                    onResult(null, null)
                }
            } catch (e: Exception) {
                onResult(null, e.message ?: "Update check failed")
            }
        }.start()
    }

    fun downloadAndInstall(
        activity: Activity,
        info: AppUpdateInfo,
        onProgress: (percent: Int, statusText: String) -> Unit,
        onDone: (error: String?) -> Unit
    ) {
        // Android 8+ requires one-time "Install unknown apps" permission for in-app OTA updates
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O &&
            !activity.packageManager.canRequestPackageInstalls()
        ) {
            Toast.makeText(
                activity,
                "Aktifkan izin 'Install unknown apps' untuk Rustsec sekali saja, lalu tap Update lagi!",
                Toast.LENGTH_LONG
            ).show()
            try {
                val permIntent = Intent(
                    Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                    Uri.parse("package:${activity.packageName}")
                )
                activity.startActivity(permIntent)
            } catch (_: Exception) {
            }
            onDone("Permission required")
            return
        }

        AppLog.info("Downloading Rustsec v${info.versionName} APK in-app...")
        Thread {
            try {
                val updatesDir = File(activity.cacheDir, "updates").apply { mkdirs() }
                val outFile = File(updatesDir, "rustsec-update.apk")
                if (outFile.exists()) outFile.delete()

                val conn = openWithRedirects(info.apkUrl, connectTimeoutMs = 10_000, readTimeoutMs = 30_000)
                val code = conn.responseCode
                if (code !in 200..299) {
                    conn.disconnect()
                    throw IllegalStateException("Download failed (HTTP $code)")
                }

                val totalBytes = conn.contentLengthLong
                var downloaded = 0L
                val buf = ByteArray(16 * 1024)
                var lastPct = -1

                conn.inputStream.use { input ->
                    FileOutputStream(outFile).use { output ->
                        while (true) {
                            val n = input.read(buf)
                            if (n <= 0) break
                            output.write(buf, 0, n)
                            downloaded += n
                            val pct = if (totalBytes > 0) ((downloaded * 100L) / totalBytes).toInt().coerceIn(0, 100) else 0
                            if (pct != lastPct) {
                                lastPct = pct
                                val mb = downloaded / (1024f * 1024f)
                                val totalMb = if (totalBytes > 0) totalBytes / (1024f * 1024f) else 0f
                                val text = if (totalMb > 0f) {
                                    "Downloading v${info.versionName}... $pct% (${"%.1f".format(mb)}/${"%.1f".format(totalMb)} MB)"
                                } else {
                                    "Downloading v${info.versionName}... ${"%.1f".format(mb)} MB"
                                }
                                activity.runOnUiThread { onProgress(pct, text) }
                            }
                        }
                    }
                }
                conn.disconnect()

                AppLog.info("Download complete (${outFile.length() / 1024} KB) — opening Android installer...")
                activity.runOnUiThread {
                    try {
                        val uri = FileProvider.getUriForFile(
                            activity,
                            "${activity.packageName}.fileprovider",
                            outFile
                        )
                        val installIntent = Intent(Intent.ACTION_VIEW).apply {
                            setDataAndType(uri, "application/vnd.android.package-archive")
                            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                        }
                        activity.startActivity(installIntent)
                        onDone(null)
                    } catch (e: Exception) {
                        AppLog.err("Installer launch error: ${e.message}")
                        onDone(e.message ?: "Failed to launch installer")
                    }
                }
            } catch (e: Exception) {
                AppLog.err("OTA download error: ${e.message}")
                activity.runOnUiThread { onDone(e.message ?: "Download failed") }
            }
        }.start()
    }
}
