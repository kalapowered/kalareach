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

    private var unlock by mutableStateOf(file.getBoolean("unlockBeforeAllow", true))
    var unlockBeforeAllow: Boolean
        get() = unlock
        set(value) {
            unlock = value
            file.edit { putBoolean("unlockBeforeAllow", value) }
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

    fun lastFolder(machine: String): String? = file.getString("folder.$machine", null)
    fun setLastFolder(machine: String, folder: String) = file.edit { putString("folder.$machine", folder) }
    fun lastApp(machine: String): String? = file.getString("app.$machine", null)
    fun setLastApp(machine: String, app: String) = file.edit { putString("app.$machine", app) }

    companion object {
        const val MIN_TEXT = 8
        const val MAX_TEXT = 24
    }
}
