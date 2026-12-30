// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach.push

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class MakersTest {
    @Test
    fun the_makers_that_stop_apps_are_known_however_they_write_themselves() {
        for (name in listOf("Xiaomi", "samsung", "OPPO", "vivo", "HUAWEI", "HONOR", "realme", "OnePlus")) assertTrue(name, stopsApps(name))
        for (name in listOf("Google", "motorola", "Sony", "Nothing", "Fairphone", "")) assertFalse(name, stopsApps(name))
    }
}
