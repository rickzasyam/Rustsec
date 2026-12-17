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
    /** Chrome Remote Desktop Trackpad: crisp small cursor stays centered when zoomed while desktop glides beneath it! */
    TRACKPAD,
    /** Chrome Remote Desktop Direct Touch: hidden cursor, tap directly on any pixel, long-press=RMB, pinch=zoom */
    TOUCH_DIRECT,
    /** Gamepad Mode (EasySMX M15): 1.0x fullscreen locked, hidden cursor, ignores palm touches */
    GAME_LOCKED
}

/**
 * Custom GPU-accelerated TextureView implementing authentic Chrome Remote Desktop navigation:
 * - Cursor (Trackpad) Mode:
 *   - Clean small desktop cursor with zero distracting click effects.
 *   - When zoomed in (1.2x - 5.0x), the cursor stays anchored at the center of the phone screen
 *     while the zoomed PC desktop pans smoothly underneath it (and glides smoothly to edges/corners!).
 *   - 1-finger tap = Left Click at cursor (0ms lag, native double-click!), 2-finger tap = Right Click,
 *     long-press + slide = Left Drag, 2-finger swipe = Mouse Wheel Scroll, 2-finger pinch = Zoom (1x-5x).
 * - Direct Touch Mode: hidden cursor, tap directly where you want to click, long-press = Right Click,
 *   1-finger drag = Left Drag, 2-finger pinch = Zoom, 2-finger swipe = Pan (when zoomed) or Scroll (at 1x).
 * - Game 120Hz Mode: 1.0x locked fullscreen for EasySMX M15.
 */
class ZoomableStreamView(
    context: Context,
    private val onMouseEvent: (absolute: Boolean, x: Int, y: Int, buttons: Int, wheelDelta: Int) -> Unit,
    private val onZoomChanged: (scale: Float) -> Unit,
    private val onCursorVisualUpdate: (screenX: Float, screenY: Float, visible: Boolean) -> Unit,
    private val onThreeFingerMenuToggle: () -> Unit = {}
) : TextureView(context) {

    var controlMode: TouchControlMode = TouchControlMode.TRACKPAD
        set(value) {
            field = value
            isTrackpadDragging = false
            isDraggingDirect = false
            if (value == TouchControlMode.GAME_LOCKED) {
                resetZoom()
            } else if (value == TouchControlMode.TRACKPAD && zoomScale > 1.02f) {
                centerViewportOnCursor()
            }
            emitCursorVisual()
        }

    private var videoWidth = 1920
    private var videoHeight = 1080
    private var zoomScale = 1.0f
    private var panX = 0f
    private var panY = 0f
    private var baseScaleX = 1.0f
    private var baseScaleY = 1.0f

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

                if (controlMode == TouchControlMode.TRACKPAD) {
                    // In Cursor Mode, zoom cleanly around the centered cursor just like Chrome Remote Desktop!
                    centerViewportOnCursor()
                } else {
                    val factor = zoomScale / oldScale
                    val fx = detector.focusX
                    val fy = detector.focusY
                    panX = fx - (fx - panX) * factor
                    panY = fy - (fy - panY) * factor
                    clampPanAndApply()
                }
                onZoomChanged(zoomScale)
                return true
            }
        }
    )

    private val gestureDetector = GestureDetector(
        context,
        object : GestureDetector.SimpleOnGestureListener() {
            override fun onSingleTapUp(e: MotionEvent): Boolean {
                if (controlMode == TouchControlMode.GAME_LOCKED || isTwoFingerGesture || isDraggingDirect) return false
                val (nx, ny) = if (controlMode == TouchControlMode.TRACKPAD) {
                    cursorNormX.roundToInt().coerceIn(0, 65535) to cursorNormY.roundToInt().coerceIn(0, 65535)
                } else {
                    mapViewPointToDesktop(e.x, e.y)
                }
                onMouseEvent(true, nx, ny, 0x01, 0)
                postDelayed({ onMouseEvent(true, nx, ny, 0x00, 0) }, 35)
                return true
            }

            override fun onLongPress(e: MotionEvent) {
                if (controlMode == TouchControlMode.GAME_LOCKED || isTwoFingerGesture) return
                if (controlMode == TouchControlMode.TRACKPAD) {
                    // Trackpad Long-Press = Left-Button Grab & Drag
                    val nx = cursorNormX.roundToInt().coerceIn(0, 65535)
                    val ny = cursorNormY.roundToInt().coerceIn(0, 65535)
                    isTrackpadDragging = true
                    onMouseEvent(true, nx, ny, 0x01, 0)
                    emitCursorVisual()
                } else {
                    // Direct Touch Long-Press = Right Click
                    val (nx, ny) = mapViewPointToDesktop(e.x, e.y)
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
            post {
                if (controlMode == TouchControlMode.TRACKPAD && zoomScale > 1.02f) {
                    centerViewportOnCursor()
                } else {
                    clampPanAndApply()
                }
            }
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
        if (controlMode == TouchControlMode.TRACKPAD && zoomScale > 1.02f) {
            centerViewportOnCursor()
        } else {
            clampPanAndApply()
        }
    }

    private fun computeBaseScale(vw: Float, vh: Float) {
        val videoAspect = videoWidth.toFloat() / videoHeight.toFloat()
        val viewAspect = vw / vh
        if (videoAspect > viewAspect) {
            baseScaleX = 1.0f
            baseScaleY = viewAspect / videoAspect
        } else {
            baseScaleX = videoAspect / viewAspect
            baseScaleY = 1.0f
        }
    }

    /**
     * Chrome Remote Desktop camera behavior:
     * Places the zoomed PC desktop so the cursor stays locked right at the center of the phone screen,
     * clamping neatly at desktop edges so you can still slide the cursor into every corner/taskbar!
     */
    private fun centerViewportOnCursor() {
        val vw = width.toFloat()
        val vh = height.toFloat()
        if (vw <= 0f || vh <= 0f) return
        computeBaseScale(vw, vh)

        val cursorScaledX = (cursorNormX / 65535f) * vw * baseScaleX * zoomScale
        val cursorScaledY = (cursorNormY / 65535f) * vh * baseScaleY * zoomScale
        panX = vw * 0.5f - cursorScaledX
        panY = vh * 0.5f - cursorScaledY
        clampPanAndApply()
    }

    private fun clampPanAndApply() {
        val vw = width.toFloat()
        val vh = height.toFloat()
        if (vw <= 0f || vh <= 0f) return
        computeBaseScale(vw, vh)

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
        // Hide local overlay cursor while actively holding/dragging a window so Windows' live dragged cursor
        // doesn't appear doubled on screen; seamlessly reappears on finger release!
        val visible = controlMode == TouchControlMode.TRACKPAD && !isTrackpadDragging
        val (sx, sy) = mapDesktopToScreen(cursorNormX, cursorNormY)
        onCursorVisualUpdate(sx, sy, visible)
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
                if (event.pointerCount == 3) {
                    // 3-finger tap opens/restores Parsec-style menu even when top-left logo is hidden!
                    onThreeFingerMenuToggle()
                    return true
                }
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
                        if (controlMode == TouchControlMode.TOUCH_DIRECT && zoomScale > 1.03f) {
                            // Direct Touch: 2-finger pan across zoomed desktop
                            panX += dx
                            panY += dy
                            clampPanAndApply()
                        } else if (abs(dy) > 3f) {
                            // Trackpad (always!) & Direct Touch at 1x: smooth 2-finger mouse wheel scroll!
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
                        // Scale sensitivity directly to visible screen pixels so 1x..5x feels buttery & exact!
                        val scaledW = (width.coerceAtLeast(1) * baseScaleX * zoomScale).coerceAtLeast(1f)
                        val scaledH = (height.coerceAtLeast(1) * baseScaleY * zoomScale).coerceAtLeast(1f)
                        val sensX = (65535f / scaledW) * 1.15f
                        val sensY = (65535f / scaledH) * 1.15f
                        cursorNormX = (cursorNormX + dx * sensX).coerceIn(0f, 65535f)
                        cursorNormY = (cursorNormY + dy * sensY).coerceIn(0f, 65535f)

                        val btns = if (isTrackpadDragging) 0x01 else 0x00
                        onMouseEvent(true, cursorNormX.roundToInt(), cursorNormY.roundToInt(), btns, 0)

                        if (zoomScale > 1.02f) {
                            // Keep cursor locked at center while PC desktop glides underneath!
                            centerViewportOnCursor()
                        } else {
                            emitCursorVisual()
                        }
                    } else {
                        // Direct Touch mode: start 1-finger Left-Drag only once moved past system touchSlop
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
                // Quick 2-finger tap = Right Click (clean, no visual wave)
                if (isTwoFingerGesture && event.pointerCount == 2 &&
                    System.currentTimeMillis() - twoFingerStartTime < 280 &&
                    twoFingerMoved < 35f
                ) {
                    val nx = cursorNormX.roundToInt().coerceIn(0, 65535)
                    val ny = cursorNormY.roundToInt().coerceIn(0, 65535)
                    onMouseEvent(true, nx, ny, 0x02, 0)
                    postDelayed({ onMouseEvent(true, nx, ny, 0x00, 0) }, 40)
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
