// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach.push

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.os.Bundle
import to.kala.reach.MainActivity
import to.kala.reach.R

/**
 * Where a tap on a notification arrives on Android 17. When the tap unlocks the phone and brings back
 * an app that still runs, Android 17 lays its photo of the app's last page over it and can lose the
 * order to take that away: the photo then stays for good. For an activity that is new in the app's
 * task it takes none while the phone is locked. This one passes the tap on and is gone before it has
 * a window. It can go together with no_start_picture.
 */
class Door : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // Nothing else was open: the app's task has to begin with the app itself, or Android takes
        // this activity for the app the next time.
        val how = if (isTaskRoot) Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK
        else Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP
        startActivity(Intent(intent).setClass(this, MainActivity::class.java).setFlags(how))
        finish()
    }

    companion object {
        /** What a tap on a notification starts. */
        fun intent(context: Context): Intent =
            if (context.resources.getBoolean(R.bool.no_start_picture)) {
                Intent(context, Door::class.java).setFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            } else {
                Intent(context, MainActivity::class.java)
                    .setFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP)
            }
    }
}
