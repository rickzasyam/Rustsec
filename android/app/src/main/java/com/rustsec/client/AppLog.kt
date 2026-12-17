package com.rustsec.client

import android.util.Log
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

data class LogEntry(
    val time: String,
    val level: String,
    val message: String
)

/**
 * Thread-safe in-app Activity & Error Log ring buffer.
 * Captures Rust JNI P2P/STUN/Signaling logs, MediaCodec decoder events, and UI errors
 * so users can inspect, screenshot, or copy exact diagnostics straight from Settings.
 */
object AppLog {
    private const val MAX_ENTRIES = 250
    private val entries = ArrayDeque<LogEntry>(MAX_ENTRIES)
    private val timeFmt = SimpleDateFormat("HH:mm:ss", Locale.US)

    @Volatile
    var onUpdated: (() -> Unit)? = null

    fun info(msg: String) = append("INFO", msg)
    fun warn(msg: String) = append("WARN", msg)
    fun err(msg: String) = append("ERR", msg)

    fun append(level: String, msg: String) {
        val normLevel = level.uppercase(Locale.US)
        when (normLevel) {
            "ERR", "ERROR" -> Log.e("Rustsec", msg)
            "WARN" -> Log.w("Rustsec", msg)
            else -> Log.i("Rustsec", msg)
        }
        val ts = synchronized(timeFmt) { timeFmt.format(Date()) }
        synchronized(entries) {
            if (entries.size >= MAX_ENTRIES) {
                entries.removeFirst()
            }
            entries.addLast(LogEntry(ts, normLevel, msg))
        }
        onUpdated?.invoke()
    }

    fun snapshot(): List<LogEntry> = synchronized(entries) { entries.toList() }

    fun exportText(): String = snapshot().joinToString("\n") {
        "[${it.time}] [${it.level}] ${it.message}"
    }

    fun clear() {
        synchronized(entries) { entries.clear() }
        onUpdated?.invoke()
    }
}
