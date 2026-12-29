// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach.push

import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.net.Uri

/** One button of one notification. */
data class Tap(
    val sealed: String,
    val push: String,
    val act: String,
    val value: String?,
    val question: String?,
    /** Our own screen asked for the fingerprint or the screen lock, or saw the phone unlocked. */
    val confirmed: Boolean = false,
) {
    /** The data address makes each button its own intent; extras alone would not. */
    fun into(intent: Intent): Intent = intent
        .setData(
            Uri.Builder().scheme("kr").authority("tap")
                .appendPath(push).appendPath(act).appendPath(value.orEmpty()).appendPath(sealed.takeLast(24)).build())
        .putExtra("sealed", sealed)
        .putExtra("push", push)
        .putExtra("act", act)
        .putExtra("value", value)
        .putExtra("question", question)
        // Set in every intent, so that whoever holds a mutable one can't add it.
        .putExtra("confirmed", confirmed)

    fun service(context: Context, mutable: Boolean = false): PendingIntent = PendingIntent.getForegroundService(
        context,
        0,
        into(Intent(context, AnswerService::class.java)),
        (if (mutable) PendingIntent.FLAG_MUTABLE else PendingIntent.FLAG_IMMUTABLE) or PendingIntent.FLAG_UPDATE_CURRENT,
    )

    companion object {
        const val ALLOW = "allow"
        const val DENY = "deny"
        const val CHOICE = "choice"
        const val TEXT = "text"
        const val REMOVE = "remove"

        fun from(intent: Intent): Tap? {
            return Tap(
                intent.getStringExtra("sealed") ?: return null,
                intent.getStringExtra("push") ?: return null,
                intent.getStringExtra("act") ?: return null,
                intent.getStringExtra("value"),
                intent.getStringExtra("question"),
                intent.getBooleanExtra("confirmed", false),
            )
        }
    }
}
