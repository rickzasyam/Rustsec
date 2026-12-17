package com.rustsec.client

import android.content.Context
import android.graphics.Matrix
import android.view.GestureDetector
import android.view.MotionEvent
import android.view.ScaleGestureDetector
import android.view.TextureView
import android.view.ViewConfiguration
import kotlin.math.abs
import kotlin.math.roundToInt

enum class TouchControlMode {
    /** Chrome Remote Desktop Trackpad: visible floating cursor, slide=move cursor, tap=LMB at cursor, 2-finger tap=RMB, pinch=zoom */
    TRACKPAD,
    /** Chrome Remote Desktop Direct Touch: no cursor overlay, tap directly where you want to click, long-press=RMB, pinch=zoom */
    TOUCH_DIRECT,
    /** Gamepad Mode (EasySMX M15): 1.0x fullscreen locked, no cursor, ignores accidental palm touches */
    GAME_LOCKED
}

/**
 * Custom GPU-accelerated TextureView implementing Chrome Remote Desktop-style navigation:
 * - Cursor (Trackpad) Mode: visible crisp cursor, smooth relative trackpad motion, auto-pan when zoomed,
 *   0ms-delay tap = Left Click at cursor, double-tap = Double Click, long-press+drag = Left Drag,
 *   2-finger tap = Right Click, 2-finger pinch = Zoom (1x-5x), 2-finger swipe = Pan (when zoomed) or Scroll (at 1x).
 * - Direct Touch Mode: hidden cursor, tap directly on any pixel (even zoomed 5x!), long-press = Right Click,
 *   1-finger drag = Left Drag, 2-finger pinch/pan/scroll.
 * - Game 120Hz Mode: 1.0x locked for EasySMX M15.
 */
class ZoomableStreamView(
    context: Context,
    private val onMouseEvent: (absolute: Boolean, x: Int, y: Int, buttons: Int, wheelDelta: Int) -> Unit,
    private val onZoomChanged: (scale: Float) -> Unit,
    private val onCursorVisualUpdate: (screenX: Float, screenY: Float, visible: Boolean, dragging: Boolean) -> Unit,
    private val onClickFeedback: (isRightClick: Boolean) -> Unit
) : TextureView(context) {

    var controlMode: TouchControlMode = TouchControlMode.TRACKPAD
        set(value) {
            field = value
            isTrackpadDragging = false
            isDraggingDirect = false
            if (value == TouchControlMode.GAME_LOCKED) {
                resetZoom()
            }
            emitCursorVisual()
        }

    private var videoWidth = 1920
    private var videoHeight = 1080
    private var zoomScale = 1.0f
    private var panX = 0f
    private var panY = 0f

    // Normalized Windows desktop cursor position (0..65535)
    private var cursorNormX = 32768f
    private var cursorNormY = 32768f

    private var downTouchX = 0f
    private var downTouchY = 0f
    private var lastTouchX = 0f
    private var lastTouchY = 0f
    private val touchSlop = ViewConfiguration.get(context).scaledTouchSlop.toFloat()
    private var lastMidX = 0f
    private var lastMidY = 0f
    private var isDraggingDirect = false
    private var isTrackpadDragging = false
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
            // 0ms instant click (no 300ms onSingleTapConfirmed delay -> snappy single & native double-clicks!)
            override fun onSingleTapUp(e: MotionEvent): Boolean {
                if (controlMode == TouchControlMode.GAME_LOCKED || isTwoFingerGesture || isDraggingDirect) return false
                val (nx, ny) = if (controlMode == TouchControlMode.TRACKPAD) {
                    cursorNormX.roundToInt().coerceIn(0, 65535) to cursorNormY.roundToInt().coerceIn(0, 65535)
                } else {
                    mapViewPointToDesktop(e.x, e.y)
                }
                // Move -> Press -> Release cleanly so Windows registers click on exact target even on first tap
                onMouseEvent(true, nx, ny, 0x00, 0)
                onMouseEvent(true, nx, ny, 0x01, 0)
                postDelayed({ onMouseEvent(true, nx, ny, 0x00, 0) }, 35)
                if (controlMode == TouchControlMode.TRACKPAD) {
                    onClickFeedback(false)
                }
                return true
            }

            override fun onLongPress(e: MotionEvent) {
                if (controlMode == TouchControlMode.GAME_LOCKED || isTwoFingerGesture) return
                if (controlMode == TouchControlMode.TRACKPAD) {
                    // Trackpad Long-Press = Grab & Drag (move windows, scrub timeline, highlight text!)
                    val nx = cursorNormX.roundToInt().coerceIn(0, 65535)
                    val ny = cursorNormY.roundToInt().coerceIn(0, 65535)
                    isTrackpadDragging = true
                    onMouseEvent(true, nx, ny, 0x01, 0)
                    emitCursorVisual()
                } else {
                    // Direct Touch Long-Press = Right Click at exact touched pixel!
                    val (nx, ny) = mapViewPointToDesktop(e.x, e.y)
                    onMouseEvent(true, nx, ny, 0x00, 0)
                    onMouseEvent(true, nx, ny, 0x02, 0)
                    postDelayed({ onMouseEvent(true, nx, ny, 0x00, 0) }, 45)
                }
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
        emitCursorVisual()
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

    private fun mapDesktopToScreen(normX: Float, normY: Float): Pair<Float, Float> {
        val pts = floatArrayOf(
            (normX / 65535f) * width.coerceAtLeast(1),
            (normY / 65535f) * height.coerceAtLeast(1)
        )
        displayMatrix.mapPoints(pts)
        return pts[0] to pts[1]
    }

    private fun emitCursorVisual() {
        if (width <= 0 || height <= 0) return
        val visible = controlMode == TouchControlMode.TRACKPAD
        val (sx, sy) = mapDesktopToScreen(cursorNormX, cursorNormY)
        onCursorVisualUpdate(sx, sy, visible, isTrackpadDragging)
    }

    /** When zoomed in during Trackpad mode, smoothly pan camera if cursor approaches the screen edge! */
    private fun autoPanForZoomedCursor() {
        if (zoomScale <= 1.03f || width <= 0 || height <= 0) return
        val (sx, sy) = mapDesktopToScreen(cursorNormX, cursorNormY)
        val marginX = width * 0.14f
        val marginY = height * 0.16f
        var adjustX = 0f
        var adjustY = 0f
        if (sx < marginX) adjustX = marginX - sx
        else if (sx > width - marginX) adjustX = (width - marginX) - sx
        if (sy < marginY) adjustY = marginY - sy
        else if (sy > height - marginY) adjustY = (height - marginY) - sy

        if (abs(adjustX) > 0.5f || abs(adjustY) > 0.5f) {
            panX += adjustX
            panY += adjustY
            clampPanAndApply()
        }
    }

    override fun onTouchEvent(event: MotionEvent): Boolean {
        if (controlMode == TouchControlMode.GAME_LOCKED) {
            return true
        }

        scaleDetector.onTouchEvent(event)
        gestureDetector.onTouchEvent(event)

        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                downTouchX = event.x
                downTouchY = event.y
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
                    if (isTrackpadDragging) {
                        isTrackpadDragging = false
                        onMouseEvent(true, cursorNormX.roundToInt(), cursorNormY.roundToInt(), 0x00, 0)
                        emitCursorVisual()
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
                        if (zoomScale > 1.03f) {
                            // 2-finger pan across zoomed desktop!
                            panX += dx
                            panY += dy
                            clampPanAndApply()
                        } else if (abs(dy) > 3f) {
                            // 2-finger vertical scroll wheel!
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
                        // Chrome Remote Desktop smooth trackpad cursor glide + edge auto-pan when zoomed!
                        val sensX = (65535f / width.coerceAtLeast(1)) * 1.25f / zoomScale
                        val sensY = (65535f / height.coerceAtLeast(1)) * 1.25f / zoomScale
                        cursorNormX = (cursorNormX + dx * sensX).coerceIn(0f, 65535f)
                        cursorNormY = (cursorNormY + dy * sensY).coerceIn(0f, 65535f)
                        val btns = if (isTrackpadDragging) 0x01 else 0x00
                        onMouseEvent(true, cursorNormX.roundToInt(), cursorNormY.roundToInt(), btns, 0)
                        autoPanForZoomedCursor()
                        emitCursorVisual()
                    } else {
                        // Direct Touch mode: only start 1-finger Left-Drag once moved past system touchSlop
                        // so normal thumb taps never accidentally double-click!
                        val totalDist = abs(event.x - downTouchX) + abs(event.y - downTouchY)
                        if (isDraggingDirect || totalDist > touchSlop) {
                            isDraggingDirect = true
                            val (nx, ny) = mapViewPointToDesktop(event.x, event.y)
                            onMouseEvent(true, nx, ny, 0x01, 0)
                        }
                    }
                }
            }

            MotionEvent.ACTION_POINTER_UP -> {
                // Quick 2-finger tap = Right Click at cursor!
                if (isTwoFingerGesture && event.pointerCount == 2 &&
                    System.currentTimeMillis() - twoFingerStartTime < 280 &&
                    twoFingerMoved < 35f
                ) {
                    val nx = cursorNormX.roundToInt().coerceIn(0, 65535)
                    val ny = cursorNormY.roundToInt().coerceIn(0, 65535)
                    onMouseEvent(true, nx, ny, 0x00, 0)
                    onMouseEvent(true, nx, ny, 0x02, 0)
                    postDelayed({ onMouseEvent(true, nx, ny, 0x00, 0) }, 40)
                    if (controlMode == TouchControlMode.TRACKPAD) {
                        onClickFeedback(true)
                    }
                }
            }

            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                if (isDraggingDirect) {
                    isDraggingDirect = false
                    val (nx, ny) = mapViewPointToDesktop(event.x, event.y)
                    onMouseEvent(true, nx, ny, 0x00, 0)
                }
                if (isTrackpadDragging) {
                    isTrackpadDragging = false
                    onMouseEvent(true, cursorNormX.roundToInt(), cursorNormY.roundToInt(), 0x00, 0)
                    emitCursorVisual()
                }
                isTwoFingerGesture = false
            }
        }
        return true
    }
}
