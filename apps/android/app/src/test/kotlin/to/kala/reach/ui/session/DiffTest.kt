// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
package to.kala.reach.ui.session

import org.junit.Assert.assertEquals
import org.junit.Test

class DiffTest {
    private fun files(diff: String, under: String = "/w/a.rs") = parse(diff, under).filter { it.mark == 'f' }.map { it.text }

    @Test
    fun each_file_of_a_change_of_several_is_named_above_its_lines() {
        val diff = "--- /w/a.rs\n+++ /w/a.rs\n@@ -1 +1 @@\n-a\n+b\n" +
            "--- /w/b.rs\n+++ /w/b.rs\n@@ -0,0 +1 @@\n+c\n" +
            "--- /etc/hosts\n+++ /dev/null\n@@ -1 +0,0 @@\n-d\n"
        assertEquals(listOf("/w/a.rs", "/w/b.rs", "/etc/hosts"), files(diff))
    }

    @Test
    fun a_hunk_that_says_it_is_shorter_than_it_is_hides_nothing() {
        val diff = "--- a\n+++ a\n@@ -0,0 +1 @@\n+x\n--- b\n+++ b\n+y\n"
        assertEquals(listOf("x", "y"), parse(diff, "a").filter { it.mark == '+' }.map { it.text })
    }

    @Test
    fun one_file_is_named_only_where_nothing_above_the_change_names_it() {
        val diff = "--- /w/a.rs\n+++ /w/a.rs\n@@ -1 +1 @@\n-a\n+b\n@@ -9 +9 @@\n-c\n+d\n"
        assertEquals(emptyList<String>(), files(diff))
        assertEquals(listOf("/w/a.rs"), files(diff, under = "Write anywhere in /w"))
        // An empty file has nothing else to be seen before Allow.
        assertEquals(listOf("/w/a.rs"), files("--- /dev/null\n+++ /w/a.rs\n@@ -0,0 +0,0 @@\n"))
    }
}
