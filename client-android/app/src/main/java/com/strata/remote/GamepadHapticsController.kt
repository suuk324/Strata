package com.strata.remote

import android.os.Build
import android.os.VibrationEffect
import android.os.Vibrator
import android.view.InputDevice

/**
 * Drives physical gamepad rumble motors when Host sends `EVENT_GAMEPAD_HAPTICS` (`large_motor`, `small_motor`).
 */
class GamepadHapticsController {
    private var lastLarge = 0
    private var lastSmall = 0

    fun applyHaptics(event: GamepadHapticsEvent) {
        if (event.isNeutral) {
            stopAll()
            return
        }
        if (event.largeMotor == lastLarge && event.smallMotor == lastSmall) {
            return
        }
        lastLarge = event.largeMotor
        lastSmall = event.smallMotor

        for (deviceId in InputDevice.getDeviceIds()) {
            val device = InputDevice.getDevice(deviceId) ?: continue
            val sources = device.sources
            val isPad = (sources and InputDevice.SOURCE_GAMEPAD) == InputDevice.SOURCE_GAMEPAD ||
                (sources and InputDevice.SOURCE_JOYSTICK) == InputDevice.SOURCE_JOYSTICK
            if (!isPad) continue

            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                val mgr = runCatching { device.vibratorManager }.getOrNull() ?: continue
                val ids = runCatching { mgr.vibratorIds }.getOrNull() ?: IntArray(0)
                if (ids.size >= 2) {
                    vibrateMotor(runCatching { mgr.getVibrator(ids[0]) }.getOrNull(), event.largeMotor)
                    vibrateMotor(runCatching { mgr.getVibrator(ids[1]) }.getOrNull(), event.smallMotor)
                } else {
                    val vib = runCatching { mgr.defaultVibrator }.getOrNull()
                    vibrateMotor(vib, maxOf(event.largeMotor, event.smallMotor))
                }
            } else {
                @Suppress("DEPRECATION")
                val vib = runCatching { device.vibrator }.getOrNull()
                vibrateMotor(vib, maxOf(event.largeMotor, event.smallMotor))
            }
        }
    }

    fun stopAll() {
        lastLarge = 0
        lastSmall = 0
        for (deviceId in InputDevice.getDeviceIds()) {
            val device = InputDevice.getDevice(deviceId) ?: continue
            val sources = device.sources
            val isPad = (sources and InputDevice.SOURCE_GAMEPAD) == InputDevice.SOURCE_GAMEPAD ||
                (sources and InputDevice.SOURCE_JOYSTICK) == InputDevice.SOURCE_JOYSTICK
            if (!isPad) continue

            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                val mgr = runCatching { device.vibratorManager }.getOrNull() ?: continue
                val ids = runCatching { mgr.vibratorIds }.getOrNull() ?: IntArray(0)
                for (id in ids) {
                    runCatching { mgr.getVibrator(id).cancel() }
                }
                runCatching { mgr.defaultVibrator.cancel() }
            } else {
                @Suppress("DEPRECATION")
                runCatching { device.vibrator.cancel() }
            }
        }
    }

    private fun vibrateMotor(vibrator: Vibrator?, intensity0To255: Int) {
        if (vibrator == null) return
        val clamped = intensity0To255.coerceIn(0, 255)
        runCatching {
            if (!vibrator.hasVibrator()) return
            if (clamped == 0) {
                vibrator.cancel()
            } else {
                // Use finite 350ms safety pulse so dropped neutral packets never leave motors locked.
                val amp = if (vibrator.hasAmplitudeControl()) {
                    clamped.coerceIn(1, 255)
                } else {
                    VibrationEffect.DEFAULT_AMPLITUDE
                }
                vibrator.vibrate(VibrationEffect.createOneShot(350L, amp))
            }
        }
    }
}
