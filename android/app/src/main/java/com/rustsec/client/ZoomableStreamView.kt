package com.rustsec.client

import android.content.Context
import android.graphics.Matrix
import android.view.GestureDetector
import android.view.MotionEvent
import android.view.ScaleGestureDetector
import android.view.TextureView
import kotlin.math.abs
import kotlin.math.roundToInt

enum class TouchControlMode {
    /** Chrome Remote Desktop Direct Touch: pinch-to-zoom 1x-5x, 2-finger pan, tap exact zoomed pixel! */
    TOUCH_DIRECT,
    /** Chrome Remote Desktop Trackpad: slide 1 finger to glide cursor, tap=LMB, 2-finger tap=RMB, pinch=zoom */
    TRACKPAD,
    /** Auto-activated with EasySMX M15: 1.0x fullscreen locked, ignores accidental palm touches */
    GAME_LOCKED
}

/**
 * Custom GPU-accelerated TextureView combining:
 * - Google Chrome Remote Desktop-style smooth Pinch-to-Zoom (1.0x - 5.0x) & 2-Finger Pan
 * - Exact inverse-matrix coordinate projection so taps hit the exact zoomed Windows pixel
 * - Trackpad cursor mode + 2-finger scroll
 * - Auto-lock Game Mode when EasySMX M15 is active
 */
class ZoomableStreamView(
    context: Context,
    private val onMouseEvent: (absolute: Boolean, x: Int, y: Int, buttons: Int, wheelDelta: Int) -> Unit,
    private val onZoomChanged: (scale: Float) -> Unit
) : TextureView(context) {

    var controlMode: TouchControlMode = TouchControlMode.TOUCH_DIRECT
        set(value) {
            field = value
            if (value == TouchControlMode.GAME_LOCKED) {
                resetZoom()
            }
        }

    private var videoWidth = 1920
    private var videoHeight = 1080
    private var zoomScale = 1.0f
    private var panX = 0f
    private var panY = 0f

    // Trackpad virtual cursor in 0..65535 normalized desktop coordinates
    private var cursorNormX = 32768f
    private var cursorNormY = 32768f

    private var lastTouchX = 0f
    private var lastTouchY = 0f
    private var lastMidX = 0f
    private var lastMidY = 0f
    private var isDraggingDirect = false
    private var isTwoFingerGesture = false
    private var twoFingerStartTime = 0L
    private var twoFingerMoved = 0f

    private val displayMatrix = Matrix()
    private val inverseMatrix = Matrix()

    private val scaleDetector = ScaleGestureDetector(
        context,
        object : ScaleGestureDetector.SimpleOnScaleGestureListener() {
            override fun onScale(detector: ScaleGestureDetector): Boolean {
                if (controlMode == TouchControlMode.GAME_LOCKED) return false
                val oldScale = zoomScale
                zoomScale = (zoomScale * detector.scaleFactor).coerceIn(1.0f, 5.0f)
                val factor = zoomScale / oldScale
                // Zoom smoothly around the pinch focal point
                val fx = detector.focusX
                val fy = detector.focusY
                panX = fx - (fx - panX) * factor
                panY = fy - (fy - panY) * factor
                clampPanAndApply()
                onZoomChanged(zoomScale)
                return true
            }
        }
    )

    private val gestureDetector = GestureDetector(
        context,
        object : GestureDetector.SimpleOnGestureListener() {
            override fun onSingleTapConfirmed(e: MotionEvent): Boolean {
                if (controlMode == TouchControlMode.GAME_LOCKED) return false
                if (controlMode == TouchControlMode.TRACKPAD) {
                    val nx = cursorNormX.roundToInt().coerceIn(0, 65535)
                    val ny = cursorNormY.roundToInt().coerceIn(0, 65535)
                    onMouseEvent(true, nx, ny, 0x01, 0)
                    postDelayed({ onMouseEvent(true, nx, ny, 0x00, 0) }, 25)
                } else {
                    val (nx, ny) = mapViewPointToDesktop(e.x, e.y)
                    onMouseEvent(true, nx, ny, 0x01, 0)
                    postDelayed({ onMouseEvent(true, nx, ny, 0x00, 0) }, 25)
                }
                return true
            }

            override fun onLongPress(e: MotionEvent) {
                if (controlMode == TouchControlMode.GAME_LOCKED) return
                val (nx, ny) = if (controlMode == TouchControlMode.TRACKPAD) {
                    cursorNormX.roundToInt().coerceIn(0, 65535) to cursorNormY.roundToInt().coerceIn(0, 65535)
                } else {
                    mapViewPointToDesktop(e.x, e.y)
                }
                // Long press = Right Click (Chrome Remote Desktop convenience!)
                onMouseEvent(true, nx, ny, 0x02, 0)
                postDelayed({ onMouseEvent(true, nx, ny, 0x00, 0) }, 40)
            }
        }
    )

    fun setVideoSize(w: Int, h: Int) {
        if (w > 0 && h > 0 && (w != videoWidth || h != videoHeight)) {
            videoWidth = w
            videoHeight = h
            post { clampPanAndApply() }
        }
    }

    fun resetZoom() {
        zoomScale = 1.0f
        panX = 0f
        panY = 0f
        post {
            clampPanAndApply()
            onZoomChanged(1.0f)
        }
    }

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        super.onSizeChanged(w, h, oldw, oldh)
        clampPanAndApply()
    }

    private fun clampPanAndApply() {
        val vw = width.toFloat()
        val vh = height.toFloat()
        if (vw <= 0f || vh <= 0f) return

        // Base fit-center scale so 16:9 desktop displays cleanly on 20:9 Xiaomi 11T without stretching
        val videoAspect = videoWidth.toFloat() / videoHeight.toFloat()
        val viewAspect = vw / vh
        val baseScaleX: Float
        val baseScaleY: Float
        if (videoAspect > viewAspect) {
            baseScaleX = 1.0f
            baseScaleY = viewAspect / videoAspect
        } else {
            baseScaleX = videoAspect / viewAspect
            baseScaleY = 1.0f
        }

        val scaledW = vw * baseScaleX * zoomScale
        val scaledH = vh * baseScaleY * zoomScale

        val minPanX = if (scaledW > vw) vw - scaledW else (vw - scaledW) * 0.5f
        val maxPanX = if (scaledW > vw) 0f else (vw - scaledW) * 0.5f
        val minPanY = if (scaledH > vh) vh - scaledH else (vh - scaledH) * 0.5f
        val maxPanY = if (scaledH > vh) 0f else (vh - scaledH) * 0.5f

        panX = panX.coerceIn(minPanX, maxPanX)
        panY = panY.coerceIn(minPanY, maxPanY)

        displayMatrix.reset()
        displayMatrix.postScale(baseScaleX * zoomScale, baseScaleY * zoomScale)
        displayMatrix.postTranslate(panX, panY)
        displayMatrix.invert(inverseMatrix)

        setTransform(displayMatrix)
        invalidate()
    }

    private fun mapViewPointToDesktop(vx: Float, vy: Float): Pair<Int, Int> {
        val pts = floatArrayOf(vx, vy)
        inverseMatrix.mapPoints(pts)
        val normX = ((pts[0] / width.coerceAtLeast(1)) * 65535f).roundToInt().coerceIn(0, 65535)
        val normY = ((pts[1] / height.coerceAtLeast(1)) * 65535f).roundToInt().coerceIn(0, 65535)
        cursorNormX = normX.toFloat()
        cursorNormY = normY.toFloat()
        return normX to normY
    }

    override fun onTouchEvent(event: MotionEvent): Boolean {
        if (controlMode == TouchControlMode.GAME_LOCKED) {
            return true
        }

        scaleDetector.onTouchEvent(event)
        gestureDetector.onTouchEvent(event)

        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                lastTouchX = event.x
                lastTouchY = event.y
                isDraggingDirect = false
                isTwoFingerGesture = false
            }

            MotionEvent.ACTION_POINTER_DOWN -> {
                if (event.pointerCount == 2) {
                    isTwoFingerGesture = true
                    twoFingerStartTime = System.currentTimeMillis()
                    twoFingerMoved = 0f
                    lastMidX = (event.getX(0) + event.getX(1)) * 0.5f
                    lastMidY = (event.getY(0) + event.getY(1)) * 0.5f
                    if (isDraggingDirect) {
                        isDraggingDirect = false
                        val (nx, ny) = mapViewPointToDesktop(lastTouchX, lastTouchY)
                        onMouseEvent(true, nx, ny, 0x00, 0)
                    }
                }
            }

            MotionEvent.ACTION_MOVE -> {
                if (event.pointerCount >= 2) {
                    val midX = (event.getX(0) + event.getX(1)) * 0.5f
                    val midY = (event.getY(0) + event.getY(1)) * 0.5f
                    val dx = midX - lastMidX
                    val dy = midY - lastMidY
                    twoFingerMoved += abs(dx) + abs(dy)
                    lastMidX = midX
                    lastMidY = midY

                    if (!scaleDetector.isInProgress) {
                        if (zoomScale > 1.02f) {
                            // 2-finger pan across zoomed desktop!
                            panX += dx
                            panY += dy
                            clampPanAndApply()
                        } else if (abs(dy) > 3f) {
                            // 2-finger scroll wheel when at 1.0x!
                            val wheel = (dy * 3.5f).roundToInt().coerceIn(-360, 360)
                            val nx = cursorNormX.roundToInt().coerceIn(0, 65535)
                            val ny = cursorNormY.roundToInt().coerceIn(0, 65535)
                            onMouseEvent(true, nx, ny, 0x00, wheel)
                        }
                    }
                } else if (!isTwoFingerGesture && event.pointerCount == 1) {
                    val dx = event.x - lastTouchX
                    val dy = event.y - lastTouchY
                    lastTouchX = event.x
                    lastTouchY = event.y

                    if (controlMode == TouchControlMode.TRACKPAD) {
                        // Chrome Remote Desktop smooth trackpad cursor motion
                        val sensX = (65535f / width.coerceAtLeast(1)) * 1.15f / zoomScale
                        val sensY = (65535f / height.coerceAtLeast(1)) * 1.15f / zoomScale
                        cursorNormX = (cursorNormX + dx * sensX).coerceIn(0f, 65535f)
                        cursorNormY = (cursorNormY + dy * sensY).coerceIn(0f, 65535f)
                        onMouseEvent(
                            true,
                            cursorNormX.roundToInt(),
                            cursorNormY.roundToInt(),
                            0x00,
                            0
                        )
                    } else if (abs(dx) + abs(dy) > 2f) {
                        // Direct Touch: 1-finger drag moves/drags on zoomed pixel
                        if (zoomScale > 1.02f && !isDraggingDirect) {
                            // Allow gentle 1-finger pan or direct cursor drag
                            isDraggingDirect = true
                        }
                        val (nx, ny) = mapViewPointToDesktop(event.x, event.y)
                        onMouseEvent(true, nx, ny, if (isDraggingDirect) 0x01 else 0x00, 0)
                    }
                }
            }

            MotionEvent.ACTION_POINTER_UP -> {
                // Quick 2-finger tap = Right Click!
                if (isTwoFingerGesture && event.pointerCount == 2 &&
                    System.currentTimeMillis() - twoFingerStartTime < 260 &&
                    twoFingerMoved < 30f
                ) {
                    val nx = cursorNormX.roundToInt().coerceIn(0, 65535)
                    val ny = cursorNormY.roundToInt().coerceIn(0, 65535)
                    onMouseEvent(true, nx, ny, 0x02, 0)
                    postDelayed({ onMouseEvent(true, nx, ny, 0x00, 0) }, 35)
                }
            }

            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                if (isDraggingDirect) {
                    isDraggingDirect = false
                    val (nx, ny) = mapViewPointToDesktop(event.x, event.y)
                    onMouseEvent(true, nx, ny, 0x00, 0)
                }
                isTwoFingerGesture = false
            }
        }
        return true
    }
}
