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
    fun one_file_is_named_only_where_nothing_above_the_change_names_it() {
        val diff = "--- /w/a.rs\n+++ /w/a.rs\n@@ -1 +1 @@\n-a\n+b\n@@ -9 +9 @@\n-c\n+d\n"
        assertEquals(emptyList<String>(), files(diff))
        assertEquals(listOf("/w/a.rs"), files(diff, under = "Write anywhere in /w"))
    }
}
