// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// What the terminal needs from the phone's keyboards, on screen and attached.

package to.kala.reach.ui.terminal

import android.content.Context
import android.view.KeyEvent
import android.widget.FrameLayout

/**
 * The root of the activity's window. The on-screen keyboard is handed an attached keyboard's keys
 * before the app is and acts on some of them itself: Ctrl+Backspace comes out as a run of deletes
 * and Alt+. not at all. What [first] claims goes past it to the app.
 */
class KeysFirst(context: Context) : FrameLayout(context) {
    var first: ((KeyEvent) -> Boolean)? = null

    override fun dispatchKeyEventPreIme(event: KeyEvent): Boolean =
        first?.invoke(event) == true && dispatchKeyEvent(event) || super.dispatchKeyEventPreIme(event)
}

/** A chord of Ctrl or Alt: in a terminal it is the program's. */
fun chord(event: KeyEvent): Boolean =
    (event.isCtrlPressed || event.isAltPressed) && !event.isMetaPressed && !KeyEvent.isModifierKey(event.keyCode)
