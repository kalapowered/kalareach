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
        assertEquals(listOf("/w/a.rs"), files(diff, under = "/w"))
        // An empty file has nothing else to be seen before Allow.
        assertEquals(listOf("/w/a.rs"), files("--- /dev/null\n+++ /w/a.rs\n@@ -0,0 +0,0 @@\n"))
    }

    @Test
    fun a_file_that_moved_says_both_names() {
        val diff = "--- /w/a\n+++ /w/a\n@@ -0,0 +1 @@\n+x\n--- /w/b\n+++ /w/c\n@@ -0,0 +0,0 @@\n"
        assertEquals(listOf("/w/a", "/w/b -> /w/c"), files(diff))
        assertEquals(listOf("src/a.rs"), files("diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1 @@\n-a\n+b\n"))
    }

    @Test
    fun a_name_that_only_ends_alike_names_no_file() {
        val diff = "--- a.rs\n+++ a.rs\n@@ -1 +1 @@\n-a\n+b\n"
        assertEquals(listOf("a.rs"), files(diff, under = "/w/data.rs"))
        assertEquals(emptyList<String>(), files(diff, under = "/w/a.rs"))
    }

    @Test
    fun the_line_that_begins_a_file_is_no_line_of_the_one_before() {
        val line = "=".repeat(67)
        val diff = "Index: a\n$line\n--- a\n+++ a\n@@ -1 +1 @@\n-a\n+b\nIndex: b\n$line\n--- b\n+++ b\n@@ -1 +1 @@\n-c\n+d\n"
        assertEquals(listOf("a", "a", "b", "b", "c", "d"), parse(diff, "").map { it.text })
    }
}
