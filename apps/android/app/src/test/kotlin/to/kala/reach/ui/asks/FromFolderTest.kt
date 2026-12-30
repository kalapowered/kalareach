// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach.ui.asks

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class FromFolderTest {
    @Test
    fun aFileInTheSessionsFolderIsNamedFromThatFolderOn() {
        assertEquals("proj/.env", fromFolder("/home/sam/proj/.env", "/home/sam/proj", "/home/sam", windows = false))
        assertEquals("proj/src/a.ts", fromFolder("/home/sam/proj/src/a.ts", "/home/sam/proj/", "/home/sam", windows = false))
        assertEquals("~/.bashrc", fromFolder("/home/sam/.bashrc", "/home/sam", "/home/sam", windows = false))
        assertEquals("proj\\src\\a.ts", fromFolder("C:\\Users\\sam\\proj\\src\\a.ts", "C:\\Users\\sam\\proj", "C:\\Users\\sam", windows = true))
    }

    @Test
    fun anythingElseStaysAsItCame() {
        assertNull(fromFolder("/home/sam/projects/.env", "/home/sam/proj", "/home/sam", windows = false))
        assertNull(fromFolder("/etc/hosts", "/home/sam/proj", "/home/sam", windows = false))
        assertNull(fromFolder("/home/sam/proj\\config", "/home/sam/proj", "/home/sam", windows = false))
        assertNull(fromFolder("/home/sam/proj", "/home/sam/proj", "/home/sam", windows = false))
    }
}
