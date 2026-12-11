package to.kala.reach.platform

import android.app.Activity
import android.content.Intent
import android.content.IntentFilter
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
     * The phone has no single browser to hand an address to: the system found none, offers a
     * chooser or a forward to another profile, the activity it found cannot be used (not exported,
     * disabled, suspended, or not among the matching activities), or the only match takes one site
     * only or some web addresses and not every one. The person can act on it, by choosing or
     * installing a browser.
     */
    NO_BROWSER("no_browser"),

    /**
     * The browser found could not take this address, the system refused the start, or anything else
     * went wrong on the way.
     */
    REFUSED("refused");

    companion object {
        /**
         * The probe names no host, so only an activity that accepts web addresses without naming one
         * matches it. It is resolved as a start is, with the default-only match, so the application
         * that holds the browser role is the answer.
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

        /**
         * The activities that match, each with the filter that matched: the system leaves the filter
         * out unless it is asked for.
         */
        @Suppress("DEPRECATION")
        private fun matches(packages: PackageManager, intent: Intent): List<ResolveInfo> {
            val flags = PackageManager.MATCH_DEFAULT_ONLY or PackageManager.GET_RESOLVED_FILTER
            return if (Build.VERSION.SDK_INT >= 33) {
                packages.queryIntentActivities(
                    intent,
                    PackageManager.ResolveInfoFlags.of(flags.toLong()),
                )
            } else {
                packages.queryIntentActivities(intent, flags)
            }
        }

        /**
         * Whether a filter takes every web address, which is what the system marks as a browser's:
         * it views web data, is browsable, names `https`, and names no host. The system keeps this
         * rule in a method that is not part of the public interface; the same test is written here
         * from the filter's public readers, with `https` required because that is what is handed
         * over. A browser's filter may name other schemes beside the web's.
         */
        private fun takesEveryWebAddress(filter: IntentFilter?): Boolean =
            filter != null &&
                filter.hasAction(Intent.ACTION_VIEW) &&
                filter.hasCategory(Intent.CATEGORY_BROWSABLE) &&
                filter.hasDataScheme("https") &&
                filter.countDataAuthorities() == 0

        /**
         * What the system chooses for an intent, read once into plain values for [judge], or null
         * when it chooses nothing. The system's answer can be the resolver or the chooser, which the
         * list of matching activities never holds, so the chosen activity must also be in that list.
         */
        private fun choose(packages: PackageManager, intent: Intent): Chosen? {
            val result = resolve(packages, intent) ?: return null
            val info = result.activityInfo ?: return null
            val application = info.applicationInfo ?: return null
            val packageName = info.packageName ?: return null
            val name = info.name ?: return null
            val listing = matches(packages, intent).filter {
                it.activityInfo?.packageName == packageName && it.activityInfo?.name == name
            }
            // The profile forwarder is also told apart by its package; the call is from API 30.
            val forwarder =
                if (Build.VERSION.SDK_INT >= 30) result.isCrossProfileIntentForwarderActivity() else false
            return Chosen(
                packageName = packageName,
                activity = name,
                exported = info.exported,
                enabled = info.enabled && application.enabled,
                suspended = (application.flags and ApplicationInfo.FLAG_SUSPENDED) != 0,
                forwarder = forwarder,
                listed = listing.isNotEmpty(),
                everyWebAddress = listing.any { takesEveryWebAddress(it.filter) },
            )
        }

        /** What the system chose, when [judge] finds it a browser for what is asked, or null. */
        private fun browserOf(chosen: Chosen?, wanted: String?): Chosen? =
            chosen?.takeIf { judge(it, wanted) == Judgement.BROWSER }

        private fun handOver(activity: Activity, href: String): LinkHandOff {
            val packages = activity.packageManager
            // The browser is found at every call, since the person can change the default at any time.
            val browser = browserOf(choose(packages, probe()), null) ?: return NO_BROWSER
            val view = Intent(Intent.ACTION_VIEW, Uri.parse(href))
                .addCategory(Intent.CATEGORY_BROWSABLE)
                .setPackage(browser.packageName)
            // The browser was found, and now it must take this address: a browser that cannot is a
            // failed hand-off, not a phone with no browser.
            val target = browserOf(choose(packages, view), browser.packageName) ?: return REFUSED
            // The start names the activity that was checked, so it chooses nothing of its own.
            activity.startActivity(view.setClassName(target.packageName, target.activity))
            return TAKEN
        }

        /**
         * Hands `href` to the default browser: found by a probe that must show the system's mark of
         * a browser, then a fresh view intent with the browsable category, the retained address and
         * that package, resolved again and checked before the start. Whatever goes wrong, from the
         * first look to the start, is [REFUSED] and nothing reaches the application's own thread.
         */
        fun toBrowser(activity: Activity, href: String): LinkHandOff =
            try {
                handOver(activity, href)
            } catch (failure: RuntimeException) {
                // Nothing of the exception is kept: its text can name the host.
                REFUSED
            }
    }
}

/**
 * What the system chose for an intent, as plain values: the activity, and what the system says of
 * it and of its application.
 */
internal data class Chosen(
    val packageName: String,
    val activity: String,
    val exported: Boolean,
    /** The activity and its application are both enabled. */
    val enabled: Boolean,
    val suspended: Boolean,
    /** The system's forward to another profile. */
    val forwarder: Boolean,
    /** The activity is among the activities that match the intent. */
    val listed: Boolean,
    /** A filter of the activity that matches the intent is the system's mark of a browser. */
    val everyWebAddress: Boolean,
)

/** The package the system's own resolver, chooser and profile forwarder belong to. */
private const val SYSTEM_PACKAGE = "android"

/** Why the system's choice is, or is not, a concrete browser activity. */
internal enum class Judgement {
    BROWSER,
    NONE,
    CHOOSER,
    FORWARDER,
    ELSEWHERE,
    UNUSABLE,
    ONE_SITE,
}

/**
 * The one decision of the hand-off, from the fields that it reads and nothing else. `wanted` is
 * null for the probe, which may find any package and must show the mark of a browser; it is the
 * browser's package for the second resolution, which must stay in that package and need not show
 * the mark, since the address names a host.
 */
internal fun judge(chosen: Chosen?, wanted: String?): Judgement = when {
    chosen == null -> Judgement.NONE
    chosen.forwarder -> Judgement.FORWARDER
    chosen.packageName == SYSTEM_PACKAGE -> Judgement.CHOOSER
    wanted != null && chosen.packageName != wanted -> Judgement.ELSEWHERE
    !chosen.exported || !chosen.enabled || chosen.suspended || !chosen.listed -> Judgement.UNUSABLE
    wanted == null && !chosen.everyWebAddress -> Judgement.ONE_SITE
    else -> Judgement.BROWSER
}
