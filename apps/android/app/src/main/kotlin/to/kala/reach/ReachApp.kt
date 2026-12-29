// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.app.Application
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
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
import to.kala.reach.model.WebStores
import to.kala.reach.push.Notifications
import to.kala.reach.push.PushSetup
import to.kala.reach.push.Unanswered

class ReachApp : Application() {
    val prefs by lazy { Prefs(this) }
    val scope = MainScope()
    private var model: AppModel? = null

    /** Whether the core is up. Main thread only. */
    val hasModel get() = model != null
    private var front = false
    private var held = 0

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
     * Somebody who leaves right after pairing still gets notifications: what is left of setting them
     * up is done before the connections close, as far as Android lets an app that is away run on.
     */
    private fun finishPushSetup(model: AppModel) {
        fun unfinished() = PushSetup.busy || model.core.pushBusy()
        if (!unfinished()) return
        val release = hold()
        scope.launch {
            withTimeoutOrNull(20_000) { while (!front && unfinished()) delay(200) }
            release()
        }
    }

    override fun onCreate() {
        super.onCreate()
        CoreFactory.prepare(this)
        Notifications.channels(this)
        Unanswered.report(this)
        WebStores.clearLeft(this, prefs)
        // Copies for messages that were never sent, left by a process that has ended.
        File(cacheDir, "outgoing").deleteRecursively()
    }

    /** The one model of the process, with the core it stands on. Made when the first screen is. */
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
                model.bringBackAll()
                PushSetup.refresh(this@ReachApp, model)
            }

            override fun onStop(owner: LifecycleOwner) {
                front = false
                finishPushSetup(model)
                activate()
            }
        })
        getSystemService(ConnectivityManager::class.java).registerDefaultNetworkCallback(
            object : ConnectivityManager.NetworkCallback() {
                override fun onAvailable(network: Network) = model.core.networkChanged()
                override fun onLost(network: Network) = model.core.networkChanged()
                override fun onLinkPropertiesChanged(network: Network, properties: LinkProperties) =
                    model.core.networkChanged()
            },
        )
    }
}
