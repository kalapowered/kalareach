// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The paperclip: a photo taken now, pictures from the phone, or any file.

package to.kala.reach.ui.session

import android.Manifest
import android.content.ActivityNotFoundException
import android.graphics.ImageDecoder
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Box
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.AttachFile
import androidx.compose.material.icons.rounded.Folder
import androidx.compose.material.icons.rounded.Photo
import androidx.compose.material.icons.rounded.PhotoCamera
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.core.content.FileProvider
import java.io.File
import java.util.UUID
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import to.kala.reach.BuildConfig
import to.kala.reach.R
import to.kala.reach.design.IconAction
import to.kala.reach.design.kala
import to.kala.reach.model.ConversationStore
import to.kala.reach.design.MakesWay

@Composable
fun AttachButton(store: ConversationStore, problem: (String) -> Unit) {
    val context = LocalContext.current
    var menu by remember { mutableStateOf(false) }
    val files = rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) {
        attach(context, store, it)
    }
    // The system's own picker: it hands over what is chosen and needs no permission.
    val photos = rememberLauncherForActivityResult(ActivityResultContracts.PickMultipleVisualMedia()) {
        attach(context, store, it, photos = true)
    }
    // Where the camera is writing. Kept, as the system may end the app while the camera is up.
    var taking by rememberSaveable { mutableStateOf<String?>(null) }
    val unreadable = stringResource(R.string.file_unreadable)
    val camera = rememberLauncherForActivityResult(ActivityResultContracts.TakePicture()) { taken ->
        val photo = taking?.let(::File) ?: return@rememberLauncherForActivityResult
        taking = null
        if (taken) {
            val app = context.applicationContext
            store.attach(photo.name, unreadable) {
                withContext(Dispatchers.IO) {
                    // What the camera wrote says where it was taken, so it never goes as it is.
                    runCatching {
                        val folder = File(app.cacheDir, "outgoing/${UUID.randomUUID()}").apply { mkdirs() }
                        File(folder, photo.name).also { savePhoto(ImageDecoder.createSource(photo), it) }
                    }.getOrNull().also { photo.parentFile?.deleteRecursively() }
                }
            }
        } else {
            photo.parentFile?.deleteRecursively()
        }
    }
    val noCamera = stringResource(R.string.no_camera)
    fun shoot() {
        val folder = File(context.cacheDir, "photos/${UUID.randomUUID()}").apply { mkdirs() }
        val photo = File(folder, "photo.jpg")
        taking = photo.path
        try {
            camera.launch(FileProvider.getUriForFile(context, "${BuildConfig.APPLICATION_ID}.files", photo))
        } catch (_: ActivityNotFoundException) {
            problem(noCamera)
        }
    }
    // The app holds the camera permission for its scanning, so the system wants it granted for this too.
    val refused = stringResource(R.string.camera_for_photo)
    val allow = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) {
        if (it) shoot() else problem(refused)
    }
    Box {
        IconAction(Icons.Rounded.AttachFile, stringResource(R.string.attach), { menu = true }, ground = kala.fill)
        DropdownMenu(menu, { menu = false }) {
            MakesWay { menu = false }
            @Composable
            fun item(words: Int, icon: ImageVector, act: () -> Unit) = DropdownMenuItem(
                { Text(stringResource(words)) }, { menu = false; act() }, leadingIcon = { Icon(icon, null) },
            )
            item(R.string.take_photo, Icons.Rounded.PhotoCamera) { allow.launch(Manifest.permission.CAMERA) }
            item(R.string.photo_library, Icons.Rounded.Photo) {
                photos.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageAndVideo))
            }
            item(R.string.choose_file, Icons.Rounded.Folder) { files.launch(arrayOf("*/*")) }
        }
    }
}
