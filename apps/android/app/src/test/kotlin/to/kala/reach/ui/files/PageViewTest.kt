// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach.ui.files

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PageViewTest {
    private fun policyFollows(before: String, after: String = "<p>x</p>") {
        val page = shut(before + after)
        assertTrue(page, page.startsWith("$before<meta http-equiv=\"x-dns-prefetch-control\""))
    }

    @Test
    fun thePolicyStandsAfterTheDoctypeAndBeforeAllElse() {
        policyFollows("<!DOCTYPE html>")
        policyFollows("\uFEFF <!-- one --><!-- two -->\n<!doctype html>")
        policyFollows("<?xml version=\"1.0\"?><!doctype html>")
        policyFollows("", "<!-- no doctype -->".repeat(60) + "<p>x</p>")
        // The parser ends this comment at once, so what follows is the page and not a comment.
        policyFollows("", "<!--><video src=\"https://example.com/a\"></video><!-- --><!doctype html>")
    }

    @Test
    fun nothingThatReachesAheadKeepsItsName() {
        val page = shut("<head><link rel=\"preconnect\" href=\"https://a.example/>\"><li<link>nk rel=dns-prefetch></head>" +
            "<body><iframe src=x></iframe><embed src=y></body>")
        assertFalse(page, Regex("<(link|iframe|embed)\\b").containsMatchIn(page.replace("<x-", "<x_")))
        assertFalse(page, "preconnect" in page)
    }

    // Windows PowerShell 5.1 writes a report as UTF-16 with a mark in front.
    @Test fun aWideFileIsReadAsItsWords() {
        val page = "<p>Über 2</p>"
        assertEquals(page, words(byteArrayOf(-1, -2) + page.toByteArray(Charsets.UTF_16LE)))
        assertEquals(page, words(byteArrayOf(-2, -1) + page.toByteArray(Charsets.UTF_16BE)))
        assertEquals(page, words(page.toByteArray()))
    }
}
