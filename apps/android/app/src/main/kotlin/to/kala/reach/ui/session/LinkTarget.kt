// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Where a tapped link leads: to the web, to a file on the computer, or nowhere. Agents write their
// files as links in many forms.

package to.kala.reach.ui.session

internal sealed interface LinkTarget {
    data class Web(val url: String) : LinkTarget
    data class OnComputer(val path: String) : LinkTarget {
        val name get() = path.trimEnd('/', '\\').substringAfterLast('/').substringAfterLast('\\')
    }
    data object Nowhere : LinkTarget
}

/** Two letters or more, so that a Windows drive is none. */
private val SCHEME = Regex("^[A-Za-z][A-Za-z0-9+.-]+:")

/** What an app of the phone would take, also where a number follows the colon. */
private val FOR_APPS = Regex("^(mailto|tel|sms|geo|data|intent|market|javascript):", RegexOption.IGNORE_CASE)

/** A line, or lines, named after a file: ":12", ":12:5", "#L12", "#L12C3-L14C9". */
private val PLACE = Regex("""(?:(?::\d+){1,2}|#L\d+(?:C\d+)?(?:-L?\d+(?:C\d+)?)?)$""")

/** An anchor or a query. One with a dot in it is taken for a part of the name, as in "C#.md". */
private val AFTER = Regex("""[#?][^/\\.#?]*$""")

private val ON_ITSELF = Regex("""^(?:localhost|127\.0\.0\.1):\d""")
private val DRIVE = Regex("""^[A-Za-z]:[\\/]""")
private val ESCAPED = Regex("(?:%[0-9A-Fa-f]{2})+")

/** [folder] is the session's, for a path that is written from there. */
internal fun linkTarget(link: String, folder: String?): LinkTarget {
    if (link.startsWith("http://", true) || link.startsWith("https://", true)) return LinkTarget.Web(link)
    if (ON_ITSELF.containsMatchIn(link)) return LinkTarget.Web("http://$link")
    if (FOR_APPS.containsMatchIn(link)) return LinkTarget.Nowhere
    var path = link.trim()
    if (path.startsWith("file:", true)) {
        path = path.substring(5)
        // "file://host/path": the host is the computer itself.
        if (path.startsWith("//")) path = "/" + path.substring(2).substringAfter('/')
    }
    path = AFTER.replace(PLACE.replace(path, ""), "")
    if (path.isEmpty() || path.startsWith("#") || SCHEME.containsMatchIn(path)) return LinkTarget.Nowhere
    path = ESCAPED.replace(path) { escaped ->
        val bytes = escaped.value.split('%').drop(1).map { it.toInt(16).toByte() }
        bytes.toByteArray().toString(Charsets.UTF_8)
    }
    // "/C:/Users/sam" is how a Windows path stands in an address.
    if (path.startsWith("/") && DRIVE.containsMatchIn(path.substring(1))) path = path.substring(1)
    val whole = path.startsWith("/") || path.startsWith("~/") || path.startsWith("\\\\") || DRIVE.containsMatchIn(path)
    if (whole) return LinkTarget.OnComputer(path)
    if (folder.isNullOrEmpty()) return LinkTarget.Nowhere
    return LinkTarget.OnComputer(folder.trimEnd('/', '\\') + "/" + path.removePrefix("./"))
}
