package to.kala.reach.platform

import android.content.Context
import android.os.Handler
import androidx.activity.result.ActivityResultLauncher
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AppCompatActivity
import app.tauri.PermissionState
import java.util.UUID

// Tauri reads these states when Android reports that a permission is absent.
internal fun AppCompatActivity.rememberPermission(name: String, allowed: Boolean) {
    val edit = getSharedPreferences("PluginPermStates", Context.MODE_PRIVATE).edit()
    when {
        allowed -> edit.remove(name)
        shouldShowRequestPermissionRationale(name) ->
            edit.putString(name, PermissionState.PROMPT_WITH_RATIONALE.toString())
        else -> edit.putString(name, PermissionState.DENIED.toString())
    }
    edit.apply()
}

/** A result, timeout or lost window completes just this question on the main thread. */
internal class PermissionQuestion(
    private val host: AppCompatActivity,
    private val deadlines: Handler,
    private val reply: () -> Unit,
) {
    private var launcher: ActivityResultLauncher<Array<String>>? = null
    private var finished = false
    private val timeout = Runnable { finish() }

    fun launch(names: Array<String>) {
        try {
            val registered = host.activityResultRegistry.register(
                "to.kala.reach.platform.permissions.${UUID.randomUUID()}",
                ActivityResultContracts.RequestMultiplePermissions(),
            ) { result -> finish(result) }
            launcher = registered
            deadlines.postDelayed(timeout, 120_000L)
            registered.launch(names)
        } catch (_: RuntimeException) {
            finish()
        }
    }

    fun destroyed(screen: AppCompatActivity) {
        if (host === screen) finish()
    }

    private fun finish(result: Map<String, Boolean> = emptyMap()) {
        if (finished) return
        finished = true
        deadlines.removeCallbacks(timeout)
        launcher?.unregister()
        launcher = null
        try {
            for ((name, allowed) in result) host.rememberPermission(name, allowed)
        } finally {
            reply()
        }
    }
}
