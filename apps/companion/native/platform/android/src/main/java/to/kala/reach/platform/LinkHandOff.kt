package to.kala.reach.platform

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.pm.ApplicationInfo
import android.content.pm.PackageManager
import android.content.pm.ResolveInfo
import android.net.Uri
import android.os.Build

/**
 * What handing a web address to the person's default browser came to.
 *
 * The kinds are fixed. Nothing here passes on an exception's text, an error's string or the address,
 * because each of them names the host.
 */
enum class LinkHandOff(val kind: String) {
    /** The system accepted the start for the default browser. It does not say the page loaded. */
    TAKEN("taken"),

    /**
     * The phone has no single default browser: the probe found none, the system's chooser, or a
     * forward to another profile. The person can act on it, by choosing or installing a browser.
     */
    NO_BROWSER("no_browser"),

    /** The browser found could not be started, or the system refused the start. */
    REFUSED("refused");

    companion object {
        /**
         * The probe names no domain, so only an activity that accepts every web address matches it:
         * that is what a browser is. It is resolved as a start is, with the default-only match, so
         * the application that holds the browser role is the answer.
         */
        private fun probe(): Intent =
            Intent(Intent.ACTION_VIEW, Uri.parse("https://")).addCategory(Intent.CATEGORY_BROWSABLE)

        @Suppress("DEPRECATION")
        private fun resolve(packages: PackageManager, intent: Intent): ResolveInfo? =
            if (Build.VERSION.SDK_INT >= 33) {
                packages.resolveActivity(
                    intent,
                    PackageManager.ResolveInfoFlags.of(PackageManager.MATCH_DEFAULT_ONLY.toLong()),
                )
            } else {
                packages.resolveActivity(intent, PackageManager.MATCH_DEFAULT_ONLY)
            }

        @Suppress("DEPRECATION")
        private fun matches(packages: PackageManager, intent: Intent): List<ResolveInfo> =
            if (Build.VERSION.SDK_INT >= 33) {
                packages.queryIntentActivities(
                    intent,
                    PackageManager.ResolveInfoFlags.of(PackageManager.MATCH_DEFAULT_ONLY.toLong()),
                )
            } else {
                packages.queryIntentActivities(intent, PackageManager.MATCH_DEFAULT_ONLY)
            }

        /**
         * The package of the one concrete, enabled, exported activity that handles all web addresses
         * and that the system would start for one, or null. The system's chooser, a forward to
         * another profile (both live in the package `android`), a suspended application and an
         * activity that the probe does not list are not a browser.
         */
        private fun defaultBrowser(packages: PackageManager): String? {
            val probe = probe()
            val info = resolve(packages, probe)?.activityInfo ?: return null
            val application = info.applicationInfo ?: return null
            if (info.packageName == "android") return null
            if (!info.exported || !info.enabled || !application.enabled) return null
            if ((application.flags and ApplicationInfo.FLAG_SUSPENDED) != 0) return null
            val listed = matches(packages, probe).any {
                it.activityInfo?.packageName == info.packageName && it.activityInfo?.name == info.name
            }
            return if (listed) info.packageName else null
        }

        /**
         * Hands `href` to the default browser: a fresh view intent with the browsable category and the
         * package found, resolved again before the start. The browser is found at every call, since
         * the person can change the default at any time.
         */
        fun toBrowser(activity: Activity, href: String): LinkHandOff {
            val packages = activity.packageManager
            val browser = defaultBrowser(packages) ?: return NO_BROWSER
            val view = Intent(Intent.ACTION_VIEW, Uri.parse(href))
                .addCategory(Intent.CATEGORY_BROWSABLE)
                .setPackage(browser)
            // A browser was found and then could not take the start: that is a failed hand-off, not a
            // phone with no browser.
            if (resolve(packages, view) == null) return REFUSED
            return try {
                activity.startActivity(view)
                TAKEN
            } catch (missing: ActivityNotFoundException) {
                REFUSED
            } catch (denied: SecurityException) {
                REFUSED
            }
        }
    }
}
