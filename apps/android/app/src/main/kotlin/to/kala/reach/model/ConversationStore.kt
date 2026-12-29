// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// One session's conversation as it comes from the core, and what the person is writing to it.

package to.kala.reach.model

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.launch
import uniffi.kr_core.Attachment
import uniffi.kr_core.CoreInterface
import uniffi.kr_core.MachineLink
import uniffi.kr_core.Sending
import uniffi.kr_core.Trouble
import uniffi.kr_wire.Item
import uniffi.kr_wire.ScreenText
import uniffi.kr_wire.Session
import uniffi.kr_wire.When
import java.io.File
import java.util.UUID

/** A file on its way to the machine, or there already, and named in the message as [name]. */
data class PendingFile(val key: String, val name: String, val local: File, val state: State) {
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

    /** What the person is writing. It stays when they leave and come back. */
    var draft by mutableStateOf("")
    val files = mutableStateListOf<PendingFile>()
    private val transfers = HashMap<String, TransferRelay>()

    private var handle: uniffi.kr_core.Conversation? =
        core.watchConversation(ref.machine, ref.session, ConversationRelay(::take))

    fun stop() {
        handle?.stop()
        handle = null
    }

    private fun take(event: ConversationEvent) {
        when (event) {
            is ConversationEvent.Items -> {
                merge(event.items, event.fresh)
                older = event.older
                loaded = true
                loadingOlder = false
                changes++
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

    suspend fun output(item: String): String = handle?.output(item).orEmpty()
    fun seen() {
        handle?.seen()
    }

    fun retry(id: String) {
        val front = session?.front ?: return
        handle?.retry(id, front)
    }

    fun cancel(id: String) {
        handle?.cancel(id)
    }

    // Attachments.

    /** Starts bringing a file to the machine. The name is made unique among the attached ones. */
    fun attach(local: File, wanted: String) {
        var name = wanted.replace('[', '(').replace(']', ')').ifBlank { local.name }
        val dot = name.lastIndexOf('.')
        val stem = if (dot > 0) name.substring(0, dot) else name
        val ext = if (dot > 0) name.substring(dot) else ""
        var n = 2
        while (files.any { it.name == name }) {
            name = "$stem $n$ext"
            n++
        }
        val file = PendingFile(UUID.randomUUID().toString(), name, local, PendingFile.State.Uploading(0f))
        files.add(file)
        upload(file.key)
    }

    fun upload(key: String) {
        val file = files.firstOrNull { it.key == key } ?: return
        set(key, PendingFile.State.Uploading(0f))
        val relay = TransferRelay { part ->
            if (files.firstOrNull { it.key == key }?.state is PendingFile.State.Uploading) {
                set(key, PendingFile.State.Uploading(part))
            }
        }
        transfers[key] = relay
        scope.launch {
            try {
                val attachment = core.upload(ref.machine, ref.session, file.local.path, file.name, relay)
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
    }

    private fun set(key: String, state: PendingFile.State) {
        val i = files.indexOfFirst { it.key == key }
        if (i >= 0) files[i] = files[i].copy(state = state)
    }

    // Saying.

    val uploading get() = files.any { it.state is PendingFile.State.Uploading }

    val canSend: Boolean
        get() = !uploading && (draft.isNotBlank() || files.any { it.state is PendingFile.State.Ready })

    /** Clears the bar at once; the core shows the message as on its way. */
    fun send(how: When): Boolean {
        val front = session?.front ?: return false
        if (!canSend) return false
        val attached = files.mapNotNull { (it.state as? PendingFile.State.Ready)?.attachment }
        val text = draft.trim()
        draft = ""
        files.removeAll { it.state !is PendingFile.State.Failed }
        core.say(ref.machine, ref.session, front, text, attached, how)
        return true
    }
}
