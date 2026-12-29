// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The first screen: my machines with what runs on each, and Settings.

package to.kala.reach.ui.home

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.Computer
import androidx.compose.material.icons.rounded.Tune
import androidx.compose.material3.ExtendedFloatingActionButton
import androidx.compose.material3.Icon
import androidx.compose.material3.Scaffold
import androidx.compose.material3.ShortNavigationBar
import androidx.compose.material3.ShortNavigationBarItem
import androidx.compose.material3.ShortNavigationBarItemDefaults
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import to.kala.reach.R
import to.kala.reach.design.kala
import to.kala.reach.model.AppModel
import to.kala.reach.model.NewSession
import to.kala.reach.ui.ProblemLine
import to.kala.reach.ui.first.WelcomeScreen
import to.kala.reach.ui.settings.SettingsScreen

@Composable
fun HomeScreen(model: AppModel) {
    if (!model.hasMachines) {
        WelcomeScreen(model)
        return
    }
    val p = kala
    val tab = model.homeTab
    val colors = ShortNavigationBarItemDefaults.colors(
        selectedIconColor = p.sageText, selectedTextColorTopIconPosition = p.sageText, selectedIndicatorColor = p.sageTint,
        unselectedIconColor = p.inkSecond, unselectedTextColor = p.inkSecond,
    )
    Scaffold(
        containerColor = p.ground,
        bottomBar = {
            Column {
                ProblemLine(model)
                // The short bar: small, and low on the screen.
                ShortNavigationBar(containerColor = p.ground) {
                    ShortNavigationBarItem(
                        tab == 0, { model.homeTab = 0 }, { Icon(Icons.Rounded.Computer, null) },
                        label = { Text(stringResource(R.string.machines)) }, colors = colors,
                        modifier = Modifier.testTag("tab-machines"),
                    )
                    ShortNavigationBarItem(
                        tab == 1, { model.homeTab = 1 }, { Icon(Icons.Rounded.Tune, null) },
                        label = { Text(stringResource(R.string.settings)) }, colors = colors,
                        modifier = Modifier.testTag("tab-settings"),
                    )
                }
            }
        },
        floatingActionButton = {
            if (tab == 0) {
                ExtendedFloatingActionButton(
                    onClick = {
                        val only = model.machines.singleOrNull()?.machine?.id
                        model.newSession = NewSession(only)
                    },
                    // The button's words are left out for screen readers: the icon carries them.
                    icon = { Icon(Icons.Rounded.Add, stringResource(R.string.new_session)) },
                    text = { Text(stringResource(R.string.new_session)) },
                    containerColor = p.sage,
                    contentColor = p.onSage,
                    modifier = Modifier.testTag("new-session"),
                )
            }
        },
    ) { padding ->
        val content = Modifier.fillMaxSize().padding(padding)
        if (tab == 0) MachinesList(model, content) else SettingsScreen(model, content)
    }
}
