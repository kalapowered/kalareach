// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
package to.kala.reach.core

import android.content.Context

/** What the core needs from Android. Call [install] from `Application.onCreate`, before the core. */
object Android {
    init {
        System.loadLibrary("kr_core")
    }

    fun install(context: Context) = keep(context.applicationContext)

    private external fun keep(context: Context)
}
