// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Phones whose maker stops apps in the background: a push then starts nothing, and only a switch in
// the phone's own settings helps.

package to.kala.reach.push

import android.content.ActivityNotFoundException
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.provider.Settings

/** The makers known for it, as `Build.MANUFACTURER` names them. */
private val STOPPING = setOf("xiaomi", "redmi", "poco", "samsung", "oppo", "realme", "oneplus", "vivo", "huawei", "honor")

/** Xiaomi's own list of the apps that may start by themselves, which the app's page does not show. */
private val AUTOSTART = setOf("xiaomi", "redmi", "poco")

internal fun stopsApps(manufacturer: String) = manufacturer.lowercase() in STOPPING

/** Opens the page of the phone's settings where that switch is, or else the app's own page. */
fun openMakerPage(context: Context, manufacturer: String) {
    if (manufacturer.lowercase() in AUTOSTART) {
        val autostart = Intent().setComponent(
            ComponentName("com.miui.securitycenter", "com.miui.permcenter.autostart.AutoStartManagementActivity"))
        try {
            return context.startActivity(autostart)
        } catch (_: ActivityNotFoundException) {
        } catch (_: SecurityException) {
        }
    }
    context.startActivity(
        Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", context.packageName, null)))
}
