// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Asking for a fingerprint or the screen lock on a locked phone before an answer counts.

package to.kala.reach.push

import android.app.Activity
import android.app.KeyguardManager
import android.hardware.biometrics.BiometricManager.Authenticators
import android.hardware.biometrics.BiometricPrompt
import android.os.CancellationSignal
import android.os.Handler
import android.os.Looper

object Unlock {
    /** Runs [then] at once on an unlocked phone, and once the person has unlocked it otherwise. */
    fun confirm(activity: Activity, title: String, subtitle: String, cancelled: () -> Unit, then: () -> Unit) {
        val guard = activity.getSystemService(KeyguardManager::class.java)
        val main = Handler(Looper.getMainLooper())
        fun ask() {
            BiometricPrompt.Builder(activity)
                .setTitle(title)
                .setSubtitle(subtitle)
                .setAllowedAuthenticators(Authenticators.BIOMETRIC_STRONG or Authenticators.DEVICE_CREDENTIAL)
                .build()
                .authenticate(
                    CancellationSignal(),
                    activity.mainExecutor,
                    object : BiometricPrompt.AuthenticationCallback() {
                        override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) = then()
                        override fun onAuthenticationError(errorCode: Int, errString: CharSequence) = cancelled()
                    },
                )
        }
        // The system may just have unlocked the phone for this tap, and takes a moment to say so.
        fun look(left: Int) {
            when {
                !guard.isDeviceLocked -> then()
                left == 0 -> ask()
                else -> main.postDelayed({ look(left - 1) }, 100)
            }
        }
        look(10)
    }
}
