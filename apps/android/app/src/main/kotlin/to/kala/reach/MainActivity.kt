// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

package to.kala.reach

import android.app.KeyguardManager
import android.content.Intent
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.enableEdgeToEdge
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.platform.ComposeView
import to.kala.reach.brand.Brand
import to.kala.reach.model.AppModel
import to.kala.reach.model.Go
import to.kala.reach.model.SessionRef
import to.kala.reach.model.UnsentFile
import to.kala.reach.model.WantedAsk
import to.kala.reach.model.askAgain
import to.kala.reach.model.offerIfNew
import to.kala.reach.design.LocalArrival
import to.kala.reach.ui.Root
import to.kala.reach.ui.Failed
import to.kala.reach.ui.terminal.KeysFirst
import to.kala.reach.model.troubleWords

class MainActivity : ComponentActivity() {
    private var model by mutableStateOf<AppModel?>(null)
    private var failed by mutableStateOf<Throwable?>(null)

    private var fake: String? = null

    /** What the app was opened with, until there is a model to do it. */
    private var asked: Intent? = null

    /** Not with a stand-in for the core: its sessions come and go with each run. */
    private val unsent by lazy { if (fake == null) UnsentFile(this) else null }

    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        // Nothing of another app's is drawn over Allow.
        window.setHideOverlayWindows(true)
        // The navigation library follows a link that comes with the intent by itself, to any screen
        // and with any argument, and any app on the phone can send one. Only handle() reads it.
        if (savedInstanceState == null) asked = intent
        fake = intent.getStringExtra("fake")
        intent = Intent(this, MainActivity::class.java)
        screens = ComposeView(this).apply {
            setContent {
                val model = model
                if (model != null) {
                    CompositionLocalProvider(LocalArrival provides model.arrival) { Root(model) }
                } else {
                    Failed(failed?.let(::troubleWords), ::begin)
                }
            }
        }
        page = KeysFirst(this)
        setContentView(page)
        window.setBackgroundDrawableResource(R.drawable.start)
        begin()
    }

    private lateinit var page: KeysFirst
    private lateinit var screens: ComposeView

    /** Which start this is; none while the activity is stopped. */
    private var start: Any? = null

    /**
     * Fills the window once its start picture is out. Android waits a second for a window's first
     * frame and then shows it black, and a busy phone can need longer for a whole page. A stop takes
     * the window's surface away, and right after an unlock Android 17 stops the app and starts it
     * again: only a frame of the present start counts.
     */
    private fun fillOnceDrawn() {
        val now = Any()
        start = now
        val fill = Runnable { if (start === now) fill() }
        page.viewTreeObserver.registerFrameCommitCallback { page.post(fill) }
        page.invalidate()
        // Rather a black moment than a picture that stays.
        page.postDelayed(fill, 3_000)
    }

    private fun fill() {
        if (screens.parent != null) return
        page.addView(screens)
        window.setBackgroundDrawableResource(R.color.ground)
        // Its theme says see-through only so that the system shows no picture of its own.
        if (resources.getBoolean(R.bool.no_start_picture)) setTranslucent(false)
    }

    private fun begin() {
        if (model != null) return
        runCatching { (application as ReachApp).model(fake) }.onSuccess { model = it }.onFailure { failed = it }
        val model = model ?: return
        // Before any screen, which may open a session. A copy of another shape, from another version of
        // the app, is no reason not to open.
        unsent?.read()?.let { runCatching { model.restore(it) } }
        asked?.let { asked = null; handle(it) }
    }

    override fun onStart() {
        super.onStart()
        (application as ReachApp).shown = true
        if (screens.parent == null) fillOnceDrawn()
        // What the keys are sealed with can be out of reach for a moment, right after the phone was
        // switched on for one.
        begin()
        // What is sent from here on is never brought back by an older copy.
        if (model != null) unsent?.discard()
        if (stoppedSince) follow()
    }

    override fun onStop() {
        start = null
        stoppedSince = true
        super.onStop()
        (application as ReachApp).shown = false
        model?.let { unsent?.write(it.unsent()) }
    }

    /**
     * What came while the phone was still locked. Android 17 then starts the app behind the lock
     * screen, stops it, and starts it again as the lock screen goes. A new page in the first of these
     * starts keeps the app from stopping in time: its window goes when the person already sees it, and
     * is black until the page is there. So the page waits for the second start, or for the focus.
     */
    private var behindLock: Intent? = null
        set(value) {
            field = value
            model?.arriving = value != null
        }
    private var stoppedSince = false

    private fun follow() {
        val intent = behindLock ?: return
        behindLock = null
        if (model == null) asked = intent else handle(intent)
    }

    override fun onDestroy() {
        // The model lives on, and nothing would arrive there any more.
        behindLock = null
        super.onDestroy()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (!hasFocus) return
        follow()
        // What the open session was notified of meanwhile is seen now, and not when the app resumes: the
        // lock screen or the shade may still lie over it then, with an answer that is being typed there.
        // A tapped notification has its page on the way before this.
        model?.go(Go.Look)
    }

    /** The activity has made way for what it asked. */
    private var madeWay = false

    // The camera and the pickers are asked for a result; what else leaves the app is not.
    @Deprecated("Deprecated in Java")
    override fun startActivityForResult(intent: Intent, requestCode: Int, options: Bundle?) {
        if (requestCode >= 0) {
            model?.picking = true
            madeWay = false
        }
        super.startActivityForResult(intent, requestCode, options)
    }

    override fun onPause() {
        madeWay = model?.picking == true
        super.onPause()
    }

    override fun onResume() {
        super.onResume()
        // Back from the camera or the picker. A permission's answer, which opens the camera, resumes
        // the activity before the camera is up.
        if (madeWay) model?.picking = false
        madeWay = false
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        behindLock = intent
        stoppedSince = false
        val locked = getSystemService(KeyguardManager::class.java).isKeyguardLocked
        if (!locked || !resources.getBoolean(R.bool.no_start_picture)) follow()
    }

    private fun handle(intent: Intent) {
        val model = model ?: return
        val link = intent.data?.takeIf { it.scheme == Brand.PAIR_SCHEME }
        val machine = intent.getStringExtra(OPEN_MACHINE)
        val session = intent.getStringExtra(OPEN_SESSION)
        val ask = intent.getStringExtra(OPEN_ASK)
        // The app's own icon brings back what was left, as it was.
        val opens = listOf(OPEN_MACHINE, OPEN_ACCOUNT, OPEN_NEW_PHONE, "kr_joined")
        if (link != null || opens.any(intent::hasExtra)) model.makeWay()
        // A new phone's card rises with the numbers on it. For anything else that happened on the
        // account, its page has it.
        if (intent.getBooleanExtra(OPEN_NEW_PHONE, false) || intent.getStringExtra("kr_joined") == "phone") {
            model.askAgain()
            model.attempt {
                try {
                    model.core.refreshAccount()
                } finally {
                    model.offerIfNew()
                    // Nothing rose, so the account page has to say where it stands.
                    if (model.join == null) model.go(Go.Account)
                }
            }
            return
        }
        if (intent.getBooleanExtra(OPEN_ACCOUNT, false) || intent.hasExtra("kr_joined")) {
            model.go(Go.Account)
            model.attempt { model.core.refreshAccount() }
            return
        }
        when {
            link != null -> model.go(Go.Pair(scan = false, link = link.toString()))
            machine != null && session != null -> {
                val ref = SessionRef(machine, session)
                model.wantAsk = ask?.let { WantedAsk(ref, it) }
                model.go(Go.Open(ref))
            }
            machine != null -> model.go(Go.Machine(machine))
            else -> CoreFactory.start(this, intent, model)
        }
    }

    companion object {
        const val OPEN_MACHINE = "open.machine"
        const val OPEN_SESSION = "open.session"
        const val OPEN_ASK = "open.ask"
        const val OPEN_ACCOUNT = "open.account"
        const val OPEN_NEW_PHONE = "open.new-phone"
    }
}
