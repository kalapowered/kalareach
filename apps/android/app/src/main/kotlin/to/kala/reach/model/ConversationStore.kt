// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// One session's conversation as it comes from the core, and what the person is writing to it.

package to.kala.reach.model

import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.foundation.text.input.setTextAndPlaceCursorAtEnd
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.snapshotFlow
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import uniffi.kr_core.Attachment
import uniffi.kr_core.CoreInterface
import uniffi.kr_core.MachineLink
import uniffi.kr_core.Sending
import uniffi.kr_core.Trouble
import uniffi.kr_wire.Item
import uniffi.kr_wire.ScreenText
import uniffi.kr_wire.Session
import uniffi.kr_wire.SessionKind
import uniffi.kr_wire.What
import uniffi.kr_wire.When
import java.io.File
import java.util.UUID

/**
 * The number of no program. Words typed while a program was on its way are for it: should it never
 * come, the computer refuses them as sent to another one, and they don't go to the shell unasked.
 */
private const val COMING: ULong = 0uL

/** A file on its way to the machine, or there already, and named in the message as [name]. */
data class PendingFile(val key: String, val name: String, val local: File?, val state: State) {
    sealed interface State {
        data class Uploading(val part: Float) : State
        data class Ready(val attachment: Attachment) : State
        data class Failed(val why: String) : State
    }
}

class ConversationStore(
    private val core: CoreInterface,
    val ref: SessionRef,
    session: Session?,
    private val scope: CoroutineScope,
    /** Where the person stopped reading, before the app was started. */
    private var stopped: Stopped? = null,
    private val stops: (Stopped) -> Unit = {},
) {
    var items by mutableStateOf(listOf<Item>())
        private set
    var older by mutableStateOf(false)
        private set
    var loadingOlder by mutableStateOf(false)
        private set
    var sending by mutableStateOf(listOf<Sending>())
        private set
    var session by mutableStateOf(session)
        private set
    var screen by mutableStateOf<ScreenText?>(null)
        private set
    var link by mutableStateOf<MachineLink>(MachineLink.Connected)
        private set
    var ended by mutableStateOf(false)
        private set

    /** The first items have arrived, so an empty list really is empty. */
    var loaded by mutableStateOf(false)
        private set

    /** Goes up with every change at the end, so the screen can follow it. */
    var changes by mutableIntStateOf(0)
        private set

    /** Held messages with a button on its way: neither goes twice, also after the row was scrolled away. */
    val pressing = mutableStateMapOf<String, Boolean>()
    /** All that agents said in long rows that were opened to their end, by the item, with the state of it that this is of. */
    val said = mutableStateMapOf<String, Pair<ULong, String>>()

    /** Send or Delete on a message that was held. The computer then sends what became of it. */
    fun press(command: String, item: String, failed: (Trouble) -> Unit) {
        val front = front ?: return
        if (pressing.put(item, true) != null) return
        scope.launch {
            try {
                core.run(ref.machine, ref.session, front, command, item)
            } catch (e: Trouble) {
                failed(e)
            } finally {
                pressing.remove(item)
            }
        }
    }

    /**
     * What the person is writing, as the field has it. It stays when they leave and come back. There is no
     * second copy: on a busy phone that would be some letters behind when Send is tapped.
     */
    val words = TextFieldState()
    var draft: String
        get() = words.text.toString()
        private set(text) {
            if (text != draft) words.setTextAndPlaceCursorAtEnd(text)
        }
    val files = mutableStateListOf<PendingFile>()
    private val transfers = HashMap<String, TransferRelay>()

    private var handle: uniffi.kr_core.Conversation? = null
    private var screens = 0

    /**
     * The program in front of the session, as the screen shows it. What the person sends goes to
     * that one or to none: another program may have taken its place before the screen says so.
     */
    var front: ULong? = session?.front

    /** The program that the draft was begun over: it goes there, also once that one has left. */
    var meant: ULong? = null
        private set

    /** The program that was on its way when the draft was begun. */
    var awaited: String? = null
        private set

    /**
     * Notes what a draft is written over. While a program that was started isn't in front yet,
     * [coming] names it, and the draft is for that one and nothing that runs on the way there.
     */
    fun noteDraft(ready: Boolean, coming: String?) {
        // A file that waits in the bar for its name pins no program.
        if (draft.isEmpty() && (files.isEmpty() || !takesUnnamed)) {
            meant = null
        } else if (meant == null) {
            if (coming != null) {
                meant = COMING
                awaited = coming
            } else if (ready || session?.isAgent == true) {
                meant = front
            }
        } else if (meant == COMING && hasCome()) {
            // The front of what was just judged: the list may be a step behind the conversation.
            meant = session?.front ?: front
        }
    }

    /** That program itself is in front. An alias is known only by the agent that it runs. */
    private fun hasCome(): Boolean {
        val session = session ?: return false
        val app = awaited
        return if (app == null || app.startsWith("alias/")) session.isAgent else session.app == app
    }

    /** The draft as it is kept while the app is gone, or nothing where there is none. */
    val kept: Kept?
        get() = Kept(draft, meant, awaited, files.map { it.name }).takeIf { draft.isNotEmpty() || files.isNotEmpty() }

    /** What was kept of a draft while the app was gone. */
    fun restore(kept: Kept, gone: String) {
        draft = kept.text
        meant = kept.over
        awaited = kept.awaited
        for (name in kept.files) {
            files.add(PendingFile(UUID.randomUUID().toString(), name, null, PendingFile.State.Failed(gone)))
        }
    }

    /**
     * A screen shows it. The machine takes a followed session for one that the person is looking
     * at, and sends no push for it, so it is followed only while a screen is up.
     */
    fun show() {
        if (screens++ > 0) return
        comesBack()
        watch()
    }

    /** Also after an end: a session that is back under the same name is followed again. */
    fun watch() {
        stop()
        ended = false
        // A picture from before may be of a program that has left. The core sends what is there now.
        screen = null
        handle = core.watchConversation(ref.machine, ref.session, ConversationRelay(::take))
    }

    fun hide() {
        if (--screens > 0) return
        reads(false)
        stopLooking()
        stop()
    }

    fun stop() {
        handle?.stop()
        handle = null
    }

    private fun take(event: ConversationEvent) {
        when (event) {
            is ConversationEvent.Items -> {
                // Earlier ones, loaded because the person reads back, are nothing new. Nor is what was
                // here before the app was left, which comes again when it is back.
                val first = items.firstOrNull()?.place
                val held = if (event.fresh) items.associateBy { it.id } else emptyMap()
                val new = first == null || event.items.any { (event.fresh || it.place >= first) && held[it.id] != it }
                times.came(event.items)
                merge(event.items, event.fresh)
                older = event.older
                loaded = true
                lookForNew()
                if (new) changes++
            }
            is ConversationEvent.Outbox -> {
                if (event.sending.size > sending.size) changes++
                sending = event.sending
            }
            is ConversationEvent.Now -> session = event.session
            is ConversationEvent.Screen -> screen = event.screen
            is ConversationEvent.Link -> link = event.link
            ConversationEvent.Ended -> ended = true
        }
    }

    /** Items are replaced by id and kept in the order of their place. */
    private fun merge(new: List<Item>, fresh: Boolean) {
        if (fresh) {
            items = new.sortedBy { it.place }
            return
        }
        val list = items.toMutableList()
        val index = HashMap<String, Int>(list.size * 2)
        list.forEachIndexed { i, item -> index[item.id] = i }
        var unsorted = false
        for (item in new) {
            val i = index[item.id]
            if (i != null) {
                unsorted = unsorted || list[i].place != item.place
                list[i] = item
            } else {
                unsorted = unsorted || (list.lastOrNull()?.let { it.place > item.place } ?: false)
                index[item.id] = list.size
                list.add(item)
            }
        }
        if (unsorted) list.sortBy { it.place }
        items = list
    }

    fun loadOlder() {
        if (!older || loadingOlder) return
        loadingOlder = true
        scope.launch {
            handle?.older()
            loadingOlder = false
        }
    }

    /** The whole of a long output; null once no screen follows the conversation. */
    suspend fun output(item: String): String? = handle?.output(item)
    fun seen() {
        handle?.seen()
    }

    // Where the person stopped reading.

    val times = RowTimes()

    /** What came while the person was away. It stays while the page is open. */
    var newSince by mutableStateOf<NewSince?>(null)
        private set

    /** When the person came back, until it is known what is new. */
    private var back: Long? = null
    private var search: Job? = null

    /** The conversation shows its end, or did when another page came over it. */
    var atEnd = false

    /** It shows its end in front of the person, for long enough to read it. */
    private var reading = false

    fun reads(now: Boolean) {
        // While earlier pages are looked through for what is new, the end is not where the person stopped:
        // they haven't seen yet that there is more.
        if (reading && !now && search?.isActive != true) stopsHere()
        reading = now
    }

    private fun stopsHere() {
        // The rest of a text that is still being written comes while the person is away.
        val n = items.indexOfLast { it.stands && (it.what as? What.Wrote)?.writing != true }
        val row = items.getOrNull(n) ?: return
        val time = (n downTo 0).firstNotNullOfOrNull { items[it].began } ?: 0
        stopped = Stopped(row.id, row.place, time, System.currentTimeMillis()).also(stops)
    }

    /** From where they stopped, the person reads on. That is the place until they are at the end again. */
    fun readsOn() {
        reading = false
        stopped = newSince?.at?.also(stops) ?: return
    }

    /** From the terminal. What came meanwhile is here already. */
    fun isBack() {
        comesBack()
        lookForNew()
    }

    private fun comesBack() {
        // Who left in the middle of what was new finds the page as it was.
        if (newSince == null || atEnd) back = System.currentTimeMillis()
    }

    private fun lookForNew() {
        val stopped = stopped ?: return
        if (back == null || search?.isActive == true) return
        if (!older || stopped.isIn(items)) return findNew(stopped)
        // Only the last rows are here, as after the app was ended.
        search = scope.launch {
            while (older && !stopped.isIn(items)) {
                val first = items.firstOrNull()?.place
                loadOlder()
                val more = withTimeoutOrNull(1_000) { snapshotFlow { items.firstOrNull()?.place != first || !older }.first { it } }
                if (more == null) {
                    if (link == MachineLink.Connected) break
                    snapshotFlow { link }.first { it == MachineLink.Connected }
                }
            }
            findNew(stopped)
        }
    }

    private fun findNew(stopped: Stopped) {
        val back = back ?: return
        val next = stopped.next(items) ?: return
        this.back = null
        // It came before the person's eyes. A step may have begun long before.
        val came = next.at.toLong()
        if (came >= back) return
        // The person was quicker and reads further up, where a line stands already.
        if (newSince != null && !atEnd) return
        // The page may have been left before all that had come was there.
        newSince = NewSince(next.place, if (came > 0) minOf(stopped.at, came) else stopped.at, stopped)
    }

    private fun stopLooking() {
        search?.cancel()
        back = null
    }

    /** The page is closed, and not only covered by another one. */
    fun closed() {
        newSince = null
    }

    /** [front] is the program that was in front when the button was touched. */
    fun retry(id: String, front: ULong) {
        handle?.retry(id, front)
    }

    fun cancel(id: String) {
        handle?.cancel(id)
    }

    // Attachments.

    /**
     * Names a file at once, so that a message can't leave without it, then copies it and brings it
     * to the machine. The name is made unique among the attached ones.
     */
    fun attach(wanted: String, unreadable: String, copy: suspend () -> File?) {
        var name = wanted.replace('[', '(').replace(']', ')').ifBlank { "file" }
        val dot = name.lastIndexOf('.')
        val stem = if (dot > 0) name.substring(0, dot) else name
        val ext = if (dot > 0) name.substring(dot) else ""
        var n = 2
        while (files.any { it.name == name }) {
            name = "$stem $n$ext"
            n++
        }
        val key = UUID.randomUUID().toString()
        files.add(PendingFile(key, name, null, PendingFile.State.Uploading(0f)))
        scope.launch {
            val local = copy()
            // It may have been taken off meanwhile.
            val i = files.indexOfFirst { it.key == key }
            if (i < 0) return@launch
            if (local == null) {
                set(key, PendingFile.State.Failed(unreadable))
            } else {
                files[i] = files[i].copy(local = local)
                upload(key)
            }
        }
    }

    fun upload(key: String) {
        val file = files.firstOrNull { it.key == key } ?: return
        val local = file.local ?: return
        set(key, PendingFile.State.Uploading(0f))
        val relay = TransferRelay { part ->
            if (files.firstOrNull { it.key == key }?.state is PendingFile.State.Uploading) {
                set(key, PendingFile.State.Uploading(part))
            }
        }
        transfers[key] = relay
        scope.launch {
            try {
                val attachment = core.upload(ref.machine, ref.session, local.path, file.name, relay)
                set(key, PendingFile.State.Ready(attachment))
            } catch (e: Trouble) {
                set(key, PendingFile.State.Failed(troubleWords(e).orEmpty()))
            }
            transfers.remove(key)
        }
    }

    fun remove(key: String) {
        transfers.remove(key)?.stop()
        val file = files.firstOrNull { it.key == key } ?: return
        draft = draft.replace("[${file.name}]", "")
        files.removeAll { it.key == key }
        discard(file)
    }

    /** Each copy sits in a folder of its own. */
    private fun discard(file: PendingFile) {
        file.local?.parentFile?.deleteRecursively()
    }

    private fun set(key: String, state: PendingFile.State) {
        val i = files.indexOfFirst { it.key == key }
        if (i >= 0) files[i] = files[i].copy(state = state)
    }

    // Saying.

    val uploading get() = files.any { it.state is PendingFile.State.Uploading }

    /** Something of the person's that hasn't arrived, and would go with the session. */
    val unsent
        get() = draft.isNotBlank() || files.isNotEmpty() ||
            // What is on its way is not among it: the list may be old, and it arrives by itself.
            sending.any { it.failed != null || it.waiting } ||
            items.any { (it.what as? What.Said)?.held == true }

    /** How many of the chosen files have no name yet, so that a message can't leave without them. */
    var naming by mutableIntStateOf(0)

    /** What is typed into a full-screen program goes as it is: spaces and new lines count there. */
    private val asTyped get() = session?.kind == SessionKind.SCREEN

    /** Some programs take files that the text doesn't name. Anything else would lose them. */
    private val takesUnnamed: Boolean
        get() = session?.takesFiles == true

    /** Whether a file goes with the message. One that doesn't stays in the bar. */
    private fun goes(file: PendingFile) =
        file.state is PendingFile.State.Ready && (takesUnnamed || "[${file.name}]" in draft)

    val canSend: Boolean
        get() {
            val words = if (asTyped) draft.isNotEmpty() else draft.isNotBlank()
            // A message doesn't leave naming a file that didn't arrive.
            val missing = files.any { it.state is PendingFile.State.Failed && "[${it.name}]" in draft }
            return !uploading && naming == 0 && !missing && (words || files.any(::goes))
        }

    /** For what goes on when the screen is gone. */
    fun launch(work: suspend CoroutineScope.() -> Unit) {
        scope.launch(block = work)
    }

    /**
     * Clears the bar at once; the core shows the message as on its way. It goes to the program it was
     * written over. If that one has left, the computer says so, and "Send again" is then a choice
     * made seeing what is there now.
     */
    fun send(how: When): Boolean {
        val front = meant ?: front ?: return false
        if (!canSend) return false
        meant = null
        val gone = files.filter(::goes)
        val attached = gone.map { (it.state as PendingFile.State.Ready).attachment }
        val text = if (asTyped) draft else draft.trim()
        draft = ""
        files.removeAll(gone)
        // What comes now is the answer.
        stopLooking()
        core.say(ref.machine, ref.session, front, text, attached, how)
        gone.forEach(::discard)
        return true
    }
}
