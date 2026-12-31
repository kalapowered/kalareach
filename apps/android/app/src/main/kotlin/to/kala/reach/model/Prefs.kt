// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach.model

import android.content.Context
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.core.content.edit

/** What the person chose on this phone. Kept in one small file, and read by the notifications too. */
class Prefs(context: Context) {
    private val file = context.applicationContext.getSharedPreferences("settings", Context.MODE_PRIVATE)

    private var textSize by mutableIntStateOf(file.getInt("textSize", 12))
    var terminalTextSize: Int
        get() = textSize
        set(value) {
            textSize = value.coerceIn(MIN_TEXT, MAX_TEXT)
            file.edit { putInt("textSize", textSize) }
        }

    private var needs by mutableStateOf(file.getBoolean("notifyNeeds", true))
    var notifyNeeds: Boolean
        get() = needs
        set(value) {
            needs = value
            file.edit { putBoolean("notifyNeeds", value) }
        }

    private var done by mutableStateOf(file.getBoolean("notifyFinished", true))
    var notifyFinished: Boolean
        get() = done
        set(value) {
            done = value
            file.edit { putBoolean("notifyFinished", value) }
        }

    var askedNotifications: Boolean
        get() = file.getBoolean("askedNotifications", false)
        set(value) = file.edit { putBoolean("askedNotifications", value) }

    /** The address Google last gave this phone for pushes, when, and to which build. */
    var pushAddress: String?
        get() = file.getString("pushAddress", null)
        set(value) = file.edit { putString("pushAddress", value) }
    var pushAddressAt: Long
        get() = file.getLong("pushAddressAt", 0)
        set(value) = file.edit { putLong("pushAddressAt", value) }
    var pushAddressBuild: Int
        get() = file.getInt("pushAddressBuild", 0)
        set(value) = file.edit { putInt("pushAddressBuild", value) }

    /** The machines whose web apps have stored something in this phone's web view. */
    var webMachines: Set<String>
        get() = file.getStringSet("webMachines", null).orEmpty().toSet()
        set(value) = file.edit { putStringSet("webMachines", value) }

    /** The machines that were away when this phone last knew. */
    var away: Set<String>
        get() = file.getStringSet("away", null).orEmpty().toSet()
        set(value) = file.edit { putStringSet("away", value) }

    /** New things on the account that the person said "Not now" to. */
    var declined: Set<String>
        get() = file.getStringSet("declined", emptySet()).orEmpty()
        set(value) = file.edit { putStringSet("declined", value) }

    /** The asks that the person has said "Not now" to. */
    var putOff: Set<String>
        get() = file.getStringSet("putOff", null).orEmpty().toSet()
        set(value) = file.edit { putStringSet("putOff", value) }

    /** Where the person stopped reading each session, as [Stopped] writes it. */
    var stopped: String?
        get() = file.getString("stopped", null)
        set(value) = file.edit { putString("stopped", value) }

    /** Where the last new session started. */
    var lastMachine: String?
        get() = file.getString("machine", null)
        set(value) = file.edit { putString("machine", value) }

    fun lastFolder(machine: String): String? = file.getString("folder.$machine", null)
    fun setLastFolder(machine: String, folder: String) = file.edit { putString("folder.$machine", folder) }
    fun lastApp(machine: String): String? = file.getString("app.$machine", null)
    fun setLastApp(machine: String, app: String) = file.edit { putString("app.$machine", app) }

    /** Whether the last new session also asked for a window on the machine. */
    var openWindow: Boolean
        get() = file.getBoolean("openWindow", false)
        set(value) = file.edit { putBoolean("openWindow", value) }

    companion object {
        const val MIN_TEXT = 8
        const val MAX_TEXT = 24
    }
}
