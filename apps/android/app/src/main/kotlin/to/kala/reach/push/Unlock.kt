// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Asking for a fingerprint or the screen lock before something is allowed. An unlock a moment ago
// counts, so that a person who has just unlocked the phone isn't asked twice.

package to.kala.reach.push

import android.app.Activity
import android.app.KeyguardManager
import android.hardware.biometrics.BiometricManager.Authenticators
import android.hardware.biometrics.BiometricPrompt
import android.os.CancellationSignal
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator

object Unlock {
    private const val RECENT = "kr.recent-unlock"
    private const val SECONDS = 10

    /** Runs [then] once the person is known to be the owner of this phone. */
    fun confirm(activity: Activity, title: String, subtitle: String, cancelled: () -> Unit = {}, then: () -> Unit) {
        // Without a screen lock there is nothing to ask for.
        val guard = activity.getSystemService(KeyguardManager::class.java)
        // A moment ago counts only while the phone is still unlocked.
        if (!guard.isDeviceSecure || !guard.isDeviceLocked && recently()) {
            then()
            return
        }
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

    /** Whether the person authenticated in the last few seconds, as the Keystore itself judges it. */
    private fun recently(): Boolean = runCatching {
        val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        if (!store.containsAlias(RECENT)) {
            val spec = KeyGenParameterSpec.Builder(RECENT, KeyProperties.PURPOSE_ENCRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setUserAuthenticationRequired(true)
                .setUserAuthenticationParameters(
                    SECONDS, KeyProperties.AUTH_BIOMETRIC_STRONG or KeyProperties.AUTH_DEVICE_CREDENTIAL)
                .build()
            KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore").run {
                init(spec)
                generateKey()
            }
        }
        Cipher.getInstance("AES/GCM/NoPadding").init(Cipher.ENCRYPT_MODE, store.getKey(RECENT, null))
        true
    }.getOrDefault(false)
}
