// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Where the person is: the screens on their way back to the first one, and the sheets over them.

package to.kala.reach.ui

import android.net.Uri
import androidx.compose.animation.AnimatedContentTransitionScope
import androidx.compose.animation.EnterTransition
import androidx.compose.animation.ExitTransition
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.isImeVisible
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.VerticalDivider
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.DpSize
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.viewmodel.compose.LocalViewModelStoreOwner
import androidx.navigation.NavBackStackEntry
import androidx.navigation.NavHostController
import androidx.navigation.NavType
import androidx.navigation.compose.NavHost
import androidx.navigation.compose.composable
import androidx.navigation.compose.currentBackStackEntryAsState
import androidx.navigation.compose.rememberNavController
import androidx.navigation.createGraph
import androidx.navigation.navArgument
import to.kala.reach.R
import to.kala.reach.design.KalaButton
import to.kala.reach.design.KalaTheme
import to.kala.reach.design.LocalReducedMotion
import to.kala.reach.design.Motion
import to.kala.reach.design.Space
import to.kala.reach.design.Type
import to.kala.reach.design.Wordmark
import to.kala.reach.design.kala
import to.kala.reach.model.AppModel
import to.kala.reach.model.Go
import to.kala.reach.model.SessionRef
import to.kala.reach.model.offerIfNew
import to.kala.reach.push.Notifications
import to.kala.reach.ui.account.AccountScreen
import to.kala.reach.ui.account.JoinSheet
import to.kala.reach.ui.asks.NeedsYouHost
import to.kala.reach.ui.files.FileScreen
import to.kala.reach.ui.home.HomeScreen
import to.kala.reach.ui.home.MachineScreen
import to.kala.reach.ui.home.NewSessionSheet
import to.kala.reach.ui.pair.PairScreen
import to.kala.reach.ui.session.SessionScreen
import to.kala.reach.ui.settings.LicencesScreen
import to.kala.reach.ui.settings.NotificationOffer
import to.kala.reach.ui.web.WebAppScreen
import uniffi.kr_core.MachineLink

private fun enc(s: String) = Uri.encode(s)

private const val SESSION = "session/{machine}/{session}"

private fun NavBackStackEntry.arg(name: String) = arguments?.getString(name).orEmpty()

@OptIn(ExperimentalLayoutApi::class)
@Composable
fun Root(model: AppModel) {
    KalaTheme {
        val nav = rememberNavController()
        val entry by nav.currentBackStackEntryAsState()
        // Two columns need height too: a phone held sideways is wide, but not a tablet.
        val window = with(LocalDensity.current) { LocalWindowInfo.current.containerSize.let { DpSize(it.width.toDp(), it.height.toDp()) } }
        // With no machine there is no list to choose from, so the welcome has the whole screen.
        val wide = window.width >= 840.dp && window.height >= 480.dp && model.hasMachines
        // A program that asks a terminal for its colours is told what this phone draws.
        val dark = kala.dark
        LaunchedEffect(dark) { model.core.appearance(dark) }

        LaunchedEffect(nav) { for (go in model.gone) follow(model, nav, go) }
        // The offer of notifications, again, if the app ended before the person answered it.
        val home = entry?.destination?.route == "home"
        LaunchedEffect(home, model.hasMachines) {
            if (home && model.hasMachines && !model.prefs.askedNotifications) model.offerNotifications = true
        }
        LaunchedEffect(entry) {
            model.look(entry?.session())
        }
        // What the account has to say waited for the question of a tapped notification.
        LaunchedEffect(model.openedAsk == null) { if (model.openedAsk == null) model.offerIfNew() }

        Surface(Modifier.fillMaxSize(), color = kala.ground, contentColor = kala.ink) {
            // The screens stay where they are when a turn or an unfolding adds the column beside them.
            Row(Modifier.fillMaxSize()) {
                if (wide) {
                    Box(Modifier.width(400.dp).fillMaxHeight()) { HomeScreen(model) }
                    VerticalDivider(color = kala.lineSoft)
                }
                Box(Modifier.weight(1f)) { Screens(model, nav, wide) }
            }
        }

        val route = entry?.destination?.route.orEmpty()
        // An offer to add something waits for what needs an answer, for the typing and for other sheets.
        val calm = model.asksToKeep.isEmpty() && model.openedAsk == null && !WindowInsets.isImeVisible && !route.startsWith("pair") &&
            model.newSession == null && !model.offerNotifications
        val join = model.join?.takeIf { !it.offered || calm }
        // No sheet rises over the keyboard, nor over a file or a page that was opened to be looked at:
        // it comes once that is closed. One that is up stays while its own field is typed into. The offer
        // of notifications is answered first too: the two would lie on each other.
        val looking = route.startsWith("file?") || route.startsWith("web/")
        val mayRise = !route.startsWith("pair") && join == null && !WindowInsets.isImeVisible && !looking
        if (!route.startsWith("pair") && join == null && !model.arriving) {
            NeedsYouHost(model, mayRise && !model.offerNotifications)
        }
        // What rises here by itself needs no banner of the system over it.
        val shown = if (mayRise && model.openedAsk == null) {
            model.machines.filter { it.link == MachineLink.Connected }.map { it.machine.id }.toSet()
        } else emptySet()
        LifecycleResumeEffect(shown) {
            Notifications.inApp = shown
            onPauseOrDispose { Notifications.inApp = emptySet() }
        }
        val looked = model.onScreen?.takeIf { model.card(it.machine)?.link == MachineLink.Connected }
        LifecycleResumeEffect(looked) {
            Notifications.looked = looked
            onPauseOrDispose { Notifications.looked = null }
        }
        join?.let { JoinSheet(model, it) }
        model.newSession?.let { NewSessionSheet(model, it) }
        if (model.offerNotifications) NotificationOffer(model)
    }
}

@Composable
private fun Screens(model: AppModel, nav: NavHostController, wide: Boolean) {
    // Read inside the destination: a changed graph would lose the way back.
    val beside by rememberUpdatedState(wide)
    val reduced = LocalReducedMotion.current
    val slide = tween<androidx.compose.ui.unit.IntOffset>(Motion.PUSH_MS, easing = Motion.push)
    val fade = tween<Float>(Motion.REDUCED_MS)
    val forward: AnimatedContentTransitionScope<NavBackStackEntry>.() -> EnterTransition =
        { if (reduced) fadeIn(fade) else slideInHorizontally(slide) { it } }
    val under: AnimatedContentTransitionScope<NavBackStackEntry>.() -> ExitTransition =
        { if (reduced) fadeOut(fade) else slideOutHorizontally(slide) { -(it * Motion.UNDER).toInt() } }
    val uncovered: AnimatedContentTransitionScope<NavBackStackEntry>.() -> EnterTransition =
        { if (reduced) fadeIn(fade) else slideInHorizontally(slide) { -(it * Motion.UNDER).toInt() } }
    val away: AnimatedContentTransitionScope<NavBackStackEntry>.() -> ExitTransition =
        { if (reduced) fadeOut(fade) else slideOutHorizontally(slide) { it } }

    val viewModels = checkNotNull(LocalViewModelStoreOwner.current).viewModelStore
    val graph = remember(nav) {
        nav.createGraph("home") {
            composable("home") { if (beside) Nothing() else HomeScreen(model) }
            composable("machine/{machine}") { MachineScreen(model, it.arg("machine")) }
            composable(SESSION) { SessionScreen(model, SessionRef(it.arg("machine"), it.arg("session"))) }
            composable(
                "pair?scan={scan}&link={link}",
                arguments = listOf(
                    navArgument("scan") { type = NavType.BoolType; defaultValue = true },
                    navArgument("link") { type = NavType.StringType; nullable = true; defaultValue = null },
                ),
            ) {
                PairScreen(model, it.arguments?.getBoolean("scan") ?: true, it.arguments?.getString("link"))
            }
            composable(
                "web/{machine}/{port}?path={path}",
                arguments = listOf(navArgument("path") { type = NavType.StringType; defaultValue = "" }),
            ) {
                WebAppScreen(model, it.arg("machine"), it.arg("port").toIntOrNull() ?: 0, it.arg("path"))
            }
            composable(
                "file?machine={machine}&path={path}&name={name}&mime={mime}",
            ) {
                FileScreen(model, it.arg("machine"), it.arg("path"), it.arg("name"), it.arg("mime"))
            }
            composable("licences") { LicencesScreen(model) }
            composable("account") { AccountScreen(model) }
        }.also {
            // What the app was opened for is the first page to be drawn, not the one after Machines.
            nav.setViewModelStore(viewModels)
            nav.graph = it
            while (true) {
                val go = model.gone.tryReceive().getOrNull() ?: break
                // The person looks at the page that is drawn in the end, and at none on the way to it.
                if (go != Go.Look) follow(model, nav, go)
            }
        }
    }
    NavHost(
        nav,
        graph,
        modifier = Modifier.fillMaxSize().background(kala.ground),
        enterTransition = forward,
        exitTransition = under,
        popEnterTransition = uncovered,
        popExitTransition = away,
    )
}

/** The session whose page this is. */
private fun NavBackStackEntry.session() =
    if (destination.route == SESSION) SessionRef(arg("machine"), arg("session")) else null

private fun follow(model: AppModel, nav: NavHostController, go: Go) {
    val current = nav.currentBackStackEntry?.destination?.route
    when (go) {
        is Go.Open -> {
            val open = nav.currentBackStackEntry?.session()
            // A tap on a notification of the session that is open: a new page of it would blink.
            if (go.ref == open) {
                model.wantEnd = open
                model.look(open)
                return
            }
            val route = "session/${enc(go.ref.machine)}/${enc(go.ref.session)}"
            // Moving from one session to another keeps the way back as it was.
            nav.navigate(route) {
                if (current == SESSION) popUpTo(SESSION) { inclusive = true }
            }
        }
        is Go.Machine -> nav.navigate("machine/${enc(go.id)}") { launchSingleTop = true }
        is Go.Pair -> nav.navigate("pair?scan=${go.scan}" + (go.link?.let { "&link=${enc(it)}" } ?: "")) {
            launchSingleTop = true
        }
        is Go.Web -> nav.navigate("web/${enc(go.machine)}/${go.port}?path=${enc(go.path)}")
        is Go.File -> nav.navigate(
            "file?machine=${enc(go.machine)}&path=${enc(go.path)}&name=${enc(go.name)}&mime=${enc(go.mime)}")
        Go.Licences -> nav.navigate("licences")
        Go.Account -> nav.navigate("account") { launchSingleTop = true }
        Go.Back -> if (nav.previousBackStackEntry != null) nav.popBackStack()
        Go.Home -> nav.popBackStack(nav.graph.startDestinationId, inclusive = false)
        Go.Look -> nav.currentBackStackEntry?.session()?.let(model::look)
    }
}

/** The detail side of a wide screen before anything is chosen. */
@Composable
private fun Nothing() {
    Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
        Text(stringResource(R.string.pick_a_session), style = Type.secondary, color = kala.inkThird)
    }
}

/** The core couldn't start: say so in one line. */
@Composable
fun Failed(why: String?, again: () -> Unit) {
    KalaTheme {
        Surface(Modifier.fillMaxSize(), color = kala.ground) {
            Column(
                Modifier.fillMaxSize().padding(Space.xl),
                verticalArrangement = Arrangement.spacedBy(Space.m, Alignment.CenterVertically),
                horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                Wordmark()
                Text(why ?: stringResource(R.string.didnt_start), style = Type.body, textAlign = TextAlign.Center)
                KalaButton(stringResource(R.string.try_again), again)
            }
        }
    }
}
