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
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.NavigationBarItemDefaults
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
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
    var tab by rememberSaveable { mutableIntStateOf(0) }
    val colors = NavigationBarItemDefaults.colors(
        selectedIconColor = p.sageText, selectedTextColor = p.sageText, indicatorColor = p.sageTint,
        unselectedIconColor = p.inkSecond, unselectedTextColor = p.inkSecond,
    )
    Scaffold(
        containerColor = p.ground,
        bottomBar = {
            Column {
                ProblemLine(model)
                NavigationBar(containerColor = p.ground, tonalElevation = androidx.compose.ui.unit.Dp(0f)) {
                    NavigationBarItem(
                        tab == 0, { tab = 0 }, { Icon(Icons.Rounded.Computer, null) },
                        label = { Text(stringResource(R.string.machines)) }, colors = colors,
                        modifier = Modifier.testTag("tab-machines"),
                    )
                    NavigationBarItem(
                        tab == 1, { tab = 1 }, { Icon(Icons.Rounded.Tune, null) },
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
                    icon = { Icon(Icons.Rounded.Add, null) },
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
