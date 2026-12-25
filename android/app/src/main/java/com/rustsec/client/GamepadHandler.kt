package com.rustsec.client

import android.content.Context
import android.os.Build
import android.os.VibrationEffect
import android.os.Vibrator
import android.os.VibratorManager
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import kotlin.math.abs
import kotlin.math.roundToInt

/**
 * EasySMX M15 USB-C / XInput Controller Handler.
 * Translates Android Gamepad KeyEvents & MotionEvents directly into exact XInput bitmasks
 * matching Windows `vigem-rust` X360Report + drives haptic rumble feedback!
 */
class GamepadHandler(
    private val context: Context,
    private val onStateChanged: (buttons: Int, lt: Int, rt: Int, lx: Int, ly: Int, rx: Int, ry: Int) -> Unit,
    private val onGamepadDetected: () -> Unit
) {
    private var buttons: Int = 0
    private var lt: Int = 0
    private var rt: Int = 0
    private var lx: Int = 0
    private var ly: Int = 0
    private var rx: Int = 0
    private var ry: Int = 0
    private var activeDeviceId: Int = -1

    companion object {
        // Exact XInput button bitmask matching `vigem_rust::X360Button`
        private const val DPAD_UP = 0x0001
        private const val DPAD_DOWN = 0x0002
        private const val DPAD_LEFT = 0x0004
        private const val DPAD_RIGHT = 0x0008
        private const val START = 0x0010
        private const val BACK = 0x0020
        private const val LEFT_THUMB = 0x0040
        private const val RIGHT_THUMB = 0x0080
        private const val LEFT_SHOULDER = 0x0100
        private const val RIGHT_SHOULDER = 0x0200
        private const val GUIDE = 0x0400
        private const val BTN_A = 0x1000
        private const val BTN_B = 0x2000
        private const val BTN_X = 0x4000
        private const val BTN_Y = 0x8000

        fun isPhysicalGamepadDevice(dev: InputDevice?): Boolean {
            if (dev == null || dev.isVirtual || dev.id < 0) return false
            val src = dev.sources
            val hasGamepadSource = (src and InputDevice.SOURCE_GAMEPAD) == InputDevice.SOURCE_GAMEPAD
            if (!hasGamepadSource) return false
            // Verify real gamepad buttons (excludes Xiaomi built-in sensors / fingerprint uinput!)
            return try {
                dev.hasKeys(KeyEvent.KEYCODE_BUTTON_A, KeyEvent.KEYCODE_BUTTON_B).any { it }
            } catch (_: Exception) {
                false
            }
        }

        fun isGamepadEvent(source: Int, deviceId: Int = -1): Boolean {
            val isSrc = (source and InputDevice.SOURCE_GAMEPAD) == InputDevice.SOURCE_GAMEPAD ||
                (source and InputDevice.SOURCE_JOYSTICK) == InputDevice.SOURCE_JOYSTICK
            if (!isSrc) return false
            if (deviceId >= 0) {
                return isPhysicalGamepadDevice(InputDevice.getDevice(deviceId))
            }
            return true
        }

        fun hasConnectedGamepad(): Boolean {
            for (id in InputDevice.getDeviceIds()) {
                if (isPhysicalGamepadDevice(InputDevice.getDevice(id))) return true
            }
            return false
        }
    }

    fun handleKeyEvent(event: KeyEvent): Boolean {
        if (!isGamepadEvent(event.source, event.deviceId)) return false
        if (event.repeatCount > 0) return true

        val mask = when (event.keyCode) {
            KeyEvent.KEYCODE_BUTTON_A -> BTN_A
            KeyEvent.KEYCODE_BUTTON_B -> BTN_B
            KeyEvent.KEYCODE_BUTTON_X -> BTN_X
            KeyEvent.KEYCODE_BUTTON_Y -> BTN_Y
            KeyEvent.KEYCODE_BUTTON_L1 -> LEFT_SHOULDER
            KeyEvent.KEYCODE_BUTTON_R1 -> RIGHT_SHOULDER
            KeyEvent.KEYCODE_BUTTON_START -> START
            KeyEvent.KEYCODE_BUTTON_SELECT -> BACK
            KeyEvent.KEYCODE_BUTTON_MODE -> GUIDE
            KeyEvent.KEYCODE_BUTTON_THUMBL -> LEFT_THUMB
            KeyEvent.KEYCODE_BUTTON_THUMBR -> RIGHT_THUMB
            KeyEvent.KEYCODE_DPAD_UP -> DPAD_UP
            KeyEvent.KEYCODE_DPAD_DOWN -> DPAD_DOWN
            KeyEvent.KEYCODE_DPAD_LEFT -> DPAD_LEFT
            KeyEvent.KEYCODE_DPAD_RIGHT -> DPAD_RIGHT
            KeyEvent.KEYCODE_BUTTON_L2 -> {
                lt = if (event.action == KeyEvent.ACTION_DOWN) 255 else 0
                notifyChange(event.deviceId)
                return true
            }
            KeyEvent.KEYCODE_BUTTON_R2 -> {
                rt = if (event.action == KeyEvent.ACTION_DOWN) 255 else 0
                notifyChange(event.deviceId)
                return true
            }
            else -> return false
        }

        buttons = if (event.action == KeyEvent.ACTION_DOWN) {
            buttons or mask
        } else {
            buttons and mask.inv()
        }
        notifyChange(event.deviceId)
        return true
    }

    fun handleMotionEvent(event: MotionEvent): Boolean {
        if (!isGamepadEvent(event.source, event.deviceId) || event.action != MotionEvent.ACTION_MOVE) {
            return false
        }

        // Sticks (deadzone 0.05; XInput Y-axis is +Up while Android is -Up -> invert Y!)
        lx = axisToStick(deadzone(event.getAxisValue(MotionEvent.AXIS_X)))
        ly = axisToStick(-deadzone(event.getAxisValue(MotionEvent.AXIS_Y)))

        // Support both standard XInput (Z/RZ) and RX/RY right-stick mappings (EasySMX M15 uses Z/RZ)
        val rawRx = event.getAxisValue(MotionEvent.AXIS_Z).let {
            if (abs(it) > 0.01f) it else event.getAxisValue(MotionEvent.AXIS_RX)
        }
        val rawRy = event.getAxisValue(MotionEvent.AXIS_RZ).let {
            if (abs(it) > 0.01f) it else event.getAxisValue(MotionEvent.AXIS_RY)
        }
        rx = axisToStick(deadzone(rawRx))
        ry = axisToStick(-deadzone(rawRy))

        // Analog triggers (EasySMX M15 Hall-Effect triggers!)
        val rawLt = maxOf(
            event.getAxisValue(MotionEvent.AXIS_LTRIGGER),
            event.getAxisValue(MotionEvent.AXIS_BRAKE)
        )
        val rawRt = maxOf(
            event.getAxisValue(MotionEvent.AXIS_RTRIGGER),
            event.getAxisValue(MotionEvent.AXIS_GAS)
        )
        lt = (rawLt.coerceIn(0f, 1f) * 255f).roundToInt()
        rt = (rawRt.coerceIn(0f, 1f) * 255f).roundToInt()

        // Hat D-Pad
        val hatX = event.getAxisValue(MotionEvent.AXIS_HAT_X)
        val hatY = event.getAxisValue(MotionEvent.AXIS_HAT_Y)
        buttons = buttons and (DPAD_LEFT or DPAD_RIGHT or DPAD_UP or DPAD_DOWN).inv()
        if (hatX < -0.5f) buttons = buttons or DPAD_LEFT
        if (hatX > 0.5f) buttons = buttons or DPAD_RIGHT
        if (hatY < -0.5f) buttons = buttons or DPAD_UP
        if (hatY > 0.5f) buttons = buttons or DPAD_DOWN

        notifyChange(event.deviceId)
        return true
    }

    /** Goes on until the next call, like the motors of a gamepad at the PC. */
    fun triggerRumble(largeMotor: Int, smallMotor: Int) {
        val amplitude = maxOf(largeMotor, smallMotor).coerceIn(0, 255)
        try {
            // Try controller built-in vibrator first (Android 12+ / EasySMX M15), fallback to phone haptic motor
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                val dev = if (activeDeviceId >= 0) InputDevice.getDevice(activeDeviceId) else null
                val vib = dev?.vibratorManager?.defaultVibrator
                    ?: (context.getSystemService(Context.VIBRATOR_MANAGER_SERVICE) as? VibratorManager)?.defaultVibrator
                if (vib != null && vib.hasVibrator()) {
                    if (amplitude == 0) {
                        vib.cancel()
                    } else {
                        vib.vibrate(VibrationEffect.createWaveform(longArrayOf(1_000), intArrayOf(amplitude), 0))
                    }
                    return
                }
            }
            @Suppress("DEPRECATION")
            val vib = context.getSystemService(Context.VIBRATOR_SERVICE) as? Vibrator
            if (vib != null && vib.hasVibrator()) {
                if (amplitude == 0) {
                    vib.cancel()
                } else {
                    vib.vibrate(VibrationEffect.createWaveform(longArrayOf(1_000), intArrayOf(amplitude), 0))
                }
            }
        } catch (_: Exception) {
        }
    }

    private fun notifyChange(deviceId: Int) {
        if (activeDeviceId != deviceId) {
            activeDeviceId = deviceId
            onGamepadDetected()
        }
        onStateChanged(buttons, lt, rt, lx, ly, rx, ry)
    }

    private fun deadzone(v: Float): Float = if (abs(v) < 0.05f) 0f else v.coerceIn(-1f, 1f)

    private fun axisToStick(v: Float): Int =
        (v * 32767f).roundToInt().coerceIn(Short.MIN_VALUE.toInt(), Short.MAX_VALUE.toInt())
}
