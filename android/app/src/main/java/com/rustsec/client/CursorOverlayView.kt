package com.rustsec.client

import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Path
import android.view.View

/**
 * Ultra-clean minimalist modern desktop cursor overlay (matte dark fill + crisp thin white outline).
 * Compact ~10dp silhouette with zero distracting click ripples or animations.
 */
class CursorOverlayView(context: Context) : View(context) {

    private var cursorX: Float = 0f
    private var cursorY: Float = 0f
    private var cursorVisible: Boolean = true

    private val density = resources.displayMetrics.density
    private val arrowPath = Path()

    private val fillPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.FILL
        color = Color.parseColor("#111318")
    }

    private val strokePaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.STROKE
        color = Color.WHITE
        strokeWidth = 1.1f * density
        strokeJoin = Paint.Join.ROUND
        strokeCap = Paint.Cap.ROUND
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

        // Sleek minimalist modern pointer (~10dp tall, compact geometric triangle-arrow)
        val s = 0.50f * density
        arrowPath.reset()
        arrowPath.moveTo(cursorX, cursorY)
        arrowPath.lineTo(cursorX, cursorY + 19.0f * s)
        arrowPath.lineTo(cursorX + 4.8f * s, cursorY + 14.8f * s)
        arrowPath.lineTo(cursorX + 11.8f * s, cursorY + 14.8f * s)
        arrowPath.close()

        canvas.drawPath(arrowPath, strokePaint)
        canvas.drawPath(arrowPath, fillPaint)
    }
}
