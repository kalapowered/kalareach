// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The camera, looking for a QR code.

package to.kala.reach.ui.pair

import androidx.camera.compose.CameraXViewfinder
import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import androidx.camera.core.Preview
import androidx.camera.core.SurfaceRequest
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.lifecycle.awaitInstance
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.lifecycle.compose.LocalLifecycleOwner
import com.google.zxing.BarcodeFormat
import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.MultiFormatReader
import com.google.zxing.NotFoundException
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.common.HybridBinarizer
import kotlinx.coroutines.awaitCancellation
import java.util.concurrent.Executors

/** [onFail] when the phone has no camera that can be started. */
@Composable
fun Scanner(modifier: Modifier, onCode: (String) -> Unit, onFail: () -> Unit) {
    val context = LocalContext.current
    val owner = LocalLifecycleOwner.current
    val found by rememberUpdatedState(onCode)
    var request by remember { mutableStateOf<SurfaceRequest?>(null) }
    val executor = remember { Executors.newSingleThreadExecutor() }
    DisposableEffect(Unit) { onDispose { executor.shutdown() } }
    LaunchedEffect(owner) {
        val provider = runCatching { ProcessCameraProvider.awaitInstance(context) }.getOrNull()
        val camera = provider?.let {
            listOf(CameraSelector.DEFAULT_BACK_CAMERA, CameraSelector.DEFAULT_FRONT_CAMERA)
                .firstOrNull { each -> runCatching { it.hasCamera(each) }.getOrDefault(false) }
        }
        if (provider == null || camera == null) return@LaunchedEffect onFail()
        val preview = Preview.Builder().build().apply { setSurfaceProvider { request = it } }
        val analysis = ImageAnalysis.Builder()
            .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
            .build()
        val reader = MultiFormatReader().apply {
            setHints(mapOf(DecodeHintType.POSSIBLE_FORMATS to listOf(BarcodeFormat.QR_CODE), DecodeHintType.TRY_HARDER to true))
        }
        analysis.setAnalyzer(executor) { image ->
            val text = image.use { read(reader, it) }
            if (text != null) context.mainExecutor.execute { found(text) }
        }
        // Busy with another app, or switched off by the person or their workplace.
        if (runCatching { provider.bindToLifecycle(owner, camera, preview, analysis) }.isFailure) {
            return@LaunchedEffect onFail()
        }
        try {
            awaitCancellation()
        } finally {
            provider.unbindAll()
        }
    }
    request?.let { CameraXViewfinder(it, modifier) }
}

/** A code on a screen can be dark on light or the other way round, so both are tried. */
private fun read(reader: MultiFormatReader, image: ImageProxy): String? {
    val plane = image.planes[0]
    val data = ByteArray(plane.buffer.remaining()).also { plane.buffer.get(it) }
    val width = plane.rowStride
    val source = PlanarYUVLuminanceSource(data, width, image.height, 0, 0, image.width, image.height, false)
    for (candidate in listOf(source, source.invert())) {
        try {
            return reader.decodeWithState(BinaryBitmap(HybridBinarizer(candidate))).text
        } catch (_: NotFoundException) {
        } finally {
            reader.reset()
        }
    }
    return null
}
