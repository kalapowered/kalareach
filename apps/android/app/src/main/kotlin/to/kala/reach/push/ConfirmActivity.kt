// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A see-through screen over whatever is there, also over the lock screen, that asks for a
// fingerprint or the screen lock before a notification's button counts.

package to.kala.reach.push

import android.app.Activity
import android.app.KeyguardManager
import android.content.Intent
import android.os.Bundle
import to.kala.reach.R
import to.kala.reach.model.Prefs

class ConfirmActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val tap = Tap.from(intent) ?: return finish()
        // The manifest keeps turns of the screen from making this again. Brought back after the
        // system ended the app, there is no prompt to wait for.
        if (savedInstanceState != null) return finish()
        fun send() {
            startForegroundService(tap.copy(confirmed = true).into(Intent(this, AnswerService::class.java)))
            finish()
        }
        val locked = getSystemService(KeyguardManager::class.java).isDeviceLocked
        if (!locked && !Prefs(this).unlockBeforeAllow) return send()
        val title = getString(if (tap.act == Tap.ALLOW) R.string.allow_title else R.string.answer_title)
        Unlock.confirm(this, title, intent.getStringExtra(WHAT).orEmpty(), cancelled = ::finish, then = ::send)
    }

    companion object {
        const val WHAT = "what"
    }
}
