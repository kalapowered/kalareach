package to.kala.reach.platform

import android.Manifest
import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.verify.domain.DomainVerificationManager
import android.content.pm.verify.domain.DomainVerificationUserState
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.util.Base64
import android.util.Log
import android.view.WindowManager
import android.webkit.WebView
import androidx.activity.result.ActivityResult
import androidx.activity.result.ActivityResultLauncher
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AppCompatActivity
import androidx.lifecycle.Lifecycle
import androidx.core.app.NotificationManagerCompat
import androidx.browser.auth.AuthTabIntent
import androidx.browser.customtabs.CustomTabsClient
import androidx.browser.customtabs.CustomTabsIntent
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.Permission
import app.tauri.annotation.TauriPlugin
import app.tauri.PermissionState
import app.tauri.plugin.Channel
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import app.tauri.plugin.PluginManager
import java.io.File
import org.json.JSONObject
import java.util.concurrent.Executors
import to.kala.reach.companion.mobile.CallBridge
import to.kala.reach.companion.mobile.CallBridgeHolder
import to.kala.reach.companion.mobile.CallNews
import to.kala.reach.companion.mobile.CallOpenings
import to.kala.reach.companion.mobile.CallRefused
import to.kala.reach.companion.mobile.CallWire
import to.kala.reach.companion.mobile.CurrentTokenHolder
import to.kala.reach.companion.mobile.KeyFilings
import to.kala.reach.companion.mobile.OwnerAuthenticators
import to.kala.reach.companion.mobile.PreviewKeySet
import to.kala.reach.companion.mobile.PushStores
import to.kala.reach.companion.mobile.PushToken
import to.kala.reach.companion.mobile.SecretFiles
import to.kala.reach.companion.mobile.AuthTabResult
import to.kala.reach.companion.mobile.SignInSession
import java.util.UUID

@InvokeArg
class SessionArguments {
    lateinit var attempt: String
    lateinit var url: String
    lateinit var mode: String
    lateinit var httpsHost: String
    lateinit var httpsPath: String
    lateinit var scheme: String
}

@InvokeArg
class PresenceArguments {
    lateinit var reason: String
    var withinMs: Long = 0
}

@InvokeArg
class AttemptArguments {
    lateinit var attempt: String
}

@InvokeArg
class KeepAwakeArguments {
    var on: Boolean = false
}

@InvokeArg
class BackgroundArguments {
    lateinit var events: Channel
}

@InvokeArg
class LinkArguments {
    lateinit var href: String
}

@InvokeArg
class CallOpenArguments {
    lateinit var call: String
    lateinit var events: Channel
}

@InvokeArg
class NamedArguments {
    lateinit var name: String
}

@InvokeArg
class WrittenArguments {
    lateinit var name: String
    lateinit var value: String
}

/**
 * The Android half of the companion's platform plugin.
 *
 * It reports facts and carries out requests; the plugin's Rust crate decides what the facts mean.
 * A sign-in runs in the default browser's Auth Tab, which returns the answer once as the result of
 * the launch that opened it, or in a Custom Tab, whose answer arrives as a verified link the
 * system hands this activity. [SignInSession] decides which of those belongs to the attempt under
 * way. Every result carries the attempt it belongs to. Secrets are files sealed under a Keystore
 * key.
 */
@TauriPlugin(
    permissions = [
        Permission(strings = [Manifest.permission.RECORD_AUDIO], alias = "microphone"),
        Permission(strings = [Manifest.permission.CAMERA], alias = "camera"),
        Permission(strings = [Manifest.permission.POST_NOTIFICATIONS], alias = "notifications"),
    ],
)
class PlatformPlugin(activity: Activity) : Plugin(activity) {
    private val application = activity.applicationContext
    @Volatile private var background: Channel? = null

    @Command
    fun watchBackground(invoke: Invoke) {
        background = invoke.parseArgs(BackgroundArguments::class.java).events
        invoke.resolve(JSObject())
    }

    override fun onStop(activity: AppCompatActivity) {
        if (!activity.isChangingConfigurations) background?.send(JSObject())
    }

    /**
     * Where a command to the voice call waits for the media engine. A command arrives on the
     * application's main thread, which must not be held, and a stop must be able to run while an
     * offer is still being made, so each command has a thread of its own.
     */
    private val calls = Executors.newCachedThreadPool { task ->
        Thread(task, "kr-call-command").apply { isDaemon = true }
    }

    private var pushQuestion: PermissionQuestion? = null
    private var callQuestion: PermissionQuestion? = null
    private val deadlines = Handler(Looper.getMainLooper())

    private val keyFilings = KeyFilings { PushStores.limited(noBackup, KeystoreSealer()) }

    private val secrets by lazy {
        SecretFiles(File(application.noBackupFilesDir, "secrets"), KeystoreSealer())
    }

    private val session = SignInSession()
    private var waiting: Invoke? = null
    private val queued = ArrayDeque<JSObject>()

    override fun load(webView: WebView) {
        PluginManager.activity?.let { current -> current.rememberAttention(current.intent) }
        // Without its start the verifier refuses every certificate, so an HTTPS request fails and
        // says so; everything that needs no request keeps working, rather than the application
        // failing to start. The log says which happened.
        try {
            TlsVerifier.start(application)
            Log.i(LOG_TAG, "the platform TLS verifier has the application context")
        } catch (failure: RuntimeException) {
            Log.e(LOG_TAG, "the platform TLS verifier could not start", failure)
        }
    }

    // Reading a QR code. The scanner is shown over the application, one at a time, and answers once.

    private var scanning: CameraRequest? = null

    private fun current() = PluginManager.activity?.takeUnless {
        it.isFinishing || it.isDestroyed || it.isChangingConfigurations
    }

    private fun foreground() = current()?.takeIf {
        it.lifecycle.currentState == Lifecycle.State.RESUMED && !it.supportFragmentManager.isStateSaved
    }

    override fun onDestroy(activity: AppCompatActivity) {
        pushQuestion?.destroyed(activity)
        callQuestion?.destroyed(activity)
        scanning?.destroyed(activity)
        ownerPrompt?.destroyed(activity)
        authTab?.destroyed(activity)
    }

    override fun onResume(activity: AppCompatActivity) {
        if (activity !== current()) return
        if (ownerPrompt == null) OwnerPrompt.discardRestored(activity)
        authTab?.let { if (session.result(it.attempt)) bindAuthTab(activity, it) }
        // ComponentActivity enters RESUMED after its onResume returns.
        deadlines.post {
            if (activity === foreground()) scanning?.resume()
        }
    }

    /** Which sources this device reads a code from: its camera, when it has one. */
    @Command
    fun scanSources(invoke: Invoke) {
        val camera = application.packageManager.hasSystemFeature(PackageManager.FEATURE_CAMERA_ANY)
        invoke.resolve(JSObject().put("camera", camera).put("photo", false))
    }

    /**
     * What the system says of this application's use of the camera: `granted`, `denied` when the
     * person refused it for good (the system asks no more), and `prompt` otherwise. The attachment
     * picker asks this before it offers the camera, because the WebView's own request for the
     * camera is refused without a word once the system asks no more.
     */
    @Command
    fun cameraAccess(invoke: Invoke) {
        val access = when (getPermissionState("camera")) {
            PermissionState.GRANTED -> "granted"
            PermissionState.DENIED -> "denied"
            else -> "prompt"
        }
        invoke.resolve(JSObject().put("access", access))
    }

    /** Shows the scanner, after the camera is allowed, and answers when it closes. */
    @Command
    fun scanCamera(invoke: Invoke) {
        val host = foreground()
        if (host == null || scanning != null) {
            invoke.resolve(scanAnswer(ScanOutcome.Cancelled))
            return
        }
        val request = CameraRequest(host, ::foreground) { outcome ->
            scanning = null
            invoke.resolve(scanAnswer(outcome))
        }
        scanning = request
        try {
            request.start()
        } catch (failure: RuntimeException) {
            request.destroyed(host)
        }
    }

    /** This device offers no picker: the camera is its one way to read a code. */
    @Command
    fun scanPhoto(invoke: Invoke) {
        invoke.reject("this device offers no picker for a code")
    }

    /**
     * Keeps the screen on while a value the person compares with another device's shows, and lets
     * it sleep again afterwards.
     */
    @Command
    fun keepAwake(invoke: Invoke) {
        val arguments = invoke.parseArgs(KeepAwakeArguments::class.java)
        val host = current()
        if (host == null) {
            invoke.reject("the application has no screen")
            return
        }
        host.runOnUiThread {
            if (host !== current()) {
                invoke.reject("the application has no screen")
                return@runOnUiThread
            }
            val window = host.window
            if (arguments.on) {
                window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            } else {
                window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            }
            invoke.resolve(done())
        }
    }

    /**
     * Moves the application's task to the background and leaves it running: what a Back does that no
     * open surface takes. The activity that moves is the current one, which the framework keeps, and
     * not the one this plugin was made for. The framework's own `exit` is not used: it ends the task
     * and its activity, and with them what the process holds, a call for example.
     */
    @Command
    fun leave(invoke: Invoke) {
        val current = current()
        if (current == null) {
            invoke.reject("the application has no screen to leave")
            return
        }
        current.runOnUiThread {
            if (current !== this.current()) {
                invoke.reject("the application has no screen to leave")
                return@runOnUiThread
            }
            current.moveTaskToBack(true)
            invoke.resolve(done())
        }
    }

    /**
     * Hands a web address to the person's default browser, once, and answers one fixed kind of
     * [LinkHandOff]. It answers no address and no error text. The arguments are read here, on the
     * command's own thread, where a fault rejects the call; every fault after that is a kind of
     * [LinkHandOff], so none ends the application's own thread. The address goes out from the
     * activity that the framework keeps as current, when that one is in the foreground, and not
     * from the one this plugin was made for. The manifest has the main activity handle a rotation
     * and the other listed configuration changes itself, but Android makes it again for a change
     * the list leaves out (the text size or the display size, for example) and after the system
     * ends it while the process stays; the one the plugin was made for is then gone. A paused or
     * stopped activity does not start another application's screen, as with the settings page and
     * the sign-in. With no such activity, the answer is [LinkHandOff.REFUSED].
     */
    @Command
    fun openLink(invoke: Invoke) {
        val href = invoke.parseArgs(LinkArguments::class.java).href
        val host = foreground()
        if (host == null) {
            invoke.resolve(handOffAnswer(LinkHandOff.REFUSED))
            return
        }
        host.runOnUiThread {
            val outcome =
                if (host === foreground()) LinkHandOff.toBrowser(host, href) else LinkHandOff.REFUSED
            invoke.resolve(handOffAnswer(outcome))
        }
    }

    private fun handOffAnswer(outcome: LinkHandOff) = JSObject().put("result", outcome.kind)

    // The owner's presence. The system draws the prompt; one at a time. A request that comes while one
    // is up cannot displace it or use its answer.

    private var ownerPrompt: OwnerPrompt? = null

    /** Which ceremony this phone offers its owner: a strong biometric, the screen lock, or none. */
    @Command
    fun presenceKind(invoke: Invoke) {
        val host = current()
        val kind = if (host == null) "none" else OwnerAuthenticators.kind(OwnerPrompt.ask(host))
        invoke.resolve(JSObject().put("kind", kind))
    }

    /** Runs the ceremony for the words it is given, inside the time it is given, and answers once. */
    @Command
    fun presence(invoke: Invoke) {
        val arguments = invoke.parseArgs(PresenceArguments::class.java)
        val host = foreground()
        if (host == null) {
            invoke.resolve(JSObject().put("outcome", "not_confirmed"))
            return
        }
        host.runOnUiThread {
            if (ownerPrompt != null || host !== foreground()) {
                invoke.resolve(JSObject().put("outcome", "not_confirmed"))
                return@runOnUiThread
            }
            val ask = OwnerPrompt.ask(host)
            if (ask == null) {
                invoke.resolve(JSObject().put("outcome", "unavailable"))
                return@runOnUiThread
            }
            val prompt = OwnerPrompt(host, ask, arguments.reason, arguments.withinMs) { outcome ->
                ownerPrompt = null
                invoke.resolve(JSObject().put("outcome", outcome))
            }
            ownerPrompt = prompt
            try {
                prompt.show()
            } catch (failure: RuntimeException) {
                prompt.destroyed(host)
            }
        }
    }

    /** Opens this application's own page in the system's settings, where the camera is allowed. */
    @Command
    fun openSettings(invoke: Invoke) {
        val host = foreground()
        if (host == null) {
            invoke.reject("the settings page could not be opened")
            return
        }
        try {
            val page = Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", host.packageName, null))
            page.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            host.startActivity(page)
            invoke.resolve(JSObject().put("done", true))
        } catch (failure: ActivityNotFoundException) {
            invoke.reject("the settings page could not be opened")
        }
    }

    // Notifications. What only the platform can say or do: whether the person allowed them, the
    // token the provider gave this installation, the record of the registration being waited for
    // (which the receiver reads without the application running), the limited key store, and the
    // screen a tap on a notification opened the application on.

    private val noBackup: File
        get() = application.noBackupFilesDir

    /** Where the person's answer stands: `granted`, `denied` or `unknown`, read without asking. */
    private fun notificationState(): String {
        val enabled = NotificationManagerCompat.from(application).areNotificationsEnabled()
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
            return if (enabled) "granted" else "denied"
        }
        return when (getPermissionState("notifications")) {
            PermissionState.GRANTED -> if (enabled) "granted" else "denied"
            PermissionState.DENIED -> "denied"
            else -> "unknown"
        }
    }

    @Command
    fun pushPermission(invoke: Invoke) {
        invoke.resolve(JSObject().put("state", notificationState()))
    }

    /** Asks the person when they have not answered, and answers once they have. */
    @Command
    fun pushAskPermission(invoke: Invoke) {
        val host = foreground()
        if (host == null || pushQuestion != null || Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU ||
            notificationState() != "unknown"
        ) {
            invoke.resolve(JSObject().put("state", notificationState()))
            return
        }
        val question = PermissionQuestion(host, deadlines) {
            pushQuestion = null
            invoke.resolve(JSObject().put("state", notificationState()))
        }
        pushQuestion = question
        question.launch(arrayOf(Manifest.permission.POST_NOTIFICATIONS))
    }

    /**
     * The registration token the provider gave this installation, when it has given one: the
     * provider's current token when it answers within a short time, and the one the messaging
     * service stored otherwise. The wait is off the thread the command arrived on.
     */
    @Command
    fun pushToken(invoke: Invoke) {
        val preferences = application.getSharedPreferences(PushStores.TOKEN_STORE, Context.MODE_PRIVATE)
        Thread {
            val token = PushToken.read(
                stored = { preferences.getString(PushStores.TOKEN_KEY, null) },
                source = CurrentTokenHolder.source,
                keep = { current ->
                    preferences.edit()
                        .putString(PushStores.TOKEN_KEY, current)
                        .putLong(PushStores.TOKEN_AT_KEY, System.currentTimeMillis())
                        .commit()
                }
            )
            invoke.resolve(JSObject().put("token", token ?: JSONObject.NULL))
        }.start()
    }

    @Command
    fun pushPendingSet(invoke: Invoke) {
        val record = invoke.getArgs().optJSONObject("record")
        if (record == null) {
            invoke.reject("a pending registration is a record")
            return
        }
        try {
            PushStores.pending(noBackup).write(record.toString())
            invoke.resolve(done())
        } catch (failure: Exception) {
            invoke.reject("the pending registration could not be kept")
        }
    }

    @Command
    fun pushPendingGet(invoke: Invoke) {
        try {
            val record = PushStores.pending(noBackup).read(System.currentTimeMillis())
            invoke.resolve(JSObject().put("record", record?.let { JSObject(it) } ?: JSONObject.NULL))
        } catch (failure: Exception) {
            invoke.reject("the pending registration could not be read")
        }
    }

    @Command
    fun pushPendingClear(invoke: Invoke) {
        try {
            PushStores.pending(noBackup).clear()
            invoke.resolve(done())
        } catch (failure: Exception) {
            invoke.reject("the pending registration could not be removed")
        }
    }

    /**
     * Makes the limited store hold exactly the keys the application hands over: the device's
     * preview seeds and the public key of each host that may seal a preview to them. A set that is
     * not made of keys is refused and the store is left as it was.
     */
    @Command
    fun pushPreviewKeys(invoke: Invoke) {
        val keys = PreviewKeySet.parse(invoke.getArgs().toString())
        if (keys == null) {
            invoke.reject("the preview keys are not keys")
            return
        }
        // A change waits for the receivers that are deciding, which a command's own thread (the main
        // thread) must not do.
        keyFilings.file(keys) { failure ->
            if (failure == null) {
                invoke.resolve(done())
            } else {
                invoke.reject("the preview keys could not be filed")
            }
        }
    }

    /** The screen a tap on a notification opened the application on, once. */
    @Command
    fun pushRoute(invoke: Invoke) {
        val taken = PluginManager.activity?.intent?.takeAttention()
        invoke.resolve(JSObject().put("route", taken ?: JSONObject.NULL))
    }

    /** The one answer a request to read a code gets, in the words the plugin's Rust half reads. */
    private fun scanAnswer(outcome: ScanOutcome): JSObject = when (outcome) {
        is ScanOutcome.Text -> JSObject().put("outcome", "text").put("text", outcome.text)
        ScanOutcome.Cancelled -> JSObject().put("outcome", "cancelled")
        ScanOutcome.CameraDenied -> JSObject().put("outcome", "camera_denied")
        ScanOutcome.Failed -> JSObject().put("outcome", "failed")
    }

    // The voice call is the application's own, in a module this library cannot see: the application
    // registers its bridge at start, and each command is handed to it off the arriving thread.

    @Command
    fun callOpen(invoke: Invoke) {
        val opening = CallBridgeHolder.openings.reserve()
        if (opening == null) {
            invoke.reject("a call is already being opened", CallRefused.ALREADY_RUNNING)
            return
        }
        guarded(opening, invoke) {
            // The microphone is asked for here, and notifications from Android 13, before anything
            // is made. Refusing notifications does not refuse the call: it is reported, and Rust
            // decides.
            val wanted = buildList {
                if (getPermissionState("microphone") != PermissionState.GRANTED) add(Manifest.permission.RECORD_AUDIO)
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
                    getPermissionState("notifications") != PermissionState.GRANTED
                ) {
                    add(Manifest.permission.POST_NOTIFICATIONS)
                }
            }
            val host = foreground()
            if (wanted.isEmpty() || host == null) {
                openCall(invoke, opening)
            } else {
                opening.asks()
                val question = PermissionQuestion(host, deadlines) {
                    callQuestion = null
                    if (opening.answered()) guarded(opening, invoke) { openCall(invoke, opening) }
                }
                callQuestion = question
                question.launch(wanted.toTypedArray())
            }
        }
    }

    /**
     * Runs one step of an opening. A step that throws ends the opening, so that the next one is
     * not refused for ever, and answers its request, unless something has answered it already.
     */
    private fun guarded(opening: CallOpenings.Opening, invoke: Invoke, step: () -> Unit) {
        try {
            step()
        } catch (failure: Throwable) {
            if (opening.end()) invoke.reject(failure.message ?: failure.toString(), "engine")
        }
    }

    private fun openCall(invoke: Invoke, opening: CallOpenings.Opening) {
        if (getPermissionState("microphone") != PermissionState.GRANTED) {
            if (opening.end()) invoke.reject("the microphone is not allowed", CallRefused.MICROPHONE_REFUSED)
            return
        }
        val arguments = try {
            invoke.parseArgs(CallOpenArguments::class.java)
        } catch (failure: Throwable) {
            if (opening.end()) invoke.reject(failure.message ?: failure.toString(), "engine")
            return
        }
        val notifications = NotificationManagerCompat.from(application).areNotificationsEnabled()
        carryOut(invoke, afterwards = { opening.end() }) { bridge ->
            bridge.open(arguments.call, CallNews { frame -> arguments.events.send(JSObject(frame)) })
            CallWire.opened(notifications)
        }
    }

    @Command
    fun callOffer(invoke: Invoke) =
        carryOut(invoke) { bridge -> CallWire.offered(bridge.offer(CallWire.call(invoke.getRawArgs()))) }

    @Command
    fun callAccept(invoke: Invoke) =
        carryOut(invoke) { bridge ->
            val answer = CallWire.answer(invoke.getRawArgs())
            CallWire.answered(bridge.accept(answer.call, answer.sdp))
        }

    @Command
    fun callPermit(invoke: Invoke) =
        carryOut(invoke) { bridge ->
            val permit = CallWire.permit(invoke.getRawArgs())
            CallWire.permitted(bridge.permit(permit.call, permit.voiceSessionId, permit.closesAtEpochMs))
        }

    @Command
    fun callMute(invoke: Invoke) =
        carryOut(invoke) { bridge ->
            val mute = CallWire.mute(invoke.getRawArgs())
            bridge.setMuted(mute.call, mute.what, mute.muted)
            CallWire.nothing()
        }

    @Command
    fun callStop(invoke: Invoke) =
        carryOut(invoke) { bridge ->
            bridge.stop(CallWire.call(invoke.getRawArgs()))
            CallWire.nothing()
        }

    @Command
    fun callState(invoke: Invoke) = carryOut(invoke) { bridge -> CallWire.held(bridge.held()) }

    @Command
    fun callAlive(invoke: Invoke) =
        carryOut(invoke) { bridge -> CallWire.held(bridge.alive(CallWire.call(invoke.getRawArgs()))) }

    @Command
    fun callCaptureProof(invoke: Invoke) =
        carryOut(invoke) { bridge ->
            val asked = CallWire.proofRequest(invoke.getRawArgs())
            CallWire.proof(asked.call, bridge.captureProof(asked.call, asked.barrier))
        }

    /**
     * Runs one command on the registered bridge and answers `invoke` with its JSON result, or with
     * why it could not, once whatever happens. `afterwards` runs before the answer is sent, so
     * whoever acts on the answer finds what `afterwards` released released.
     */
    private fun carryOut(invoke: Invoke, afterwards: () -> Unit = {}, command: (CallBridge) -> String) {
        val bridge = CallBridgeHolder.bridge
        if (bridge == null) {
            afterwards()
            invoke.reject("this build holds no voice call", "unavailable")
            return
        }
        calls.execute {
            var result: JSObject? = null
            var rejection: Pair<String, String>? = null
            try {
                result = JSObject(command(bridge))
            } catch (refused: CallRefused) {
                rejection = Pair(refused.message ?: refused.code, refused.code)
            } catch (failure: Throwable) {
                // Anything the command throws is an answer: Rust waits for one and has no deadline.
                rejection = Pair(failure.message ?: failure.toString(), "engine")
            }
            try {
                afterwards()
            } finally {
                if (rejection != null) invoke.reject(rejection.first, rejection.second) else invoke.resolve(result)
            }
        }
    }

    /**
     * What the system says of this device, for the name it offers a host when it pairs: the name the
     * person gave it in the system's settings, which an application may read without asking, and the
     * maker and model. The plugin's Rust crate decides what they mean. A name the settings do not
     * hold, or do not let this application read, is left out.
     */
    @Command
    fun deviceFacts(invoke: Invoke) {
        val given = try {
            Settings.Global.getString(application.contentResolver, Settings.Global.DEVICE_NAME)
        } catch (refused: SecurityException) {
            null
        }
        invoke.resolve(
            JSObject()
                .put("name", given ?: JSONObject.NULL)
                .put("maker", Build.MANUFACTURER)
                .put("model", Build.MODEL),
        )
    }

    @Command
    fun capabilities(invoke: Invoke) {
        val facts = JSObject()
        facts.put("sdk", Build.VERSION.SDK_INT)
        val browser = CustomTabsClient.getPackageName(application, null)
        facts.put("customTabs", browser != null)
        facts.put(
            "authTab",
            browser != null && CustomTabsClient.isAuthTabSupported(application, browser),
        )
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            val state = application.getSystemService(DomainVerificationManager::class.java)
                ?.getDomainVerificationUserState(application.packageName)
            facts.put(
                "linkVerified",
                state?.hostToStateMap?.get(CALLBACK_HOST) ==
                    DomainVerificationUserState.DOMAIN_STATE_VERIFIED,
            )
            facts.put("linkHandlingAllowed", state?.isLinkHandlingAllowed == true)
        }
        invoke.resolve(facts)
    }

    @Command
    fun authenticate(invoke: Invoke) {
        val arguments = invoke.parseArgs(SessionArguments::class.java)
        val mode = when (arguments.mode) {
            "authTab" -> SignInSession.Mode.AUTH_TAB
            "customTab" -> SignInSession.Mode.CUSTOM_TAB
            else -> {
                invoke.reject("a sign-in here runs in an Auth Tab or a Custom Tab")
                return
            }
        }
        val host = foreground()
        if (host == null) {
            invoke.resolve(event(arguments.attempt, "failed"))
            return
        }
        authTab?.cancel()
        authTab = null
        session.begin(arguments.attempt, mode)?.let { earlier -> deliver(event(earlier, "cancelled")) }
        queued.clear()
        waiting = invoke
        val address = Uri.parse(arguments.url)
        try {
            when (mode) {
                SignInSession.Mode.AUTH_TAB -> {
                    // What `AuthTabIntent.launch` puts on the intent, launched through a launcher of
                    // this attempt's own, so a tab an earlier attempt left open cannot answer it.
                    val tab = AuthTabIntent.Builder().setEphemeralBrowsingEnabled(true).build()
                    tab.intent.data = address
                    tab.intent.putExtra(AuthTabIntent.EXTRA_HTTPS_REDIRECT_HOST, arguments.httpsHost)
                    tab.intent.putExtra(AuthTabIntent.EXTRA_HTTPS_REDIRECT_PATH, arguments.httpsPath)
                    launchAuthTab(host, arguments.attempt, tab.intent)
                }
                SignInSession.Mode.CUSTOM_TAB ->
                    CustomTabsIntent.Builder().build().launchUrl(host, address)
            }
        } catch (failure: RuntimeException) {
            end(arguments.attempt, event(arguments.attempt, "failed"))
        }
    }

    private var authTab: AuthTabResult<AppCompatActivity, ActivityResult>? = null

    private fun launchAuthTab(host: AppCompatActivity, attempt: String, intent: Intent) {
        val key = "to.kala.reach.platform.sign-in.${UUID.randomUUID()}"
        val tab = AuthTabResult<AppCompatActivity, ActivityResult>(attempt, key) { result ->
            if (session.result(attempt)) {
                val answer = event(attempt, "result")
                answer.put("code", result.resultCode)
                result.data?.data?.let { answer.put("url", it.toString()) }
                end(attempt, answer)
            }
        }
        authTab = tab
        bindAuthTab(host, tab)?.launch(intent)
    }

    private fun bindAuthTab(
        host: AppCompatActivity,
        tab: AuthTabResult<AppCompatActivity, ActivityResult>,
    ): ActivityResultLauncher<Intent>? {
        var launcher: ActivityResultLauncher<Intent>? = null
        tab.bind(host) { key, receive ->
            val registered = host.activityResultRegistry.register(
                key, ActivityResultContracts.StartActivityForResult(),
            ) { result ->
                if (host === current()) receive(result)
            }
            launcher = registered
            registered::unregister
        }
        return launcher.takeIf { authTab === tab }
    }

    override fun onNewIntent(intent: Intent) {
        PluginManager.activity?.rememberAttention(intent)
        val data = intent.data ?: return
        if (intent.action != Intent.ACTION_VIEW || data.scheme != "https" ||
            data.host != CALLBACK_HOST || data.path != CALLBACK_PATH
        ) {
            return
        }
        // Only a Custom Tab attempt takes its answer as a link; an Auth Tab's comes from its launch.
        val current = session.link() ?: return
        val link = event(current, "link")
        link.put("url", data.toString())
        deliver(link)
    }

    @Command
    fun nextEvent(invoke: Invoke) {
        val arguments = invoke.parseArgs(AttemptArguments::class.java)
        if (arguments.attempt != session.current()) {
            invoke.resolve(event(arguments.attempt, "cancelled"))
            return
        }
        waiting = invoke
        queued.removeFirstOrNull()?.let { deliver(it) }
    }

    @Command
    fun cancel(invoke: Invoke) {
        val arguments = invoke.parseArgs(AttemptArguments::class.java)
        if (arguments.attempt == session.current()) {
            end(arguments.attempt, event(arguments.attempt, "cancelled"))
        }
        invoke.resolve(done())
    }

    @Command
    fun secretGet(invoke: Invoke) {
        val arguments = invoke.parseArgs(NamedArguments::class.java)
        try {
            val answer = JSObject()
            secrets.read(arguments.name)?.let {
                answer.put("value", Base64.encodeToString(it, Base64.NO_WRAP))
            }
            invoke.resolve(answer)
        } catch (failure: Exception) {
            invoke.reject("the stored item could not be read")
        }
    }

    @Command
    fun secretSet(invoke: Invoke) {
        val arguments = invoke.parseArgs(WrittenArguments::class.java)
        try {
            secrets.write(arguments.name, Base64.decode(arguments.value, Base64.NO_WRAP))
            invoke.resolve(done())
        } catch (failure: Exception) {
            invoke.reject("the item could not be kept")
        }
    }

    @Command
    fun secretDelete(invoke: Invoke) {
        val arguments = invoke.parseArgs(NamedArguments::class.java)
        try {
            secrets.delete(arguments.name)
            invoke.resolve(done())
        } catch (failure: Exception) {
            invoke.reject("the item could not be removed")
        }
    }

    /** Answers the waiting call, or keeps the event for the next one. */
    private fun deliver(answer: JSObject) {
        val invoke = waiting
        if (invoke == null) {
            queued.addLast(answer)
            return
        }
        waiting = null
        invoke.resolve(answer)
    }

    /** Ends [attempt] with [answer]: the waiting call is answered, and nothing of it is kept. */
    private fun end(attempt: String, answer: JSObject) {
        if (!session.ended(attempt)) return
        authTab?.cancel()
        authTab = null
        deliver(answer)
        queued.clear()
    }

    private fun event(attempt: String, kind: String): JSObject {
        val answer = JSObject()
        answer.put("attempt", attempt)
        answer.put("kind", kind)
        return answer
    }

    private fun done(): JSObject {
        val answer = JSObject()
        answer.put("done", true)
        return answer
    }

    private companion object {
        const val LOG_TAG = "KalaReach"

        const val CALLBACK_HOST = "reach.kala.to"
        const val CALLBACK_PATH = "/app/oauth/callback"
    }
}
