// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Debug builds can stand on a fake core with demo data: start the app with the extra "fake" and
// the name of a scenario.

package to.kala.reach

import android.content.Context
import android.content.Intent
import to.kala.reach.fake.FakeCore
import to.kala.reach.model.AppModel
import to.kala.reach.model.Go
import to.kala.reach.model.NewSession
import to.kala.reach.push.Notifications
import uniffi.kr_core.CoreInterface
import uniffi.kr_core.OpenedNote
import uniffi.kr_wire.Note
import uniffi.kr_wire.NoteWhat

object CoreFactory {
    fun prepare(context: Context) = RealCore.prepare(context)

    fun create(context: Context, fake: String?): CoreInterface =
        if (fake != null) FakeCore(context.applicationContext, fake) else RealCore.create(context)

    /** For the pictures and tests: the extra "go" opens a screen at once. */
    fun start(context: Context, intent: Intent, model: AppModel) {
        when (intent.getStringExtra("go")) {
            "scan" -> model.go(Go.Pair(scan = true))
            "type" -> model.go(Go.Pair(scan = false))
            "new" -> model.newSession = NewSession(null)
            "licences" -> model.go(Go.Licences)
            "notify" -> model.offerNotifications = true
            "note" -> demoNote(context, intent.getStringExtra("text") ?: "Run: npm run migrate -- --env staging")
        }
    }

    /** A permission notification as a machine's push would make it. Its buttons lead nowhere. */
    private fun demoNote(context: Context, text: String) {
        val title = "Claude Code on Studio Mac"
        val note = Note(
            "studio", "claude", System.currentTimeMillis().toULong(), title,
            text, NoteWhat.Permission("ask-demo-${System.currentTimeMillis()}"),
        )
        Notifications.shows(context, OpenedNote(note, "Studio Mac"), sealed = "demo ${System.currentTimeMillis()}", push = "demo", loud = true)
    }
}
