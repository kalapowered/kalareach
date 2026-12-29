// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The Rust core, set up for this phone.

package to.kala.reach

import android.content.Context
import android.os.Build
import android.provider.Settings
import to.kala.reach.core.Android
import to.kala.reach.model.Keys
import uniffi.kr_core.Core
import uniffi.kr_core.CoreInterface
import uniffi.kr_core.CoreSetup
import java.io.File

object RealCore {
    fun prepare(context: Context) = Android.install(context)

    fun create(context: Context): CoreInterface = Core(
        CoreSetup(
            folder = File(context.filesDir, "core").apply { mkdirs() }.path,
            phone = phoneName(context),
            system = "Android ${Build.VERSION.RELEASE}",
            version = BuildConfig.VERSION_NAME,
        ),
        Keys(context),
    )

    /** The name the person gave this phone, else its maker and model, so that two can be told apart. */
    private fun phoneName(context: Context): String =
        Settings.Global.getString(context.contentResolver, Settings.Global.DEVICE_NAME)?.takeIf { it.isNotBlank() }
            ?: maker().let { if (Build.MODEL.startsWith(it, ignoreCase = true)) Build.MODEL else "$it ${Build.MODEL}" }

    private fun maker(): String = Build.MANUFACTURER.replaceFirstChar { it.uppercase() }
}
