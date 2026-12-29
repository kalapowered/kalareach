// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A see-through screen for the buttons on which the system can't ask for the unlock itself: the
// choices a notification draws in a row of their own, and a phone that didn't ask.

package to.kala.reach.push

import android.app.Activity
import android.content.Intent
import android.os.Bundle
import to.kala.reach.R

class ConfirmActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val tap = Tap.from(intent) ?: return finish()
        // The manifest keeps turns of the screen from making this again. Brought back after the
        // system ended the app, there is no prompt to wait for.
        if (savedInstanceState != null) return finish()
        val title = getString(if (tap.act == Tap.ALLOW) R.string.allow_title else R.string.answer_title)
        Unlock.confirm(this, title, intent.getStringExtra(WHAT).orEmpty(), cancelled = ::finish) {
            startForegroundService(tap.copy(confirmed = true).into(Intent(this, AnswerService::class.java)))
            finish()
        }
    }

    companion object {
        const val WHAT = "what"
    }
}
