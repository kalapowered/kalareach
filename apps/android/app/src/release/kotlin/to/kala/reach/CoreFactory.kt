// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.content.Context
import android.content.Intent
import to.kala.reach.model.AppModel
import uniffi.kr_core.CoreInterface

object CoreFactory {
    fun prepare(context: Context) = RealCore.prepare(context)
    fun create(context: Context, @Suppress("UNUSED_PARAMETER") fake: String?): CoreInterface = RealCore.create(context)
    fun start(
        @Suppress("UNUSED_PARAMETER") context: Context,
        @Suppress("UNUSED_PARAMETER") intent: Intent,
        @Suppress("UNUSED_PARAMETER") model: AppModel,
    ) = Unit
}
