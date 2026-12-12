package to.kala.reach.platform

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import androidx.activity.result.ActivityResultLauncher
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AppCompatActivity
import app.tauri.PermissionState
import java.util.UUID
import to.kala.reach.companion.mobile.CameraPermission
import to.kala.reach.companion.mobile.ScreenRequest

/** Keep the permission question and the scanner on the same screen. */
internal class CameraRequest(
    private val host: AppCompatActivity,
    private val foreground: () -> AppCompatActivity?,
    reply: (ScanOutcome) -> Unit,
) {
    private val permission = CameraPermission()
    private var launcher: ActivityResultLauncher<Array<String>>? = null
    private var scanner: CodeScanner? = null
    private val request = ScreenRequest<AppCompatActivity, ScanOutcome>(host, ScanOutcome.Cancelled) {
        launcher?.unregister()
        launcher = null
        reply(it)
    }

    fun start() {
        if (granted()) {
            show()
            return
        }
        // Tauri shares one callback across permission requests. An interrupted question must
        // never answer the next scan or a request for the microphone.
        val launch = host.activityResultRegistry.register(
            "to.kala.reach.platform.camera.${UUID.randomUUID()}",
            ActivityResultContracts.RequestMultiplePermissions(),
        ) { answer ->
            if (launcher == null) return@register
            launcher?.unregister()
            launcher = null
            permission.answered(answer[Manifest.permission.CAMERA])
            resume()
        }
        launcher = launch
        launch.launch(arrayOf(Manifest.permission.CAMERA))
    }

    fun resume() {
        when (permission.take(foreground() === host, granted())) {
            CameraPermission.Action.WAIT -> return
            CameraPermission.Action.CANCEL -> request.finish(null, ScanOutcome.Cancelled)
            CameraPermission.Action.DENIED -> {
                remember(false)
                request.finish(foreground(), ScanOutcome.CameraDenied)
            }
            CameraPermission.Action.SCAN -> {
                remember(true)
                show()
            }
        }
    }

    // cameraAccess reads Tauri's permission cache. Follow PluginHandle.validatePermissions,
    // which only updates entries actually present in the system response.
    private fun remember(allowed: Boolean) {
        val camera = Manifest.permission.CAMERA
        val edit = host.getSharedPreferences("PluginPermStates", Context.MODE_PRIVATE).edit()
        when {
            allowed -> edit.remove(camera)
            host.shouldShowRequestPermissionRationale(camera) ->
                edit.putString(camera, PermissionState.PROMPT_WITH_RATIONALE.toString())
            else -> edit.putString(camera, PermissionState.DENIED.toString())
        }
        edit.apply()
    }

    private fun granted() = host.checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED

    private fun show() {
        val scan = CodeScanner(host) { request.finish(foreground(), it) }
        scanner = scan
        scan.show()
    }

    fun destroyed(screen: AppCompatActivity) {
        if (screen !== host) return
        scanner?.cancel()
        request.destroyed(screen)
    }
}
