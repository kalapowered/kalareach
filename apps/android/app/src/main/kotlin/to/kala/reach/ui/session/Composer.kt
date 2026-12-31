// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The bar: text, pasted and attached files, and sending.

package to.kala.reach.ui.session

import android.content.ContentResolver
import android.content.Context
import android.graphics.ImageDecoder
import android.net.Uri
import android.provider.OpenableColumns
import android.view.inputmethod.InputMethodManager
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.content.consume
import androidx.compose.foundation.content.contentReceiver
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.isImeVisible
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.input.TextFieldLineLimits
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Description
import androidx.compose.material.icons.rounded.ArrowUpward
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.produceState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import java.io.File
import java.util.UUID
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import to.kala.reach.R
import to.kala.reach.design.ButtonKind
import to.kala.reach.design.IconAction
import to.kala.reach.design.KalaButton
import to.kala.reach.design.Radius
import to.kala.reach.design.Space
import to.kala.reach.design.Type
import to.kala.reach.design.kala
import to.kala.reach.model.ConversationStore
import to.kala.reach.model.PendingFile
import to.kala.reach.model.isAgent
import to.kala.reach.ui.rememberAfterTyping
import uniffi.kr_wire.When

/**
 * Copies what the person chose or pasted into the app's cache, and starts bringing it over. Only
 * what another app hands out is taken: a path could name one of this app's own files.
 */
fun attach(context: Context, store: ConversationStore, uris: List<Uri>, photos: Boolean = false) {
    val offered = uris.filter { it.scheme == ContentResolver.SCHEME_CONTENT }
    // All are counted before the first is asked for its name, so that none is left behind by Send.
    store.naming += offered.size
    store.launch {
        for (uri in offered) {
            try {
                attach(context.applicationContext, store, uri, photos)
            } finally {
                store.naming--
            }
        }
    }
}

private suspend fun attach(context: Context, store: ConversationStore, uri: Uri, photos: Boolean) {
    // What was chosen as a file goes byte for byte. A photo from the library goes as a taken one does.
    val type = withContext(Dispatchers.IO) { context.contentResolver.getType(uri) }.orEmpty()
    val photo = photos && type in PHOTOS
    var name = withContext(Dispatchers.IO) {
        runCatching {
            context.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)
                ?.use { if (it.moveToFirst()) it.getString(0) else null }
                ?.takeIf { it.isNotBlank() }
                ?: ("file." + context.contentResolver.getType(uri).orEmpty().substringAfter('/', "bin"))
        }.getOrDefault("file")
    }
    // The library hands a picture over under a number, which says nothing to anybody.
    if (photos && name.substringBeforeLast('.').all(Char::isDigit)) {
        name = (if (type.startsWith("video/")) "video." else "photo.") + name.substringAfterLast('.', "jpg")
    }
    if (photo) name = name.substringBeforeLast('.') + ".jpg"
    store.attach(name, context.getString(R.string.file_unreadable)) {
        withContext(Dispatchers.IO) {
            runCatching {
                val dir = File(context.cacheDir, "outgoing/${UUID.randomUUID()}").apply { mkdirs() }
                File(dir, name.replace('/', '_')).also { out ->
                    if (photo) savePhoto(ImageDecoder.createSource(context.contentResolver, uri), out)
                    else context.contentResolver.openInputStream(uri)!!.use { input -> out.outputStream().use(input::copyTo) }
                }
            }.getOrNull()
        }
    }
}

/**
 * A keyboard that somebody has closed stays closed until the field is tapped. A field that keeps the
 * focus brings it up again by itself: when the app comes back, or when its words change their kind.
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun StaysClosed() {
    val up = WindowInsets.isImeVisible
    val here = rememberUpdatedState(LocalWindowInfo.current.isWindowFocused)
    val focus = LocalFocusManager.current
    val keyboard = LocalContext.current.getSystemService(InputMethodManager::class.java)
    var was by remember { mutableStateOf(up) }
    LaunchedEffect(up) {
        // One that goes with the app comes back with it. One that goes because words are being marked
        // has no field any more, and without the focus the mark would go.
        if (was && !up && here.value && keyboard.isAcceptingText) focus.clearFocus()
        was = up
    }
}

/**
 * Notes for which program the draft and its files are. [coming] is one that was started and isn't in
 * front yet: what is typed now is for it.
 */
@Composable
internal fun DraftIsFor(store: ConversationStore, ready: Boolean = true, coming: String? = null) {
    val session = store.session
    LaunchedEffect(store, store.draft.isEmpty(), store.files.isEmpty(), ready, coming, session?.app, session?.isAgent) {
        store.noteDraft(ready, coming)
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
fun Composer(
    store: ConversationStore,
    placeholder: String,
    mono: Boolean,
    working: Boolean,
    canQueue: Boolean,
    /** False for a moment while a program starts: what is sent then would answer its first question. */
    ready: Boolean = true,
    /** The program's screen isn't there to be seen. Words are tied to it, and only sending waits. */
    waiting: Boolean = false,
    problem: (String) -> Unit,
) {
    val open = ready && !waiting
    val content = store.draft.isNotBlank() || store.files.any { it.state is PendingFile.State.Ready }
    // Also while it asks something: then it doesn't work, and takes a message for afterwards.
    val choice = canQueue && content && open
    val p = kala
    val context = LocalContext.current
    val field = store.words
    val afterTyping = rememberAfterTyping()
    val send = { how: When -> afterTyping { store.send(how) } }
    Column(Modifier.fillMaxWidth()) {
        Attachments(store)
        FileSuggestions(store, field)
        Row(Modifier.fillMaxWidth().padding(horizontal = Space.xs, vertical = Space.xxs), verticalAlignment = Alignment.Bottom) {
            AttachButton(store, problem)
            Spacer(Modifier.width(6.dp))
            Box(
                Modifier
                    .weight(1f)
                    .heightIn(min = 48.dp)
                    .clip(RoundedCornerShape(24.dp))
                    .background(p.surface)
                    .border(1.dp, p.line, RoundedCornerShape(24.dp))
                    .padding(horizontal = Space.m, vertical = 12.dp),
                contentAlignment = Alignment.CenterStart,
            ) {
                BasicTextField(
                    state = field,
                    modifier = Modifier
                        .fillMaxWidth()
                        .testTag("bar")
                        .semantics { contentDescription = placeholder }
                        .contentReceiver { content ->
                            content.consume { item ->
                                // What has words is pasted as words, also where its app names the
                                // document that they are from.
                                val uri = item.uri?.takeIf { item.text.isNullOrEmpty() }
                                when (uri?.scheme) {
                                    ContentResolver.SCHEME_CONTENT -> attach(context, store, listOf(uri))
                                    "http", "https" -> field.edit {
                                        val (from, to) = selection.min to selection.max
                                        replace(from, to, uri.toString())
                                        placeCursorBeforeCharAt(from + uri.toString().length)
                                    }
                                    else -> return@consume false
                                }
                                true
                            }
                        },
                    textStyle = (if (mono) Type.mono else Type.body).copy(color = p.ink),
                    cursorBrush = SolidColor(p.sageText),
                    lineLimits = TextFieldLineLimits.MultiLine(maxHeightInLines = 6),
                    keyboardOptions = KeyboardOptions(
                        capitalization = if (mono) KeyboardCapitalization.None else KeyboardCapitalization.Sentences,
                        autoCorrectEnabled = !mono,
                    ),
                    decorator = { inner ->
                        if (field.text.isEmpty()) Text(placeholder, style = if (mono) Type.mono else Type.body, color = p.inkThird, maxLines = 1, overflow = TextOverflow.Ellipsis)
                        inner()
                    },
                )
            }
            val canSend = open && store.canSend
            if (!choice) {
                Spacer(Modifier.width(6.dp))
                IconAction(
                    Icons.Rounded.ArrowUpward, stringResource(if (working) R.string.interrupt_and_send else R.string.send),
                    { send(When.NOW) }, Modifier.testTag("send"),
                    ground = if (canSend) p.sage else p.fill,
                    tint = if (canSend) p.onSage else p.inkThird,
                    enabled = canSend,
                )
            }
        }
        if (choice) {
            // One under the other where large text leaves no room beside.
            FlowRow(
                Modifier.fillMaxWidth().padding(horizontal = Space.s, vertical = Space.xxs),
                horizontalArrangement = Arrangement.spacedBy(Space.xs, Alignment.End),
                verticalArrangement = Arrangement.spacedBy(Space.xxs),
            ) {
                KalaButton(
                    stringResource(R.string.interrupt_and_send), { send(When.NOW) },
                    Modifier.testTag("send-now"), kind = ButtonKind.Quiet, height = 48.dp, style = Type.secondaryStrong,
                    enabled = store.canSend,
                )
                KalaButton(
                    stringResource(R.string.add_to_queue), { send(When.QUEUE) },
                    Modifier.testTag("queue"), height = 48.dp, style = Type.secondaryStrong, enabled = store.canSend,
                )
            }
        }
    }
}

@Composable
private fun Attachments(store: ConversationStore) {
    val p = kala
    if (store.files.isEmpty()) return
    Row(
        Modifier.horizontalScroll(rememberScrollState()).padding(horizontal = Space.xs),
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        for (file in store.files) {
            val failed = file.state is PendingFile.State.Failed
            Column(
                Modifier
                    .clip(RoundedCornerShape(Radius.card))
                    .background(p.fill)
                    .widthIn(max = 240.dp),
            ) {
                Row(Modifier.padding(start = Space.s).heightIn(min = 48.dp), verticalAlignment = Alignment.CenterVertically) {
                    Thumbnail(file.local)
                    Column(Modifier.padding(horizontal = Space.xs).weight(1f, fill = false)) {
                        Text(file.name, style = Type.footnoteStrong, maxLines = 1, overflow = TextOverflow.MiddleEllipsis)
                        (file.state as? PendingFile.State.Failed)?.let {
                            Text(it.why, style = Type.caption, color = p.danger, maxLines = 2)
                        }
                    }
                    if (failed && file.local != null) IconAction(Icons.Rounded.Refresh, stringResource(R.string.try_again), { store.upload(file.key) }, iconSize = 18.dp)
                    IconAction(
                        Icons.Rounded.Close, stringResource(R.string.remove_named, file.name), { store.remove(file.key) },
                        iconSize = 18.dp,
                    )
                }
                (file.state as? PendingFile.State.Uploading)?.let {
                    LinearProgressIndicator({ it.part }, Modifier.fillMaxWidth(), color = p.sageText, trackColor = p.fillStrong)
                }
            }
        }
    }
}

/** A picture shows itself, anything else a page. */
@Composable
private fun Thumbnail(file: File?) {
    val picture by produceState<ImageBitmap?>(null, file) {
        value = file?.let { withContext(Dispatchers.IO) { small(it) } }
    }
    val shown = picture
    if (shown == null) {
        Icon(Icons.Outlined.Description, null, Modifier.size(18.dp), tint = kala.inkSecond)
    } else {
        Image(shown, null, Modifier.size(36.dp).clip(RoundedCornerShape(Radius.small)), contentScale = ContentScale.Crop)
    }
}

/** The picture at about the size of a thumbnail; null if it is none. */
private fun small(file: File): ImageBitmap? =
    runCatching { upright(ImageDecoder.createSource(file), 256).asImageBitmap() }.getOrNull()

/** Typing `[` offers the attached files. */
@Composable
private fun FileSuggestions(store: ConversationStore, field: TextFieldState) {
    val p = kala
    val cursor = field.selection.end
    val before = field.text.substring(0, cursor.coerceIn(0, field.text.length))
    val open = before.lastIndexOf('[')
    if (open < 0 || before.indexOf(']', open) >= 0) return
    val typed = before.substring(open + 1)
    val names = store.files.map { it.name }.filter { it.startsWith(typed, ignoreCase = true) }
    if (names.isEmpty()) return
    Column(Modifier.padding(horizontal = Space.s).clip(RoundedCornerShape(Radius.card)).background(p.surface).border(1.dp, p.lineSoft, RoundedCornerShape(Radius.card))) {
        Text(stringResource(R.string.attached_files), Modifier.padding(start = Space.m, top = Space.xs), style = Type.footnoteStrong, color = p.inkThird)
        for (name in names) {
            Row(
                Modifier
                    .fillMaxWidth()
                    .clickable {
                        field.edit {
                            replace(open, cursor, "[$name] ")
                        }
                    }
                    .heightIn(min = 48.dp)
                    .padding(horizontal = Space.m),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Icon(Icons.Outlined.Description, null, Modifier.size(18.dp), tint = p.inkSecond)
                Text(name, Modifier.padding(start = Space.s), style = Type.mono)
            }
        }
    }
}
