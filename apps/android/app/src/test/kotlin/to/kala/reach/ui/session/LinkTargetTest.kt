// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach.ui.session

import org.junit.Assert.assertEquals
import org.junit.Test

class LinkTargetTest {
    private fun file(link: String, folder: String? = "/home/sam/shop") =
        (linkTarget(link, folder) as? LinkTarget.OnComputer)?.path

    @Test
    fun aFileLinkAsAgentsWriteItNamesTheFile() {
        for (link in listOf("/tmp/x/calc.py", "/tmp/x/calc.py:12", "/tmp/x/calc.py:12:5", "/tmp/x/calc.py#L12",
            "/tmp/x/calc.py#L12C3-L14C9", "file:///tmp/x/calc.py", "file://localhost/tmp/x/calc.py#L1")) {
            assertEquals(link, "/tmp/x/calc.py", file(link))
        }
        assertEquals("/home/sam/shop/src/app.ts", file("src/app.ts:42"))
        assertEquals("/home/sam/shop/README.md", file("README.md#usage"))
        assertEquals("/home/sam/shop/README.md", file("README.md?plain=1"))
        assertEquals("/tmp/notes/C#.md", file("/tmp/notes/C#.md"))
        assertEquals("/home/sam/shop/Makefile", file("./Makefile:3"))
        assertEquals("/abs/My Project/Über.md", file("/abs/My%20Project/%C3%9Cber.md:3"))
        assertEquals("/abs/My Project/My Report.md", file("/abs/My Project/My Report.md:3"))
        assertEquals("~/notes/100%.txt", file("~/notes/100%.txt"))
        assertEquals("C:/Users/sam/app.py", file("/C:/Users/sam/app.py:7", "C:\\Users\\sam"))
        assertEquals("C:\\Users\\sam\\app.py", file("C:\\Users\\sam\\app.py", "C:\\Users\\sam"))
        assertEquals("C:\\Users\\sam/src/app.py", file("src/app.py", "C:\\Users\\sam"))
        assertEquals("app.py", (linkTarget("/a/b/app.py", null) as LinkTarget.OnComputer).name)
    }

    @Test
    fun aWebLinkStaysOneAndNothingElseOpens() {
        assertEquals(LinkTarget.Web("https://example.com/a:12"), linkTarget("https://example.com/a:12", "/x"))
        assertEquals(LinkTarget.Web("http://localhost:5173/help"), linkTarget("localhost:5173/help", "/x"))
        for (link in listOf("mailto:sam@example.com", "tel:12345", "ssh://host/x", "vscode://file/x", "#install", "")) {
            assertEquals(link, LinkTarget.Nowhere, linkTarget(link, "/x"))
        }
        assertEquals(LinkTarget.Nowhere, linkTarget("src/app.ts", null))
    }
}
