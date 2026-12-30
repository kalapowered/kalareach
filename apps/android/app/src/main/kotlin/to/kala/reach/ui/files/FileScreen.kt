// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A file from a machine: brought over, shown if it is a picture, a web page, text or a PDF, and
// handed to the system to open, share or save.

package to.kala.reach.ui.files

import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.DropdownMenu
import androidx.compose.material.icons.rounded.MoreVert
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.ImageDecoder
import android.graphics.Color as AndroidColor
import android.graphics.pdf.PdfRenderer
import android.net.Uri
import android.os.ParcelFileDescriptor
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.detectTransformGestures
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.Download
import androidx.compose.material.icons.rounded.IosShare
import androidx.compose.material.icons.rounded.OpenInNew
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.core.content.FileProvider
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import to.kala.reach.BuildConfig
import to.kala.reach.R
import to.kala.reach.design.IconAction
import to.kala.reach.design.KalaButton
import to.kala.reach.design.Space
import to.kala.reach.design.TextAction
import to.kala.reach.design.Type
import to.kala.reach.design.kala
import to.kala.reach.model.AppModel
import to.kala.reach.model.Go
import to.kala.reach.model.TransferRelay
import to.kala.reach.ui.ProblemLine
import to.kala.reach.ui.session.upright
import java.io.Closeable
import java.io.File

/** Text beyond this is left to another app. */
private const val MOST_TEXT = 512 * 1024

/** A page may carry its pictures in itself. */
private const val MOST_PAGE = 8 * 1024 * 1024

private sealed interface Shown {
    data class Picture(val file: File) : Shown
    data class Lines(val lines: List<String>) : Shown
    data class Pdf(val file: File) : Shown
    data class Page(val html: String) : Shown
    data object Other : Shown
}

private fun isPage(name: String, mime: String) =
    mime == "text/html" || name.endsWith(".html", ignoreCase = true) || name.endsWith(".htm", ignoreCase = true)

/** The words of a file: UTF-8, or UTF-16 where it starts with that mark, as Windows PowerShell writes. */
internal fun words(bytes: ByteArray): String {
    val first = bytes.getOrNull(0)?.toInt()?.and(0xFF)
    val second = bytes.getOrNull(1)?.toInt()?.and(0xFF)
    val wide = first == 0xFF && second == 0xFE || first == 0xFE && second == 0xFF
    return bytes.toString(if (wide) Charsets.UTF_16 else Charsets.UTF_8)
}

private fun look(file: File, name: String, mime: String): Shown = when {
    isPage(name, mime) && file.length() <= MOST_PAGE -> Shown.Page(words(file.readBytes()))
    mime.startsWith("image/") && mime != "image/svg+xml" -> Shown.Picture(file)
    mime == "application/pdf" -> Shown.Pdf(file)
    else -> {
        val text = if (file.length() <= MOST_TEXT) words(file.readBytes()) else null
        if (text == null || '\u0000' in text) Shown.Other else Shown.Lines(text.split('\n'))
    }
}

@Composable
fun FileScreen(model: AppModel, machine: String, path: String, name: String, mime: String) {
    val p = kala
    val context = LocalContext.current
    var file by remember { mutableStateOf<File?>(null) }
    var done by remember { mutableFloatStateOf(0f) }
    var failed by remember { mutableStateOf<String?>(null) }
    var attempt by remember { mutableStateOf(0) }
    val transfer = remember(attempt) { TransferRelay { done = it } }
    // The copy that was looked at, kept when the system ends the app, as it may while a file picker
    // is up: what Save writes is what was seen.
    var kept by rememberSaveable { mutableStateOf<String?>(null) }
    LaunchedEffect(attempt) {
        failed = null
        kept?.let(::File)?.takeIf { it.isFile }?.let {
            file = it
            return@LaunchedEffect
        }
        try {
            file = File(model.core.download(machine, path, transfer)).also { kept = it.path }
        } catch (e: Exception) {
            failed = model.words(e)
        }
    }
    DisposableEffect(transfer) { onDispose { transfer.stop() } }

    val type = mime.ifBlank { "application/octet-stream" }
    // The place chosen is kept until the file is here, which it may not be if the system ended the
    // app while its file picker was up.
    var saveTo by rememberSaveable { mutableStateOf<Uri?>(null) }
    val save = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument(type)) { saveTo = it }
    val didntSave = stringResource(R.string.didnt_save)
    LaunchedEffect(saveTo, file) {
        val to = saveTo ?: return@LaunchedEffect
        val from = file ?: return@LaunchedEffect
        val saved = withContext(Dispatchers.IO) {
            runCatching { context.contentResolver.openOutputStream(to)!!.use { out -> from.inputStream().use { it.copyTo(out) } } }
        }
        if (saved.isFailure) model.problem = didntSave
        saveTo = null
    }

    val shown by produceState<Shown?>(null, file) {
        value = file?.let { withContext(Dispatchers.IO) { look(it, name, type) } }
    }
    var source by rememberSaveable { mutableStateOf(false) }
    Column(Modifier.fillMaxSize().background(p.ground).statusBarsPadding().navigationBarsPadding()) {
        Row(Modifier.fillMaxWidth().padding(horizontal = Space.xxs), verticalAlignment = Alignment.CenterVertically) {
            IconAction(Icons.AutoMirrored.Rounded.ArrowBack, stringResource(R.string.back), { model.go(Go.Back) })
            Column(Modifier.weight(1f)) {
                Text(name, Modifier.semantics { heading() }, style = Type.bodyStrong, maxLines = 2, overflow = TextOverflow.MiddleEllipsis)
                Text(
                    stringResource(R.string.on_machine, model.card(machine)?.machine?.name.orEmpty()),
                    style = Type.caption, color = p.inkThird, maxLines = 1,
                )
            }
            file?.let { local ->
                // A page has one thing more to offer, so what is used less goes into its menu.
                val page = shown as? Shown.Page
                if (page == null) {
                    IconAction(Icons.Rounded.Download, stringResource(R.string.save_to_phone), { save.launch(name) })
                    IconAction(Icons.Rounded.OpenInNew, stringResource(R.string.open_with), { openWith(context, model, local, type) })
                }
                IconAction(Icons.Rounded.IosShare, stringResource(R.string.share), { share(context, local, type) })
                if (page != null) {
                    Box {
                        var menu by remember { mutableStateOf(false) }
                        IconAction(Icons.Rounded.MoreVert, stringResource(R.string.more), { menu = true })
                        DropdownMenu(menu, { menu = false }) {
                            fun item(words: Int, act: () -> Unit) = @Composable {
                                DropdownMenuItem({ Text(stringResource(words)) }, { menu = false; act() })
                            }
                            // A source of one endless line would take the phone long to lay out.
                            if (page.html.length <= MOST_TEXT) {
                                item(if (source) R.string.show_page else R.string.show_source) { source = !source }()
                            }
                            item(R.string.save_to_phone) { save.launch(name) }()
                            item(R.string.open_with) { openWith(context, model, local, type) }()
                        }
                    }
                }
            }
        }
        Box(Modifier.weight(1f).fillMaxWidth()) {
            val local = file
            val problem = failed
            when {
                problem != null -> Middle {
                    Text(problem, style = Type.body, textAlign = TextAlign.Center)
                    KalaButton(stringResource(R.string.try_again), { attempt++ }, Modifier.padding(top = Space.m), height = 48.dp)
                }
                local == null -> Middle {
                    Text(stringResource(R.string.bringing), style = Type.secondary, color = p.inkSecond)
                    LinearProgressIndicator(
                        { done }, Modifier.widthIn(max = 320.dp).fillMaxWidth().padding(top = Space.s),
                        color = p.sageText, trackColor = p.fill,
                    )
                }
                else -> {
                    when (val s = shown) {
                        null -> {}
                        is Shown.Page -> if (source) Lines(remember(s) { s.html.split('\n') }) else Column {
                            if (remember(s) { hasScript(s.html) }) {
                                // Else there is an empty place where the script draws, and nobody knows why.
                                Row(Modifier.padding(start = Space.page, end = Space.xs), verticalAlignment = Alignment.CenterVertically) {
                                    Text(stringResource(R.string.script_not_run), Modifier.weight(1f), style = Type.footnote, color = p.inkSecond)
                                    TextAction(stringResource(R.string.open_with), { openWith(context, model, local, type) })
                                }
                            }
                            Box(Modifier.weight(1f)) { PageView(s.html) }
                        }
                        is Shown.Picture -> Picture(s.file, name)
                        is Shown.Lines -> Lines(s.lines)
                        is Shown.Pdf -> Pages(s.file, name)
                        Shown.Other -> Middle {
                            Text(stringResource(R.string.no_preview), style = Type.body, textAlign = TextAlign.Center)
                            KalaButton(
                                stringResource(R.string.open_with), { openWith(context, model, local, type) },
                                Modifier.padding(top = Space.m), height = 48.dp,
                            )
                        }
                    }
                }
            }
        }
        ProblemLine(model)
    }
}

@Composable
private fun Middle(content: @Composable () -> Unit) {
    Column(
        Modifier.fillMaxSize().padding(Space.xl),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.Center,
    ) { content() }
}

/** A picture, as large as fits, that two fingers make larger. */
@Composable
private fun Picture(file: File, name: String) {
    val image by produceState<Bitmap?>(null, file) {
        value = withContext(Dispatchers.IO) { runCatching { upright(ImageDecoder.createSource(file), 4096) }.getOrNull() }
    }
    var scale by remember { mutableFloatStateOf(1f) }
    var at by remember { mutableStateOf(Offset.Zero) }
    image?.let {
        Image(
            it.asImageBitmap(), name,
            Modifier
                .fillMaxSize()
                .pointerInput(Unit) {
                    detectTransformGestures { _, pan, zoom, _ ->
                        scale = (scale * zoom).coerceIn(1f, 8f)
                        at = if (scale == 1f) Offset.Zero else at + pan
                    }
                }
                .graphicsLayer {
                    scaleX = scale
                    scaleY = scale
                    translationX = at.x
                    translationY = at.y
                }
                .testTag("picture"),
            contentScale = ContentScale.Fit,
        )
    }
}

@Composable
private fun Lines(lines: List<String>) {
    val p = kala
    val digits = lines.size.toString().length
    SelectionContainer {
        LazyColumn(Modifier.fillMaxSize().horizontalScroll(rememberScrollState()).testTag("text")) {
            itemsIndexed(lines) { i, line ->
                Text(
                    "${(i + 1).toString().padStart(digits)}  $line",
                    Modifier.padding(horizontal = Space.s), style = Type.monoSmall, color = p.ink, softWrap = false,
                )
            }
        }
    }
}

/** A PDF, drawn by the system a page at a time, as the pages come into view. */
@Composable
private fun Pages(file: File, name: String) {
    val p = kala
    val width = LocalWindowInfo.current.containerSize.width.coerceIn(1, 1600)
    val pdf = remember(file) { runCatching { Pdf(file) }.getOrNull() }
    DisposableEffect(pdf) { onDispose { pdf?.close() } }
    if (pdf == null) {
        // Damaged, or locked with a password: another app may manage it.
        Middle { Text(stringResource(R.string.no_preview), style = Type.body, textAlign = TextAlign.Center) }
        return
    }
    LazyColumn(Modifier.fillMaxSize(), verticalArrangement = Arrangement.spacedBy(Space.xs)) {
        items(pdf.count) { n ->
            val page by produceState<Bitmap?>(null, pdf, n, width) { value = withContext(Dispatchers.IO) { pdf.draw(n, width) } }
            val drawn = page
            if (drawn == null) {
                Box(Modifier.fillMaxWidth().aspectRatio(0.707f).background(p.fill))
            } else {
                Image(
                    drawn.asImageBitmap(), stringResource(R.string.page_of, n + 1, name),
                    Modifier.fillMaxWidth(), contentScale = ContentScale.FillWidth,
                )
            }
        }
    }
}

/** The system's PDF reader has one page open at a time. */
private class Pdf(file: File) : Closeable {
    private val renderer = ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY).let { fd ->
        try {
            PdfRenderer(fd)
        } catch (e: Exception) {
            fd.close()
            throw e
        }
    }
    private var closed = false
    val count = renderer.pageCount

    @Synchronized
    fun draw(n: Int, width: Int): Bitmap? = if (closed) null else runCatching {
        renderer.openPage(n).use { page ->
            val height = width * page.height / page.width.coerceAtLeast(1)
            Bitmap.createBitmap(width, height.coerceAtLeast(1), Bitmap.Config.ARGB_8888).also {
                it.eraseColor(AndroidColor.WHITE)
                page.render(it, null, null, PdfRenderer.Page.RENDER_MODE_FOR_DISPLAY)
            }
        }
    }.getOrNull()

    @Synchronized
    override fun close() {
        closed = true
        renderer.close()
    }
}

private fun uri(context: Context, file: File): Uri =
    FileProvider.getUriForFile(context, "${BuildConfig.APPLICATION_ID}.files", file)

private fun share(context: Context, file: File, mime: String) {
    val send = Intent(Intent.ACTION_SEND)
        .setType(mime)
        .putExtra(Intent.EXTRA_STREAM, uri(context, file))
        .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
    context.startActivity(Intent.createChooser(send, null))
}

private fun openWith(context: Context, model: AppModel, file: File, mime: String) {
    val view = Intent(Intent.ACTION_VIEW)
        .setDataAndType(uri(context, file), mime)
        .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
    try {
        context.startActivity(Intent.createChooser(view, null))
    } catch (_: ActivityNotFoundException) {
        model.problem = context.getString(R.string.no_app_for_it)
    }
}
