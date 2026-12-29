// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.app.Application
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.ProcessLifecycleOwner
import kotlinx.coroutines.MainScope
import to.kala.reach.model.AppModel
import to.kala.reach.model.Prefs
import to.kala.reach.push.Notifications
import to.kala.reach.push.PushSetup

class ReachApp : Application() {
    val prefs by lazy { Prefs(this) }
    val scope = MainScope()
    private var model: AppModel? = null

    override fun onCreate() {
        super.onCreate()
        CoreFactory.prepare(this)
        Notifications.channels(this)
    }

    /** The one model of the process, with the core it stands on. Made when the first screen is. */
    fun model(fake: String?): AppModel = model ?: AppModel(this, CoreFactory.create(this, fake), prefs, scope).also { made ->
        model = made
        follow(made)
    }

    private fun follow(model: AppModel) {
        ProcessLifecycleOwner.get().lifecycle.addObserver(object : DefaultLifecycleObserver {
            override fun onStart(owner: LifecycleOwner) {
                model.core.active(true)
                model.bringBackAll()
                PushSetup.refresh(this@ReachApp, model)
            }

            override fun onStop(owner: LifecycleOwner) = model.core.active(false)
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
