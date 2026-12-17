package com.rustsec.client

import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Path
import android.view.View

/**
 * Clean, normal-sized Windows-style cursor overlay for Chrome Remote Desktop Trackpad mode.
 * Zero distracting click ripples or glow effects — just a sharp, unobtrusive pointer arrow.
 */
class CursorOverlayView(context: Context) : View(context) {

    private var cursorX: Float = 0f
    private var cursorY: Float = 0f
    private var cursorVisible: Boolean = true

    private val density = resources.displayMetrics.density
    private val arrowPath = Path()

    private val fillPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.FILL
        color = Color.WHITE
    }

    private val strokePaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.STROKE
        color = Color.BLACK
        strokeWidth = 1.25f * density
        strokeJoin = Paint.Join.ROUND
    }

    init {
        isClickable = false
        isFocusable = false
    }

    fun updateCursor(screenX: Float, screenY: Float, visible: Boolean) {
        cursorX = screenX
        cursorY = screenY
        cursorVisible = visible
        invalidate()
    }

    override fun onDraw(canvas: Canvas) {
        super.onDraw(canvas)
        if (!cursorVisible) return

        // Crisp standard desktop arrow (~13dp tall), hotspot anchored exactly at tip (cursorX, cursorY)
        val s = 0.62f * density
        arrowPath.reset()
        arrowPath.moveTo(cursorX, cursorY)
        arrowPath.lineTo(cursorX, cursorY + 20f * s)
        arrowPath.lineTo(cursorX + 4.8f * s, cursorY + 15.6f * s)
        arrowPath.lineTo(cursorX + 8.4f * s, cursorY + 22.8f * s)
        arrowPath.lineTo(cursorX + 11.2f * s, cursorY + 21.4f * s)
        arrowPath.lineTo(cursorX + 7.6f * s, cursorY + 14.2f * s)
        arrowPath.lineTo(cursorX + 14.2f * s, cursorY + 14.2f * s)
        arrowPath.close()

        canvas.drawPath(arrowPath, strokePaint)
        canvas.drawPath(arrowPath, fillPaint)
    }
}
