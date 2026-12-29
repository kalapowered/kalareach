// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
package to.kala.reach.ui.session

import org.junit.Assert.assertEquals
import org.junit.Test

class DiffTest {
    private fun files(diff: String) = parse(diff).filter { it.mark == 'f' }.map { it.text }

    @Test
    fun each_file_of_a_change_of_several_is_named_above_its_lines() {
        val diff = "--- /w/a.rs\n+++ /w/a.rs\n@@ -1 +1 @@\n-a\n+b\n" +
            "--- /w/b.rs\n+++ /w/b.rs\n@@ -0,0 +1 @@\n+c\n" +
            "--- /etc/hosts\n+++ /dev/null\n@@ -1 +0,0 @@\n-d\n"
        assertEquals(listOf("/w/a.rs", "/w/b.rs", "/etc/hosts"), files(diff))
    }

    @Test
    fun a_change_of_one_file_names_none() {
        assertEquals(emptyList<String>(), files("--- /w/a.rs\n+++ /w/a.rs\n@@ -1 +1 @@\n-a\n+b\n@@ -9 +9 @@\n-c\n+d\n"))
    }
}
