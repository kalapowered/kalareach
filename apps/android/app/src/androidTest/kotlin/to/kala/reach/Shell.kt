// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.os.ParcelFileDescriptor
import androidx.test.platform.app.InstrumentationRegistry

/** What the phone's shell says to a command. */
internal fun shell(command: String): String {
    val out = InstrumentationRegistry.getInstrumentation().uiAutomation.executeShellCommand(command)
    return ParcelFileDescriptor.AutoCloseInputStream(out).bufferedReader().use { it.readText().trim() }
}

/** With the phone's own keyboard, which an emulator leaves away beside a real one. */
internal fun withKeyboard(block: () -> Unit) {
    val before = shell("settings get secure show_ime_with_hard_keyboard")
    shell("settings put secure show_ime_with_hard_keyboard 1")
    try {
        block()
    } finally {
        shell("settings put secure show_ime_with_hard_keyboard $before")
    }
}
