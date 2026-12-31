// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// What the whole app knows: the machines as the core last told, the asks that wait, and where the
// person is asked to go next. One for the process, so that it outlives the screens.

package to.kala.reach.model

import uniffi.kr_wire.What
import uniffi.kr_wire.RunState
import uniffi.kr_wire.Item
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import android.content.Context
import android.content.Intent
import android.net.Uri
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.channels.ReceiveChannel
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONArray
import org.json.JSONObject
import to.kala.reach.R
import to.kala.reach.push.Notifications
import uniffi.kr_core.AccountCard
import uniffi.kr_core.CoreInterface
import uniffi.kr_core.MachineCard
import uniffi.kr_core.MachineLink
import uniffi.kr_core.Trouble
import uniffi.kr_wire.Answer
import uniffi.kr_wire.Ask
import uniffi.kr_wire.AskOver
import uniffi.kr_wire.AskWhat
import uniffi.kr_wire.Machine
import uniffi.kr_wire.Session
import uniffi.kr_wire.SessionKind
import uniffi.kr_wire.SessionState
import uniffi.kr_wire.Why

data class SessionRef(val machine: String, val session: String)

/** An ask that somebody else ended first, shown a moment longer so that the person learns who. */
data class Overtaken(val open: OpenAsk, val by: String?, val reply: String)

/** An ask together with where it comes from. */
data class OpenAsk(val machine: Machine, val session: Session?, val ask: Ask) {
    /** An ask's id is its machine's own, so what is kept about one is kept under both. */
    val id get() = key(machine.id, ask.id)
    val ref get() = SessionRef(machine.id, ask.session)

    companion object {
        fun key(machine: String, ask: String) = "$machine/$ask"
    }
}

/** The ask of a tapped notification, with its session, and the [older] ones that waited there at the tap. */
class WantedAsk(val ref: SessionRef, val id: String, val older: Set<String> = emptySet()) {
    /** It was in the list once, or was waited for long enough: when it is missing there, it is over. */
    var came by mutableStateOf(false)
    var missed = false

    /** Its computer had to be reached after the tap: once it is there, its list is new. */
    var reached = false

    /** The list may still be the one of before the tap, so the older ones don't show in its place. */
    var alone by mutableStateOf(true)
}

/** What was picked and typed into a card, which stays while the card is drawn again. */
class CardWork(val ref: SessionRef) {
    /** The reason for "Tell instead", while its field is open. */
    var say by mutableStateOf<String?>(null)
    val picked = mutableStateMapOf<String, Set<String>>()
    val typed = mutableStateMapOf<String, String>()

    /** The questions whose answers are secrets. */
    val secrets = HashSet<String>()

    val isEmpty get() = say == null && picked.values.all { it.isEmpty() } && typed.values.all { it.isEmpty() }

    /** What is kept while the app is gone. No answer to a secret question is part of it, typed or picked. */
    fun json(): JSONObject = JSONObject()
        .put("machine", ref.machine).put("session", ref.session).put("say", say)
        .put("picked", JSONObject(picked.filterKeys { it !in secrets }.mapValues { JSONArray(it.value) }))
        .put("typed", JSONObject(typed.filterKeys { it !in secrets }))

    fun restore(kept: JSONObject) {
        say = if (kept.has("say")) kept.getString("say") else null
        val chosen = kept.getJSONObject("picked")
        for (question in chosen.keys()) picked[question] = chosen.getJSONArray(question).strings().toSet()
        val written = kept.getJSONObject("typed")
        for (question in written.keys()) typed[question] = written.getString(question)
    }
}

/**
 * The question before a session ends: what it said would be stopped, and lost. [front] is the
 * program that it was asked of, where one holds the screen; a shell's line changes it all the time.
 * [resumes]: the program can take its conversation up again.
 */
data class Ending(val ref: SessionRef, val stops: String?, val front: ULong?, val unsent: Boolean, val resumes: Boolean)

/** An answer on its way, or confirmed a moment ago. */
data class Answering(val open: OpenAsk, val allows: Boolean, val word: Int, val state: State, val problem: String? = null) {
    enum class State { Sending, Done, Failed }
}

/** Whether the ask is a piece of the screen with keys, which the session's terminal view shows whole. */
val AskWhat.isOnScreen get() = this is AskWhat.InTerminal && (rows.isNotEmpty() || page != null)

/** The name of a page that somebody opened to read. It stands in its session and waits for nothing. */
val Ask.page get() = (what as? AskWhat.InTerminal)?.page

/** A key on its way to what an ask shows, or why the last one wasn't typed. */
data class KeyPress(val refused: String? = null)

sealed interface Go {
    data class Open(val ref: SessionRef) : Go
    data class Machine(val id: String) : Go
    data class Pair(val scan: Boolean, val link: String? = null) : Go
    /** [path] is where in the app, with what follows the question mark: "" for its front page. */
    data class Web(val machine: String, val port: Int, val path: String = "") : Go
    data class File(val machine: String, val path: String, val name: String, val mime: String) : Go
    data object Licences : Go
    data object Account : Go
    data object Back : Go
    data object Home : Go
    /** Nowhere: the app is back in front, and the person looks at the page that is open once all before it is done. */
    data object Look : Go
}

class AppModel(
    private val context: Context,
    val core: CoreInterface,
    val prefs: Prefs,
    val scope: CoroutineScope,
) {
    /** The last list the core gave, shown at once from the state of the last run. */
    var machines by mutableStateOf(core.machines())
        private set

    /** The machines that were away when this phone last knew. */
    private var away by mutableStateOf(prefs.away)

    /** The programs that can take a conversation up again, by what they offered here: at work they don't. */
    private val resuming = HashSet<String>()

    /** It is away, or it was and is only being looked for: its sessions don't come before it does. */
    fun isAway(card: MachineCard) = card.link is MachineLink.Away ||
        (card.link is MachineLink.Connecting || card.link is MachineLink.Offline) && card.machine.id in away

    /** Nobody can go to its sessions from here: it is away, it took this phone off, or it needs a newer app. */
    fun isShut(card: MachineCard) =
        isAway(card) || card.link == MachineLink.Removed || card.link == MachineLink.UpdateApp

    /**
     * A tapped notification waits for the lock screen to go, which the window hears by its focus. A
     * question's sheet is a window of its own and would take that.
     */
    var arriving by mutableStateOf(false)

    private val going = Channel<Go>(Channel.BUFFERED)
    val gone: ReceiveChannel<Go> = going
    fun go(to: Go) {
        // Whoever is in a session of the new machine needs no offer to start one.
        if (to is Go.Open && to.ref.machine == newest) welcome = false
        going.trySend(to)
    }

    /** A line that tells what went wrong with the last thing done. */
    var problem by mutableStateOf<String?>(null)

    /** Asks whose sheet makes way for a page that a link in it opened. */
    private var behindPage by mutableStateOf(setOf<String>())

    /** Asks that are answered or void, until the machine takes them off its list. */
    var withdrawn by mutableStateOf(setOf<String>())
        private set

    val answering = mutableStateMapOf<String, Answering>()

    private val work = HashMap<String, CardWork>()

    fun work(open: OpenAsk) = work.getOrPut(open.id) { CardWork(open.ref) }

    /** What was typed into the cards of a session and never sent. A secret is not among it. */
    fun typedInCards(ref: SessionRef): List<String> = typed(work.values.filter { it.ref == ref })

    private fun typed(cards: List<CardWork>) = cards.flatMap { card ->
        listOfNotNull(card.say) + card.typed.filterKeys { it !in card.secrets }.values
    }.filter { it.isNotBlank() }

    /** How each ask that ended did so, so that a screen showing it can say who was faster. */
    val ended = mutableStateMapOf<String, AskOver>()

    /** The session on screen, whose asks show in its conversation already. */
    var onScreen by mutableStateOf<SessionRef?>(null)
        private set

    fun look(ref: SessionRef?) {
        onScreen = ref
        lookForWanted()
        // Android brings an app that it ended back with the page it was left on. A tapped notification
        // that waits only passes that page.
        if (arriving) return
        // Its notifications have been seen, as far as the screen shows them. A tapped ask counts on the
        // page of its own session, there also before the list of asks has it: nothing looks again then.
        val wanted = wantAsk?.takeIf { it.ref == ref && it.id !in ended && it.id !in withdrawn }?.id
        ref?.let { Notifications.seen(context, it, wanted ?: cards(it).firstOrNull()?.id) }
    }

    /** The ask of a tapped notification: its card comes first. */
    var wantAsk by mutableStateOf<WantedAsk?>(null)

    /**
     * The same on its page, while it waits or its computer is still being reached: no other comes
     * over it. The others have their turn once it is over or its page is left.
     */
    val openedAsk: String?
        get() {
            val wanted = wantAsk?.takeIf { it.ref == onScreen && it.id !in ended && it.id !in withdrawn } ?: return null
            val card = card(wanted.ref.machine)?.takeUnless(::isAway) ?: return null
            return wanted.id.takeIf { card.link != MachineLink.Connected || !wanted.came || wanted.isIn(card) }
        }

    private fun WantedAsk.isIn(card: MachineCard) = card.asks.any { OpenAsk.key(card.machine.id, it.id) == id }

    /** Right after `kr` has started, its first list can come without the tapped ask: that has a moment to come. */
    private fun lookForWanted() {
        val wanted = wantAsk?.takeUnless { it.came } ?: return
        val card = card(wanted.ref.machine) ?: return
        if (card.link != MachineLink.Connected) {
            wanted.reached = true
            return
        }
        if (wanted.isIn(card)) wanted.came = true
        if (wanted.reached) wanted.alone = false
        if (wanted.came || wanted.missed) return
        wanted.missed = true
        scope.launch {
            delay(15_000)
            if (wanted.came) return@launch
            wanted.came = true
            if (wantAsk !== wanted) return@launch
            // `kr` gives a question that its first list came without another name. Its card is on the page.
            val renamed = openAsks.firstOrNull { it.ref == wanted.ref && it.id !in wanted.older } ?: return@launch
            wantAsk = WantedAsk(wanted.ref, renamed.id).also { it.came = true }
        }
    }

    /** The notification of [ask] was tapped. */
    fun opened(ref: SessionRef, ask: String?) {
        wantAsk = ask?.let { id -> WantedAsk(ref, id, openAsks.filter { it.ref == ref && it.id != id }.map { it.id }.toSet()) }
        go(Go.Open(ref))
    }

    /** The machine paired last: it comes first, and is greeted until something is started on it. */
    var newest by mutableStateOf<String?>(null)
    var welcome by mutableStateOf(false)

    /** The new-session sheet, and the machine it starts on. */
    var newSession by mutableStateOf<NewSession?>(null)

    /** Set after the first machine is paired, if the system has never been asked. */
    var offerNotifications by mutableStateOf(false)
    /** The tab of the first screen: Machines or Settings. */
    var homeTab by mutableIntStateOf(0)

    /** Asks that somebody else answered a moment ago. */
    val overtaken = mutableStateMapOf<String, Overtaken>()

    /** When a notification was tapped last, in milliseconds: see [makeWay]. */
    var arrival by mutableLongStateOf(0)
        private set

    /**
     * A tapped notification opens its page, and nothing that was left open may lie over it. Put away is
     * not answered: an offer comes again. The numbers of a new device stay until they are answered.
     */
    fun makeWay() {
        arrival = System.currentTimeMillis()
        newSession = null
        offerNotifications = false
        join?.takeIf { it.asksFirst }?.let {
            (it.kind as? JoinKind.Computer)?.let { new -> offeredNow -= new.device.id }
            join = null
        }
    }

    /** A session to show in its terminal view when it opens. */
    var wantTerminal by mutableStateOf<SessionRef?>(null)

    /** The session on the screen, asked for once more: its conversation is to come up, at its end. */
    var wantEnd by mutableStateOf<SessionRef?>(null)

    private val stores = HashMap<SessionRef, ConversationStore>()

    /** What this phone just started, by session, until that program is in front there. */
    private val onTheWay = mutableStateMapOf<SessionRef, String>()

    /** The account as the core last told it. */
    var account by mutableStateOf(AccountCard(null, emptyList(), emptyList()))
        private set

    /** The account page is up. */
    var accountShown = false

    /** The account's warning has brought its page up, since the app opened. */
    var warned = false

    /** The comparison sheet. */
    var join by mutableStateOf<JoinRequest?>(null)

    /** The request whose comparison was started last. */
    var started: JoinRequest? = null

    /** What rose or was started since the app opened. It does not rise again until the next time. */
    val offeredNow = mutableSetOf<String>()

    private val accountWatch = core.watchAccount(
        AccountRelay {
            account = it
            offerIfNew()
        },
    )

    /** An answer on its way from a notification. Its card may come only when the computer is reached. */
    private class FromNote(val answer: Answer, var onCard: Answering? = null)

    private val fromNote = HashMap<String, FromNote>()

    private val watch = core.watchMachines(
        MachinesRelay(
            list = {
                val gone = machines.map { card -> card.machine.id } - it.map { card -> card.machine.id }.toSet()
                machines = it
                seeResuming(it)
                lookForWanted()
                val now = it.filter(::isAway).mapTo(HashSet()) { card -> card.machine.id }
                if (now != away) {
                    away = now
                    prefs.away = now
                }
                for (machine in gone) Notifications.removed(context, machine)
                showNoteAnswers()
                arrived()
                WebStores.keepOnly(it.map { card -> card.machine.id }.toSet(), prefs)
            },
            over = ::askOver,
        ),
    )

    /** This comes before the list that no longer has the ask. */
    internal fun askOver(machine: String, id: String, over: AskOver) {
        val ask = OpenAsk.key(machine, id)
        val wanted = wantAsk?.takeIf { it.id == ask }
        if (wanted != null && over is AskOver.Gone && card(machine)?.link != MachineLink.Connected) {
            // Only the first list is without it. If `kr` has just started, it can still come.
            wantAsk = WantedAsk(wanted.ref, ask, wanted.older).also { it.alone = false }
        } else {
            ended[ask] = over
        }
        Notifications.answered(context, machine, id)
        // Once somebody's answer counts, a failure no longer matters. Without one it does.
        val counts = over is AskOver.Answered
        if (counts && answering[ask]?.state == Answering.State.Failed) answering.remove(ask)
        if (counts || keys[ask]?.refused == null) keys.remove(ask)
        if (over !is AskOver.Answered || answering.containsKey(ask) || ask in fromNote) return
        // What only showed the screen goes without a word, wherever it was answered.
        val open = openAsks.firstOrNull { it.id == ask }?.takeIf { it.ask.what !is AskWhat.InTerminal } ?: return
        overtake(open, over)
    }

    /** Shows for a moment who answered it. */
    private fun overtake(open: OpenAsk, over: AskOver.Answered) {
        overtaken[open.id] = Overtaken(open, over.`by`, over.reply)
        scope.launch {
            delay(2_500)
            overtaken.remove(open.id)
        }
    }

    // Looking things up.

    /**
     * The name of a program that is on its way in a session: started from this phone and not yet in
     * front, or an agent in front that hasn't said what it can do. Claude Code is so until its
     * question about a new folder is answered.
     */
    fun startingName(ref: SessionRef): String? {
        if (stores[ref]?.items?.let(::nothingOnTheWay) == true) return null
        val session = session(ref)
        if (session != null && session.isAgent && session.commands.isEmpty()) return Words.name(context.resources, session)
        val app = wayIn(ref) ?: return null
        return card(ref.machine)?.apps?.firstOrNull { it.id == app }?.name
    }

    /** A program that this phone started and that isn't in front yet. */
    fun wayIn(ref: SessionRef): String? = onTheWay[ref]?.takeUnless { app -> session(ref)?.let { inFront(app, it) } == true }

    /**
     * Whether the newest command or note says that nothing is starting any more: a command that has
     * run and ended, or the word that Conversation can't follow the program.
     */
    private fun nothingOnTheWay(items: List<Item>): Boolean {
        val what = items.lastOrNull { it.what is What.Ran || it.what is What.Note }?.what
        return what is What.Note && what.bad ||
            // The run of the program in front is left open, or running, until it ends.
            what is What.Ran && what.state != RunState.OPEN && what.state != RunState.RUNNING
    }

    /** An alias reports the program that it runs, not its own name. */
    private fun inFront(app: String, session: Session) =
        if (app.startsWith("alias/")) session.app != "shell" else session.app == app

    /** What has been seen in front is not starting any more, also once it has gone again. */
    private fun arrived() {
        for ((ref, app) in onTheWay.toMap()) {
            if (session(ref)?.let { inFront(app, it) } == true) onTheWay.remove(ref)
        }
    }

    val hasMachines get() = machines.isNotEmpty()

    fun card(machine: String): MachineCard? = machines.firstOrNull { it.machine.id == machine }

    fun session(ref: SessionRef): Session? = card(ref.machine)?.sessions?.firstOrNull { it.id == ref.session }

    /**
     * The sessions that one can go to from [open], in the order of the first screen. Of a computer that
     * is shut, that is only the open one.
     */
    fun sessionsFrom(open: SessionRef): List<SessionRef> = machines.flatMap { card ->
        card.sessions.map { SessionRef(card.machine.id, it.id) }.filter { it == open || !isShut(card) }
    }

    /** Every ask that waits, the one that has waited longest first. */
    val openAsks: List<OpenAsk>
        get() = machines.flatMap { card -> open(card) { it.page == null } }
            .sortedWith(compareBy({ it.ask.since }, { it.id }))

    private fun open(card: MachineCard, which: (Ask) -> Boolean) = card.asks
        .filter { which(it) && OpenAsk.key(card.machine.id, it.id) !in withdrawn }
        .map { ask -> OpenAsk(card.machine, card.sessions.firstOrNull { it.id == ask.session }, ask) }

    /** The session whose terminal is on screen. */
    var inTerminal by mutableStateOf<SessionRef?>(null)

    /**
     * The asks that a sheet which is up may go on showing: of a computer that is there or being
     * reached, as every one is for a moment when the app comes back, and one that was answered,
     * so that an answer that fails says so where it was tapped. One of a computer that is offline
     * stays in its session: it can't be answered now.
     */
    val asksToKeep: List<OpenAsk>
        get() {
            val opened = openedAsk
            return openAsks.filter {
                val link = card(it.ref.machine)?.link
                val there = link == MachineLink.Connected || link is MachineLink.Connecting || link is MachineLink.Offline
                (opened == null || it.id == opened) && (there || it.id in answering) &&
                    // A terminal view already shows what an ask would that is only a piece of its screen.
                    (it.ref != onScreen || it.ref == inTerminal && !it.ask.what.isOnScreen) &&
                    it.id !in putOff && it.id !in behindPage
            }
        }

    /** The asks that should come up by themselves: only those that can be answered now. */
    val asksToShow: List<OpenAsk>
        get() = asksToKeep.filter { card(it.ref.machine)?.link == MachineLink.Connected }

    fun behindPage(ask: String) {
        behindPage = behindPage + ask
    }

    private var putOff by mutableStateOf(prefs.putOff)

    /** "Not now": nor does it hold back the others any longer, if it is the one of a tapped notification. */
    fun putOff(ask: String) {
        staysDown(ask)
        if (wantAsk?.id == ask) wantAsk = null
    }

    /**
     * Its sheet never comes up by itself again. The ask stays on its session's row and in its
     * conversation.
     */
    fun staysDown(ask: String) {
        // A question that went is forgotten here and not when it goes: right after `kr` has started
        // again it isn't in the list for a moment, and then comes back under the same id.
        val kept = machines.flatMap { card ->
            val of = OpenAsk.key(card.machine.id, "")
            putOff.filter { id ->
                id.startsWith(of) && (card.link != MachineLink.Connected || card.asks.any { of + it.id == id })
            }
        }
        putOff = kept.toSet() + ask
        prefs.putOff = putOff
    }

    /** A camera or a picker was asked for: coming back from it is not opening the app again. */
    var picking = false

    /** Whoever comes back from the page that a link opened finds the sheet again. */
    fun backFromPage() {
        behindPage = emptySet()
    }

    /**
     * The cards to draw in a conversation: what waits, and what is being answered and is about to go,
     * and after them a page that somebody opened there.
     */
    fun cards(ref: SessionRef): List<OpenAsk> {
        val cards = openAsks.filter { it.ref == ref }.toMutableList()
        val held = answering.values.filter { it.state != Answering.State.Failed }.map { it.open } +
            overtaken.values.map { it.open }
        for (open in held) {
            if (open.ref == ref && cards.none { it.id == open.id }) cards.add(0, open)
        }
        // Until the tapped one is in the list, an older one in its place would get the Allow that was
        // meant for it.
        val wanted = wantAsk?.takeIf { it.id == openedAsk && it.ref == ref && !it.came }
        if (wanted?.alone == true && cards.none { it.id == wanted.id }) {
            cards.removeAll { it.id in wanted.older && it.id !in answering }
        }
        val page = card(ref.machine)?.let { card -> open(card) { it.session == ref.session && it.page != null } }
        return cards.sortedByDescending { it.id == wantAsk?.id } + page.orEmpty()
    }

    // Answers.

    /** A key pressed on what an ask shows, which doesn't end it: one at a time. */
    val keys = mutableStateMapOf<String, KeyPress>()

    fun press(open: OpenAsk, key: String, seen: ULong) {
        if (keys[open.id]?.let { it.refused == null } == true) return
        keys[open.id] = KeyPress()
        scope.launch {
            try {
                core.answer(open.machine.id, open.ask.id, Answer.Key(key, seen))
                keys.remove(open.id)
            } catch (e: Trouble) {
                // A page that is closing, or that no longer has the key, shows so itself.
                if (e is Trouble.Refused && e.why == Why.NOT_NOW && open.ask.page != null) keys.remove(open.id)
                else keys[open.id] = KeyPress(words(e))
                saysWithoutCard(open, e, R.string.key_too_late)
            }
        }
    }

    /** Shows the session that asks in its terminal view, where anything can be typed. */
    fun openTerminal(open: OpenAsk) {
        wantTerminal = open.ref
        staysDown(open.id)
        // The session on the screen switches its view by itself. Going there again would start it over,
        // in its conversation.
        if (onScreen != open.ref) go(Go.Open(open.ref))
    }

    fun answer(open: OpenAsk, answer: Answer) {
        val sending = sends(open, answer) ?: return
        scope.launch {
            try {
                core.answer(open.machine.id, open.ask.id, answer)
                Notifications.answered(context, open.machine.id, open.ask.id)
                gotThrough(sending)
            } catch (e: Trouble) {
                answering[open.id] = sending.copy(state = Answering.State.Failed, problem = words(e))
                if (!saysWhoWasFaster(open)) saysWithoutCard(open, e, R.string.answer_too_late)
            }
        }
    }

    /**
     * The card has the reason why its answer didn't count. An ask that is over takes its card along,
     * just before the refusal or just after it, and then the app's one line says it: [late] where
     * that is the reason.
     */
    private suspend fun saysWithoutCard(open: OpenAsk, e: Trouble, late: Int) {
        // A page that has closed shows so itself.
        if (open.ask.page != null) return
        withTimeoutOrNull(2_000) { snapshotFlow { openAsks.none { it.id == open.id } }.first { it } } ?: return
        if (ended[open.id] is AskOver.Answered) return
        problem = if (e is Trouble.Refused && e.why == Why.GONE) context.getString(late) else words(e)
    }

    /** The card shows that its answer is on its way. A second one in the same moment is none. */
    private fun sends(open: OpenAsk, answer: Answer): Answering? {
        val state = answering[open.id]?.state
        if (state == Answering.State.Sending || state == Answering.State.Done) return null
        val (allows, word) = when (answer) {
            is Answer.Allow -> true to R.string.allowed
            is Answer.Deny -> false to R.string.denied
            else -> true to R.string.sent
        }
        return Answering(open, allows, word, Answering.State.Sending).also { answering[open.id] = it }
    }

    private suspend fun gotThrough(sent: Answering) {
        val ask = sent.open.id
        // A secret that was typed into the card is not kept.
        work.remove(ask)
        answering[ask] = sent.copy(state = Answering.State.Done)
        delay(900)
        withdrawn = withdrawn + ask
        answering.remove(ask)
    }

    /** Its end came while an answer was on its way that didn't count, so nobody has said yet who was faster. */
    private fun saysWhoWasFaster(open: OpenAsk): Boolean {
        val over = ended[open.id] as? AskOver.Answered ?: return false
        answering.remove(open.id)
        overtake(open, over)
        return true
    }

    /** The answer to [ask] goes out from its notification, and its card shows that like a tap of its own. */
    fun noteSends(ask: String, answer: Answer) {
        fromNote[ask] = FromNote(answer)
        showNoteAnswers()
    }

    private fun showNoteAnswers() {
        if (fromNote.isEmpty()) return
        for (open in openAsks) fromNote[open.id]?.let { if (it.onCard == null) it.onCard = sends(open, it.answer) }
    }

    /**
     * What became of it, and whether a card says so: that it counts, or who was faster. What no card
     * says, the notification does, and a failure in any case.
     */
    fun noteSent(ask: String, arrived: Boolean): Boolean {
        val sent = fromNote.remove(ask)?.onCard
        if (sent == null) {
            // A list that is still on its way may have the ask. An answer from the card ends by itself.
            if (arrived && ask !in answering) withdrawn = withdrawn + ask
            return false
        }
        if (arrived) {
            scope.launch { gotThrough(sent) }
            return true
        }
        answering.remove(ask)
        return saysWhoWasFaster(sent.open)
    }

    /** The asks with an answer on its way from the app: a button, or a key for what is on screen. */
    fun answersOnTheWay(): List<OpenAsk> =
        answering.values.filter { it.state == Answering.State.Sending && it.open.id !in fromNote }.map { it.open } +
            openAsks.filter { keys[it.id]?.refused == null && it.id in keys }

    /**
     * Why an answer that was on its way hasn't got through: the failure's words, or [unsure] while
     * the computer hasn't said; nothing once it has arrived, or the ask is over.
     */
    fun notThrough(ask: String, unsure: String): String? {
        keys[ask]?.let { return it.refused ?: unsure }
        val answer = answering[ask] ?: return null
        return when (answer.state) {
            Answering.State.Sending -> unsure
            Answering.State.Failed -> answer.problem ?: unsure
            Answering.State.Done -> null
        }
    }

    /**
     * Interrupting makes what waits in that session void, so its cards go at once. Should the
     * machine still wait a moment later, they come back.
     */
    fun interrupt(ref: SessionRef) {
        val ids = openAsks.filter { it.ref == ref }.map { it.id }.toSet()
        withdrawn = withdrawn + ids
        scope.launch {
            delay(5_000)
            withdrawn = withdrawn - ids
        }
    }

    // Conversations: one per session, so that coming back shows what was there at once.

    fun conversation(ref: SessionRef): ConversationStore = stores.getOrPut(ref) {
        val store = ConversationStore(core, ref, session(ref), scope, stopped[ref]) { stops(ref, it) }
        kept.remove(ref)?.let { store.restore(it, context.getString(R.string.file_attach_again)) }
        store
    }

    fun forget(ref: SessionRef) {
        stores.remove(ref)?.stop()
        kept.remove(ref)
    }

    /** Where the person stopped reading each session. */
    private var stopped = Stopped.read(prefs.stopped)

    private fun stops(ref: SessionRef, at: Stopped) {
        // Not once the session is missing: a computer that has just started doesn't name them all yet.
        stopped = stopped.filter { (old, was) -> card(old.machine) != null && at.at - was.at < THIRTY_DAYS } + (ref to at)
        prefs.stopped = Stopped.write(stopped)
    }

    /** Drafts from before the app was ended, of sessions that haven't been opened since. */
    private val kept = HashMap<SessionRef, Kept>()

    /** The cards that came back from before the app was ended, by ask. */
    private val brought = HashSet<String>()

    private fun asked() = machines.flatMapTo(HashSet()) { card -> card.asks.map { OpenAsk.key(card.machine.id, it.id) } }

    /** Every message and answer that was begun and not sent. */
    fun unsent(): JSONObject {
        // What was written to a computer that this phone no longer has goes with it.
        val messages = (kept + stores.mapNotNull { (ref, store) -> store.kept?.let { ref to it } })
            .filterKeys { ref -> machines.any { it.machine.id == ref.machine } }
            .map { (ref, draft) -> draft.json().put("machine", ref.machine).put("session", ref.session) }
        // A half-written answer is kept for as long as its question waits.
        val asked = asked()
        val answers = work.filter { (ask, card) -> ask in asked && !card.isEmpty }.mapValues { it.value.json() }
        return JSONObject().put("messages", JSONArray(messages)).put("answers", JSONObject(answers))
    }

    /** Puts back what [unsent] gave. What is here already is newer. */
    fun restore(unsent: JSONObject) {
        val messages = unsent.getJSONArray("messages")
        for (n in 0 until messages.length()) {
            val message = messages.getJSONObject(n)
            val ref = message.ref()
            if (ref !in stores) kept[ref] = Kept.of(message)
        }
        val answers = unsent.getJSONObject("answers")
        for (ask in answers.keys()) {
            if (ask in work) continue
            val card = answers.getJSONObject(ask)
            work[ask] = CardWork(card.ref()).also { it.restore(card) }
            brought += ask
        }
    }

    private fun JSONObject.ref() = SessionRef(getString("machine"), getString("session"))

    // Actions.

    /** What ending a session would stop, or nothing if nothing runs in it. */
    fun wouldStop(session: Session): String? {
        val name = Words.name(context.resources, session)
        // A full-screen program waits idle with what isn't saved.
        if (session.isAgent || session.kind == SessionKind.SCREEN) return name
        // A command that waits for an answer runs as much as one that works.
        if (!session.working && session.state !is SessionState.NeedsYou) return null
        return name
    }

    /** What has to be asked before a session ends, or nothing where nothing is stopped or lost. */
    fun beforeEnd(ref: SessionRef, session: Session): Ending? {
        val stops = stops(ref, session)
        // A card that came back and is asked no more had its answer, from here or from elsewhere.
        val asked = asked()
        val cards = work.filter { (ask, card) -> card.ref == ref && (ask !in brought || ask in asked) }.values
        // A message that failed before the app was started has no conversation here yet.
        val failed = core.machines().any { it.machine.id == ref.machine && ref.session in it.unsent }
        val unsent = failed || ref in kept || stores[ref]?.unsent == true || typed(cards.toList()).isNotEmpty()
        val front = session.front.takeUnless { session.kind == SessionKind.SHELL }
        seeResuming(machines)
        return if (stops == null && !unsent) null else Ending(ref, stops, front, unsent, session.isAgent && session.app in resuming)
    }

    /** A shell's past commands have that picture too, and are no conversation. */
    private fun seeResuming(cards: List<MachineCard>) {
        for (session in cards.flatMap { it.sessions }) {
            if (session.isAgent && session.commands.any { it.icon == "resume" }) session.app?.let { resuming += it }
        }
    }

    /** What ending would stop, as far as this phone can tell. */
    fun stops(ref: SessionRef, session: Session): String? {
        // Without the computer, what the phone knows of the session may be long out of date.
        val connected = card(ref.machine)?.link == MachineLink.Connected
        return wouldStop(session) ?: Words.name(context.resources, session).takeUnless { connected }
    }

    fun end(ref: SessionRef) {
        if (onScreen == ref) go(Go.Back)
        attempt {
            core.close(ref.machine, ref.session)
            forget(ref)
        }
    }

    /** Does something that can fail, and says so in one line if it does. */
    fun attempt(work: suspend () -> Unit) {
        scope.launch {
            try {
                work()
            } catch (e: Trouble) {
                problem = words(e)
            }
        }
    }

    /**
     * Does something at a computer, and says so if that takes long. What has left this phone may
     * still arrive, so the core waits half a minute before it calls it failed.
     */
    suspend fun saysIfSlow(ref: SessionRef, work: suspend () -> Unit) = coroutineScope {
        val name = card(ref.machine)?.machine?.name ?: context.getString(R.string.computer)
        val late = launch {
            delay(5_000)
            slow.add(name)
            try {
                awaitCancellation()
            } finally {
                slow.remove(name)
            }
        }
        try {
            work()
        } finally {
            late.cancel()
        }
    }

    /** The computers that let a tap wait, until they answer or it has failed. */
    val slow = mutableStateListOf<String>()

    /** A session is on its way; a second tap, or a sheet opened again, doesn't start another. */
    var starting by mutableStateOf<String?>(null)
        private set

    /** Why nothing was started, said in the sheet that asked for it: it stays open, with what is in it. */
    var notStarted by mutableStateOf<String?>(null)

    fun startSession(machine: String, app: String?, folder: String?) {
        if (starting != null) return
        starting = machine
        notStarted = null
        // The sheet that asked, if one did. What comes of this moves nobody who has gone on since.
        val asked = newSession
        val card = card(machine)
        // A window opens there too if that was chosen and the computer can show one.
        val window = prefs.openWindow && card?.machine?.canShowWindows == true
        val news = card?.apps?.firstOrNull { it.id == app && it.new }?.id
        scope.launch {
            try {
                val session = core.start(machine, app, folder, window)
                // What was started is no news any more, wherever it was started from.
                news?.let { core.appSeen(machine, it) }
                prefs.lastMachine = machine
                folder?.let { prefs.setLastFolder(machine, it) }
                prefs.setLastApp(machine, app.orEmpty())
                if (machine == newest) welcome = false
                expect(SessionRef(machine, session), app)
                // Whoever put the sheet away meanwhile finds the session in the list.
                if (newSession === asked) {
                    newSession = null
                    go(Go.Open(SessionRef(machine, session)))
                }
            } catch (e: Trouble) {
                if (asked != null && newSession === asked) notStarted = words(e) else problem = words(e)
            } finally {
                starting = null
            }
        }
    }

    private fun expect(ref: SessionRef, app: String?) {
        // An alias for something that is no agent may be done before it is ever seen in front.
        val plain = app == null || app == "shell" ||
            app.startsWith("alias/") && card(ref.machine)?.apps?.firstOrNull { it.id == app }?.agent != true
        if (plain) return
        onTheWay[ref] = app!!
        arrived()
        // A program that ended at once never shows in front. What it printed does.
        scope.launch {
            delay(10_000)
            onTheWay.remove(ref)
        }
    }

    /** A web address that isn't the machine's own goes to the browser. */
    fun openWeb(url: String) {
        val view = Intent(Intent.ACTION_VIEW, Uri.parse(url)).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        runCatching { context.startActivity(view) }
    }

    fun words(e: Throwable): String = troubleWords(e) ?: context.getString(R.string.didnt_work)
}

data class NewSession(val machine: String?, val app: String? = null)

/** The core's errors are whole sentences for the person. */
fun troubleWords(e: Throwable): String? = when (e) {
    is Trouble.Refused -> e.text
    is Trouble.NoAnswer -> e.text
    is Trouble.NotPaired -> e.text
    is Trouble.BadCode -> e.text
    is Trouble.Full -> e.text
    is Trouble.Here -> e.text
    else -> null
}
