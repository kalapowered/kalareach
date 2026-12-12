package to.kala.reach.platform

import android.Manifest
import android.content.pm.PackageManager
import androidx.activity.result.ActivityResultLauncher
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AppCompatActivity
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
                host.rememberPermission(Manifest.permission.CAMERA, false)
                request.finish(foreground(), ScanOutcome.CameraDenied)
            }
            CameraPermission.Action.SCAN -> {
                host.rememberPermission(Manifest.permission.CAMERA, true)
                show()
            }
        }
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
