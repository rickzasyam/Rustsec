package com.rustsec.client

import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Path
import android.view.View

/**
 * Crisp Chrome Remote Desktop-style Virtual Pointer Cursor Overlay for Trackpad (Work) mode.
 * - Zero latency local rendering directly over the zoomed video surface
 * - Shows a subtle cyan grab halo during drag-and-drop and a brief click ripple on tap!
 */
class CursorOverlayView(context: Context) : View(context) {

    private var cursorX: Float = 0f
    private var cursorY: Float = 0f
    private var cursorVisible: Boolean = true
    private var isDragging: Boolean = false
    private var clickRippleAlpha: Int = 0
    private var clickRippleRadius: Float = 0f

    private val density = resources.displayMetrics.density
    private val arrowPath = Path()

    private val fillPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.FILL
        color = Color.WHITE
    }

    private val strokePaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.STROKE
        color = Color.parseColor("#0B1120")
        strokeWidth = 2.0f * density
        strokeJoin = Paint.Join.ROUND
    }

    private val dragHaloPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.STROKE
        color = Color.argb(210, 56, 189, 248)
        strokeWidth = 2.5f * density
    }

    private val ripplePaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.STROKE
        strokeWidth = 2.2f * density
    }

    init {
        isClickable = false
        isFocusable = false
    }

    fun updateCursor(screenX: Float, screenY: Float, visible: Boolean, dragging: Boolean) {
        cursorX = screenX
        cursorY = screenY
        cursorVisible = visible
        isDragging = dragging
        invalidate()
    }

    fun triggerClickRipple(isRightClick: Boolean = false) {
        ripplePaint.color = if (isRightClick) Color.parseColor("#F59E0B") else Color.parseColor("#38BDF8")
        clickRippleAlpha = 220
        clickRippleRadius = 4f * density
        postInvalidateOnAnimation()
    }

    override fun onDraw(canvas: Canvas) {
        super.onDraw(canvas)
        if (!cursorVisible) return

        if (clickRippleAlpha > 0) {
            ripplePaint.alpha = clickRippleAlpha
            canvas.drawCircle(cursorX, cursorY, clickRippleRadius, ripplePaint)
            clickRippleRadius += 2.6f * density
            clickRippleAlpha = (clickRippleAlpha - 24).coerceAtLeast(0)
            if (clickRippleAlpha > 0) {
                postInvalidateOnAnimation()
            }
        }

        if (isDragging) {
            canvas.drawCircle(cursorX, cursorY, 10f * density, dragHaloPaint)
        }

        // Crisp classic desktop pointer arrow anchored at exact hotspot (cursorX, cursorY)
        val s = 1.0f * density
        arrowPath.reset()
        arrowPath.moveTo(cursorX, cursorY)
        arrowPath.lineTo(cursorX, cursorY + 21f * s)
        arrowPath.lineTo(cursorX + 5.2f * s, cursorY + 16.2f * s)
        arrowPath.lineTo(cursorX + 9.2f * s, cursorY + 24f * s)
        arrowPath.lineTo(cursorX + 12.2f * s, cursorY + 22.4f * s)
        arrowPath.lineTo(cursorX + 8.3f * s, cursorY + 14.8f * s)
        arrowPath.lineTo(cursorX + 15.2f * s, cursorY + 14.8f * s)
        arrowPath.close()

        canvas.drawPath(arrowPath, strokePaint)
        canvas.drawPath(arrowPath, fillPaint)
    }
}
