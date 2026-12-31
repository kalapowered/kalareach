// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.app.Application
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.os.Handler
import android.os.Looper
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.ProcessLifecycleOwner
import java.io.File
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import to.kala.reach.model.AppModel
import to.kala.reach.model.Prefs
import to.kala.reach.model.Words
import to.kala.reach.push.Notifications
import to.kala.reach.push.PushSetup
import to.kala.reach.push.Unanswered

/** A little longer than the core waits for a computer's answer, so that a failure is still seen. */
private const val AWAY = 25_000L

class ReachApp : Application() {
    val prefs by lazy { Prefs(this) }
    val scope = MainScope()
    private var model: AppModel? = null

    private var front = false
    private var held = 0

    /** Whether the app's own window is up. The question for the unlock that a notification opens is not. */
    var shown = false
        set(value) {
            field = value
            // The app shows by itself what hasn't gone yet, and what has since.
            if (value) Notifications.opened(this)
        }

    /**
     * Keeps the core connected while something runs without a screen, such as an answer from a
     * notification; call what this gives when it is over. Main thread only.
     */
    fun hold(): () -> Unit {
        held++
        activate()
        var released = false
        return {
            if (!released) {
                released = true
                held--
                activate()
            }
        }
    }

    private fun activate() {
        model?.core?.active(front || held > 0)
    }

    /**
     * What is on its way when the app is left gets a little time to arrive, as far as Android lets an
     * app that is away run on: setting up notifications, so that somebody who leaves right after
     * pairing still gets them, and an answer or a message. What hasn't arrived by then is said in a
     * notification, or it would be lost without a word.
     */
    private fun leave(model: AppModel) {
        val answers = model.answersOnTheWay()
        // Read once: what fails a moment later is then still among them, and is said.
        val waiting = model.core.unconfirmed().filter { it.failed == null }.mapTo(HashSet()) { it.id }
        fun messages() = model.core.unconfirmed().filter { it.id in waiting }
        fun unfinished() = PushSetup.busy || model.core.pushBusy() || model.answersOnTheWay().isNotEmpty() ||
            messages().any { it.failed == null }
        if (answers.isEmpty() && waiting.isEmpty() && !PushSetup.busy && !model.core.pushBusy()) return
        val release = hold()
        scope.launch {
            withTimeoutOrNull(AWAY) { while (!front && unfinished()) delay(200) }
            if (!front) {
                for (open in answers) {
                    val why = model.notThrough(open.id, getString(R.string.answer_unconfirmed_closed)) ?: continue
                    val title = getString(R.string.program_on, open.ask.appName, open.machine.name)
                    Notifications.notThrough(this@ReachApp, open, title, why)
                }
                for (message in messages()) {
                    // That it still waits is said once. That it has failed since is news.
                    if (message.failed == null && Notifications.told(this@ReachApp, message.id)) continue
                    val card = model.card(message.machine) ?: continue
                    val session = card.sessions.firstOrNull { it.id == message.session }
                    val title = session?.let { getString(R.string.program_on, Words.name(resources, it), card.machine.name) }
                        ?: card.machine.name
                    val words = message.failed?.text
                        ?: getString(if (message.sent) R.string.message_unconfirmed else R.string.message_waiting)
                    Notifications.notSent(this@ReachApp, message, title, words)
                }
            }
            release()
        }
    }

    override fun onCreate() {
        super.onCreate()
        CoreFactory.prepare(this)
        Notifications.channels(this)
        Unanswered.report(this)
        // Copies for messages that were never sent, left by a process that has ended.
        File(cacheDir, "outgoing").deleteRecursively()
    }

    /**
     * The one model of the process, with the core it stands on. Made when the first screen is, or
     * the first tap on a notification.
     */
    fun model(fake: String?): AppModel = model ?: AppModel(this, CoreFactory.create(this, fake), prefs, scope).also { made ->
        model = made
        follow(made)
        activate()
    }

    private fun follow(model: AppModel) {
        ProcessLifecycleOwner.get().lifecycle.addObserver(object : DefaultLifecycleObserver {
            override fun onStart(owner: LifecycleOwner) {
                front = true
                activate()
                if (!model.picking) model.backFromPage()
                PushSetup.refresh(this@ReachApp, model)
            }

            override fun onStop(owner: LifecycleOwner) {
                front = false
                leave(model)
                activate()
            }
        })
        val networks = getSystemService(ConnectivityManager::class.java)
        val main = Handler(Looper.getMainLooper())
        val offline = Runnable { model.core.networkChanged(false) }
        networks.registerDefaultNetworkCallback(
            object : ConnectivityManager.NetworkCallback() {
                override fun onAvailable(network: Network) = online()
                override fun onLinkPropertiesChanged(network: Network, properties: LinkProperties) = online()

                // From Wi-Fi to mobile data the one goes a moment before the other comes.
                override fun onLost(network: Network) {
                    main.postDelayed(offline, 500)
                }

                private fun online() {
                    main.removeCallbacks(offline)
                    model.core.networkChanged(true)
                }
            },
            main,
        )
        // Nothing is called for a phone that has no network from the start.
        if (networks.activeNetwork == null) offline.run()
    }
}
