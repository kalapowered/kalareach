// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The core's small secrets, sealed with a key that never leaves the Keystore. No unlock is needed
// after the first one since the phone started, so a push can be opened on a locked phone.

package to.kala.reach.model

import android.content.Context
import android.os.UserManager
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import uniffi.kr_core.SecretStore
import uniffi.kr_core.Unreadable
import java.io.File
import java.io.FileOutputStream
import java.security.KeyStore
import javax.crypto.AEADBadTagException
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

class Keys(context: Context) : SecretStore {
    private val app = context.applicationContext
    private val dir get() = File(app.noBackupFilesDir, "keys").apply { mkdirs() }

    private fun file(name: String) =
        File(dir, Base64.encodeToString(name.toByteArray(), Base64.URL_SAFE or Base64.NO_WRAP or Base64.NO_PADDING))

    @Synchronized
    override fun load(name: String): ByteArray? {
        if (!app.getSystemService(UserManager::class.java).isUserUnlocked) throw Unreadable.Locked()
        val file = file(name)
        if (!file.exists()) return null
        return try {
            val data = file.readBytes()
            // Cut off while it was written: as good as gone.
            if (data.size < IV + TAG) {
                file.delete()
                return null
            }
            val cipher = Cipher.getInstance(TRANSFORM)
            cipher.init(Cipher.DECRYPT_MODE, key(), GCMParameterSpec(TAG * 8, data, 0, IV))
            cipher.doFinal(data, IV, data.size - IV)
        } catch (_: AEADBadTagException) {
            // Sealed with a key that is gone: nothing can read it again.
            file.delete()
            null
        } catch (_: Exception) {
            throw Unreadable.Locked()
        }
    }

    @Synchronized
    override fun save(name: String, value: ByteArray): Boolean = runCatching {
        val cipher = Cipher.getInstance(TRANSFORM)
        cipher.init(Cipher.ENCRYPT_MODE, key())
        val sealed = cipher.iv + cipher.doFinal(value)
        val file = file(name)
        val next = File(file.path + ".next")
        // On the disk before the rename, or a phone that dies here could leave an empty file.
        FileOutputStream(next).use {
            it.write(sealed)
            it.fd.sync()
        }
        check(next.renameTo(file))
    }.isSuccess

    @Synchronized
    override fun delete(name: String) {
        file(name).delete()
    }

    private fun key(): SecretKey {
        val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        (store.getKey(ALIAS, null) as SecretKey?)?.let { return it }
        val spec = KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
            .build()
        return KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore").run {
            init(spec)
            generateKey()
        }
    }

    private companion object {
        const val ALIAS = "kr.secrets"
        const val TRANSFORM = "AES/GCM/NoPadding"
        const val IV = 12
        const val TAG = 16
    }
}
