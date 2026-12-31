// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A core that talks to no machine: it answers from the demo data, with the small delays that a
// real one has, so that every screen and state can be seen and tried.

package to.kala.reach.fake

import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.os.Handler
import android.os.Looper
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.delay
import uniffi.kr_core.AccountCard
import uniffi.kr_core.Unconfirmed
import uniffi.kr_core.Waiting
import uniffi.kr_core.HowCut
import uniffi.kr_core.AccountListener
import uniffi.kr_core.AccountWatch
import uniffi.kr_core.Conversation
import uniffi.kr_core.JoinListener
import uniffi.kr_core.JoinStep
import uniffi.kr_core.Joining
import uniffi.kr_core.ConversationListener
import uniffi.kr_core.CoreInterface
import uniffi.kr_core.MachineCard
import uniffi.kr_core.MachineLink
import uniffi.kr_core.MachinesListener
import uniffi.kr_core.NoHandle
import uniffi.kr_core.PairListener
import uniffi.kr_core.PairStep
import uniffi.kr_core.PushToken
import uniffi.kr_core.RemoteTerminal
import uniffi.kr_core.Sending
import uniffi.kr_core.TerminalScreen
import uniffi.kr_core.TransferProgress
import uniffi.kr_core.Trouble
import uniffi.kr_core.Watch
import uniffi.kr_core.WebApp
import uniffi.kr_core.WebProxy
import uniffi.kr_wire.Ask
import uniffi.kr_wire.Answer
import uniffi.kr_core.Attachment
import uniffi.kr_wire.FileRef
import uniffi.kr_wire.InstalledApp
import uniffi.kr_wire.Item
import uniffi.kr_wire.MachineSettings
import uniffi.kr_wire.PaletteCommand
import uniffi.kr_core.PaletteEntry
import uniffi.kr_wire.Phone
import uniffi.kr_wire.ScreenText
import uniffi.kr_wire.Session
import uniffi.kr_wire.SessionKind
import uniffi.kr_wire.SessionState
import uniffi.kr_wire.Spot
import uniffi.kr_wire.TermSize
import uniffi.kr_wire.What
import uniffi.kr_wire.When
import uniffi.kr_wire.Why
import java.io.File
import java.net.InetAddress
import java.net.ServerSocket
import java.util.UUID
import kotlin.concurrent.thread

class FakeCore(private val context: Context, private val scenario: String) : CoreInterface {
    private val main = Handler(Looper.getMainLooper())
    private var cards = FakeData.scenario(scenario).map { FakeData.sent(it) }
        set(value) {
            field = value.map { card -> FakeData.sent(card) { itemsOf(card.machine.id, it) } }
        }
    private val machinesListeners = mutableListOf<MachinesListener>()
    private val items = HashMap<String, MutableList<Item>>()
    private val conversations = HashMap<String, MutableList<ConversationListener>>()
    private var screen: ScreenText = FakeData.screen()
    private val pinned = mutableListOf<String>()
    private val hidden = mutableSetOf<String>()
    private var made = 0
    private var account = FakeData.account(scenario)
    private val accountListeners = mutableListOf<AccountListener>()

    private fun later(millis: Long = 0, work: () -> Unit) {
        main.postDelayed(work, millis)
    }

    private fun tell() = later {
        for (listener in machinesListeners.toList()) listener.machines(cards)
    }

    private fun change(machine: String, edit: (MachineCard) -> MachineCard) {
        cards = cards.map { if (it.machine.id == machine) edit(it) else it }
        tell()
    }

    private fun session(machine: String, id: String, edit: (Session) -> Session) {
        change(machine) { card -> card.copy(sessions = card.sessions.map { if (it.id == id) edit(it) else it }) }
        later {
            val now = cards.firstOrNull { it.machine.id == machine }?.sessions?.firstOrNull { it.id == id } ?: return@later
            for (listener in conversations["$machine/$id"].orEmpty()) listener.session(now)
        }
    }

    private fun itemsOf(machine: String, session: String) = items.getOrPut("$machine/$session") {
        when {
            scenario == "agents" && session == "claude" -> FakeData.agents()
            scenario.startsWith("lead") && session == "claude" -> FakeData.lead()
            scenario == "held" && session == "codex" -> FakeData.items(session) + FakeData.held()
            else -> FakeData.items(session)
        }.toMutableList()
    }

    // As the computer does: what became of a held message comes back as items.
    private fun held(machine: String, session: String, command: String, id: String?) {
        val list = itemsOf(machine, session)
        val at = list.indexOfFirst { it.id == id }
        val said = list.getOrNull(at)?.what as? What.Said ?: throw Trouble.Refused(Why.GONE, "That message isn't waiting any more.")
        if (command == "held/send" && said.text.startsWith("And tag")) {
            throw Trouble.Refused(Why.NOT_NOW, "That message was written in another conversation, so it wasn't sent.")
        }
        if (command == "held/delete") list.removeAt(at) else list[at] = list[at].copy(what = said.copy(held = false))
        val now = list.toList()
        later { for (listener in conversations["$machine/$session"].orEmpty()) listener.items(now, true, false) }
    }

    fun add(machine: String, session: String, what: What) {
        val list = itemsOf(machine, session)
        val n = (list.maxOfOrNull { it.place.toInt() } ?: 0) + 1
        val item = FakeData.item(n, what, 0).copy(id = "new-${++made}")
        list.add(item)
        later {
            for (listener in conversations["$machine/$session"].orEmpty()) listener.items(listOf(item), false, false)
        }
    }

    /** For a test: a row says something else from now on. */
    fun says(session: String, id: String, what: What) {
        val list = itemsOf("studio", session)
        val at = list.indexOfFirst { it.id == id }
        list[at] = list[at].copy(what = what, rev = list[at].rev + 1u)
        later { for (listener in conversations["studio/$session"].orEmpty()) listener.items(listOf(list[at]), false, false) }
    }

    /** For a test: the whole of an output comes only once this is complete. */
    var outputs = CompletableDeferred(Unit)

    /** What an agent reported, whole. */
    var report = FakeData.report()

    /** Whether the app has its connections up. */
    @Volatile
    var active = false
        private set

    override fun active(active: Boolean) {
        // Leading other agents goes on without the phone: "lead-60" makes 60 rows each time that it is away.
        val rows = scenario.substringAfter("lead-", "").toIntOrNull()
        if (this.active && !active && rows != null) {
            val last = itemsOf("studio", "claude").maxOfOrNull { it.place.toInt() } ?: 0
            comes("studio", "claude", FakeData.since(last + 1, rows), quietly = true)
        }
        this.active = active
    }

    /** For a test: how many rows of a conversation come at once. Those before them come when they are asked for. */
    var atOnce = Int.MAX_VALUE

    /** How long a page of earlier rows takes, in milliseconds. */
    var pageTakes = 60L

    /** For a test: all of a conversation. */
    fun conversation(machine: String, session: String, rows: List<Item>) {
        items["$machine/$session"] = rows.toMutableList()
    }

    /** For a test: these rows are new there, or changed. [quietly]: nobody looks at the time. */
    fun comes(machine: String, session: String, rows: List<Item>, quietly: Boolean = false) {
        val ids = rows.mapTo(HashSet()) { it.id }
        val list = itemsOf(machine, session)
        list.removeAll { it.id in ids }
        list += rows
        list.sortBy { it.place }
        if (!quietly) later { for (listener in conversations["$machine/$session"].orEmpty()) listener.items(rows, false, false) }
    }

    /** A computer that nothing reaches: an answer waits for [givesUp] and then hasn't arrived, a
     *  message waits for good. The "unreachable" scenario, or a test that says so. */
    private var unreachable = scenario == "unreachable"
    var givesUp = CompletableDeferred<Unit>()
        private set

    /** For a test: the first computer's connection goes, or is back. */
    fun reaches(reached: Boolean) {
        change("studio") { it.copy(link = if (reached) MachineLink.Connected else MachineLink.Connecting(FakeData.ago(0))) }
    }

    /** For a test: a message that begins with "refuse" is under way until this is complete. */
    var refuses = CompletableDeferred(Unit)

    /** For a test: a message waits for the connection before it is under way. */
    var waits = false

    /** For a test: what the first computer asks from now on. */
    fun asks(asks: List<Ask>) = change("studio") { it.copy(asks = asks) }

    /** What the program of a session takes the ground of its terminal for. */
    fun ground(session: String, dark: Boolean?) = session("studio", session) { it.copy(dark = dark) }

    /** For a test, whichever scenario runs: the first computer asks again, and nothing reaches it. */
    fun outOfReach() {
        unreachable = true
        givesUp = CompletableDeferred()
        waiting.clear()
        asks(FakeData.scenario("demo")[0].asks)
    }

    fun inReach() {
        unreachable = false
        waiting.clear()
        asks(emptyList())
    }

    private fun nowAccount(card: AccountCard) {
        account = card
        later { for (listener in accountListeners.toList()) listener.account(account) }
    }

    override fun watchAccount(listener: AccountListener): AccountWatch {
        accountListeners.add(listener)
        later { listener.account(account) }
        return object : AccountWatch(NoHandle) {
            override fun stop() {
                accountListeners.remove(listener)
            }
        }
    }

    override suspend fun sendCode(email: String) = delay(300)

    override suspend fun signIn(email: String, code: String): AccountCard {
        if (email.startsWith("full@")) throw Trouble.Full("This account is full.")
        return signInAlone(email, code)
    }

    override suspend fun signInAlone(email: String, code: String): AccountCard {
        delay(300)
        if (code != "123456") throw Trouble.BadCode("That isn't the code. Try again.")
        val signed = FakeData.account("account").copy(email = email)
        nowAccount(signed)
        return signed
    }

    override suspend fun signOut() = nowAccount(AccountCard(null, emptyList(), emptyList()))

    override suspend fun deleteAccount() = signOut()

    override suspend fun refreshAccount() {}

    override suspend fun removeDevice(device: String) {
        val phone = account.devices.firstOrNull { it.id == device && !it.computer }
        // The demo's computer is off.
        val deaf = phone?.getsInto.orEmpty().map { Waiting(phone!!.name, it, HowCut.OFF) }
        val devices = account.devices.filterNot { it.id == device }
        nowAccount(account.copy(devices = devices, waiting = account.waiting + deaf))
    }

    override fun addComputer(device: String, listener: JoinListener) = compare(device, listener)

    override fun addPhone(device: String, listener: JoinListener) = compare(device, listener)

    override fun waitToBeAdded(listener: JoinListener) = compare(null, listener)

    override fun confirmLetIn() = nowAccount(account.copy(letIn = null))

    override suspend fun rejectLetIn() = signOut()

    override fun dismissWarning() = nowAccount(account.copy(warning = null))

    override fun hideWaiting(line: Waiting) = nowAccount(account.copy(waiting = account.waiting - line))

    /**
     * Shows numbers, three for a computer and six for a new phone, and says yes a moment after one is
     * tapped. A phone that waits shows one, and is let in a moment later.
     */
    private fun compare(device: String?, listener: JoinListener): Joining {
        val computer = account.devices.any { it.id == device && it.computer }
        val name = account.devices.firstOrNull { it.id == device }?.name ?: "Riley's iPad"
        var stopped = false
        val three = listOf("408 113", "271 828", "930 562")
        val numbers = if (computer) three else three + listOf("117 394", "605 248", "852 076")
        later { listener.step(JoinStep.Connecting) }
        later(700) {
            if (!stopped) listener.step(if (device == null) JoinStep.Show("408 113") else JoinStep.Pick(numbers))
        }
        if (device == null) later(3_200) {
            if (stopped) return@later
            nowAccount(account.copy(letIn = "Riley's iPad"))
            listener.step(JoinStep.Done("Riley's iPad"))
        }
        return object : Joining(NoHandle) {
            override fun notMe() = listener.step(JoinStep.Failed("Nothing was let in. If you didn't just sign in on another phone, somebody can read your email: change its password.", again = false))

            override fun pick(number: String) {
                listener.step(if (computer) JoinStep.Digits("47") else JoinStep.Confirming)
                later(if (computer) 3_000 else 1_000) {
                    if (stopped) return@later
                    nowAccount(account.copy(devices = account.devices.map { if (it.id == device) it.copy(here = true) else it }))
                    listener.step(JoinStep.Done(name))
                }
            }

            override fun stop() {
                stopped = true
            }
        }
    }

    override fun networkChanged(online: Boolean) {}

    override fun pushWaiting(): List<String> = emptyList()

    override fun pushBusy(): Boolean = false

    override fun machines(): List<MachineCard> = cards

    override fun watchMachines(listener: MachinesListener): Watch {
        machinesListeners.add(listener)
        later { listener.machines(cards) }
        return object : Watch(NoHandle) {
            override fun stop() {
                machinesListeners.remove(listener)
            }
        }
    }

    override fun watchConversation(machine: String, session: String, listener: ConversationListener): Conversation {
        val key = "$machine/$session"
        conversations.getOrPut(key) { mutableListOf() }.add(listener)
        var first = 0
        later(60) {
            val card = cards.firstOrNull { it.machine.id == machine } ?: return@later
            listener.link(card.link)
            val now = card.sessions.firstOrNull { it.id == session }
            if (now == null) {
                listener.ended()
                return@later
            }
            listener.session(now)
            val all = itemsOf(machine, session)
            first = (all.size - atOnce.coerceAtMost(all.size))
            listener.items(all.drop(first), true, first > 0)
            if (now.kind == SessionKind.SCREEN) listener.screen(screen)
        }
        return object : Conversation(NoHandle) {
            override fun cancel(sending: String) = listener.sending(emptyList())
            override suspend fun older() {
                val end = first
                first = (end - 60).coerceAtLeast(0)
                val rows = itemsOf(machine, session).subList(first, end).toList()
                later(pageTakes) { listener.items(rows, false, first > 0) }
            }
            override suspend fun output(item: String): String {
                delay(300)
                outputs.await()
                if (scenario == "agents" && item == "item-4") return report
                return (1..120).joinToString("\n") { "   Compiling crate-$it v0.1.0" }
            }
            override fun retry(sending: String, front: ULong) {
                val again = refused?.copy(failed = null, after = null) ?: return
                listener.sending(listOf(again))
                refuse(key, again)
            }
            override fun seen() {}
            override fun stop() {
                conversations[key]?.remove(listener)
            }
        }
    }

    override suspend fun answer(machine: String, ask: String, answer: Answer) {
        delay(600)
        if (unreachable) {
            givesUp.await()
            throw Trouble.NoAnswer("Can't reach Studio Mac. Check that it is on and online.")
        }
        val waiting = cards.firstOrNull { it.machine.id == machine }?.asks?.firstOrNull { it.id == ask }
            ?: throw Trouble.Refused(uniffi.kr_wire.Why.GONE, "That is no longer waiting.")
        val screen = waiting.what as? uniffi.kr_wire.AskWhat.InTerminal
        if (answer is Answer.Key && screen != null && answer.key in listOf("up", "down")) {
            val marked = screen.rows.indexOfFirst { "❯" in it } - 2 + if (answer.key == "up") -1 else 1
            val next = FakeData.menu(marked.coerceIn(1, 3), screen.seen + 1uL)
            change(machine) { card -> card.copy(asks = card.asks.map { if (it.id == ask) next else it }) }
            return
        }
        change(machine) { card -> card.copy(asks = card.asks.filter { it.id != ask }) }
        val word = when (answer) {
            is Answer.Allow -> "Allowed"
            is Answer.Deny -> "Denied"
            else -> "Answered"
        }
        add(machine, waiting.session, What.Asked(ask, "Run a command", "", word))
        session(machine, waiting.session) { it.copy(state = SessionState.Working(FakeData.ago(0)), line = "Carrying on") }
    }

    private var refused: Sending? = null

    private fun refuse(key: String, sending: Sending) = later(500) {
        val no = uniffi.kr_wire.Failure(Why.NOT_NOW, "Nothing was sent, because the shell still has the line before this one.")
        val last = itemsOf(key.substringBefore('/'), key.substringAfter('/')).maxOfOrNull { it.place } ?: 0uL
        val stays = sending.copy(failed = no, waiting = false, after = last)
        refused = stays
        for (l in conversations[key].orEmpty()) l.sending(listOf(stays))
    }

    val waiting = mutableListOf<Unconfirmed>()

    override fun unconfirmed(): List<Unconfirmed> = waiting.toList()

    override fun say(machine: String, session: String, front: ULong, text: String, files: List<Attachment>, `when`: When) {
        // A message to a computer that nothing reaches waits and waits.
        if (unreachable) {
            waiting += Unconfirmed("s-${++made}", machine, session, false, null)
            return
        }
        val listeners = { conversations["$machine/$session"].orEmpty() }
        val sending = Sending("s-${++made}", text, files, null, waits)
        later { for (l in listeners()) l.sending(listOf(sending)) }
        if (text.startsWith("refuse")) {
            refuses.invokeOnCompletion { refuse("$machine/$session", sending) }
            return
        }
        later(500) {
            for (l in listeners()) l.sending(emptyList())
            val card = cards.firstOrNull { it.machine.id == machine }
            val shell = card?.sessions?.firstOrNull { it.id == session }?.kind == SessionKind.SHELL
            if (shell) {
                add(machine, session, What.Ran(text, "", uniffi.kr_wire.RunState.GOOD, "done\n", false, 0, 120uL, null))
            } else {
                add(machine, session, What.Said(text, files.map { it.file }, `when` == When.QUEUE))
                later(900) { add(machine, session, What.Wrote("Noted. I will do that next.", false)) }
            }
        }
    }

    override suspend fun password(machine: String, session: String, prompt: ULong, text: String) {}

    override fun press(machine: String, session: String, front: ULong, keys: List<String>) {
        if ("esc" in keys || "ctrl+c" in keys) {
            change(machine) { card -> card.copy(asks = card.asks.filter { it.session != session }) }
            add(machine, session, What.Note("Stopped", false))
            session(machine, session) { it.copy(state = SessionState.Idle, line = "") }
            return
        }
        val spot = screen.cursor ?: return
        var row = spot.row.toInt()
        var col = spot.col.toInt()
        for (key in keys) {
            when (key) {
                "up" -> row--
                "down" -> row++
                "left" -> col--
                "right" -> col++
            }
        }
        moveCursor(machine, session, front, row.coerceAtLeast(0).toUInt(), col.coerceAtLeast(0).toUInt())
    }

    override fun moveCursor(machine: String, session: String, front: ULong, row: UInt, col: UInt) {
        screen = screen.copy(cursor = Spot(row, col))
        later { for (l in conversations["$machine/$session"].orEmpty()) l.screen(screen) }
    }

    override fun scroll(machine: String, session: String, front: ULong, rows: Int) {}

    override suspend fun run(machine: String, session: String, front: ULong, command: String, value: String?) {
        delay(300)
        val app = command.substringBefore('/')
        if (app == "held") return held(machine, session, command, value)
        if (command.endsWith("/stop")) return press(machine, session, front, listOf("ctrl+c"))
        if (app == "start") {
            val started = cards.first { it.machine.id == machine }.apps.first { "start/${it.id}" == command }
            val kind = kind(started)
            if (kind != SessionKind.SHELL) {
                session(machine, session) {
                    it.copy(title = started.name, app = started.id, kind = kind, takesFiles = kind == SessionKind.AGENT)
                }
                return
            }
            // The shell runs it, and has its prompt back.
            val line = listOfNotNull(started.id, value).joinToString(" ")
            add(machine, session, What.Ran(line, "", uniffi.kr_wire.RunState.GOOD, "", false, 0, 300uL, null))
            return
        }
        add(machine, session, What.Note(command.substringAfter('/') + (value?.let { " $it" } ?: ""), false))
    }

    private fun kind(app: InstalledApp?) = when {
        app?.agent == true -> SessionKind.AGENT
        app?.id == "nano" -> SessionKind.SCREEN
        else -> SessionKind.SHELL
    }

    override suspend fun start(machine: String, app: String?, folder: String?, window: Boolean): String {
        delay(500)
        val id = "new-${++made}"
        val card = cards.first { it.machine.id == machine }
        val installed = card.apps.firstOrNull { it.id == app }
        val new = FakeData.session(
            id, installed?.name ?: "", app, folder ?: card.machine.home, SessionState.Idle, kind = kind(installed))
        change(machine) { it.copy(sessions = listOf(new) + it.sessions) }
        return id
    }

    override suspend fun close(machine: String, session: String) {
        delay(300)
        change(machine) { card ->
            card.copy(sessions = card.sessions.filter { it.id != session }, asks = card.asks.filter { it.session != session })
        }
        later { for (l in conversations["$machine/$session"].orEmpty()) l.ended() }
    }

    override fun appearance(dark: Boolean) {}

    override fun appSeen(machine: String, app: String) =
        change(machine) { card -> card.copy(apps = card.apps.map { if (it.id == app) it.copy(new = false) else it }) }

    override suspend fun folders(machine: String, like: String): List<String> {
        delay(150)
        val home = cards.first { it.machine.id == machine }.machine.home
        return listOf("$home/work/shop", "$home/work/api", "$home/work/site", "$home/Downloads", "$home/Documents")
            .filter { it.contains(like.removePrefix("~"), ignoreCase = true) }
    }

    override fun openPalette(machine: String, session: String) = palette(machine, session)

    override fun palette(machine: String, session: String): List<PaletteEntry> {
        val commands = cards.firstOrNull { it.machine.id == machine }?.sessions?.firstOrNull { it.id == session }?.commands.orEmpty()
        fun entry(c: PaletteCommand) = PaletteEntry(c, c.id in pinned, c.id in hidden)
        val first = pinned.mapNotNull { id -> commands.firstOrNull { it.id == id } }
        return (first + commands.filter { it.id !in pinned }).map(::entry)
    }

    override fun pin(command: String, pinned: Boolean) {
        this.pinned.remove(command)
        if (pinned) this.pinned.add(command)
    }

    override fun hide(command: String, hidden: Boolean) {
        if (hidden) this.hidden.add(command) else this.hidden.remove(command)
    }

    override fun movePin(command: String, to: UInt) {
        if (pinned.remove(command)) pinned.add(to.toInt().coerceAtMost(pinned.size), command)
    }

    override suspend fun pair(code: String, listener: PairListener): String {
        listener.step(PairStep.Looking)
        delay(500)
        listener.step(PairStep.Connecting)
        delay(500)
        if (code.startsWith("bad")) throw Trouble.BadCode("That code didn't work. Check it and try again.")
        listener.step(PairStep.Checking)
        delay(400)
        val base = FakeData.scenario("demo")[0]
        val id = "paired-${++made}"
        listener.step(PairStep.Done(id, "Home Mac"))
        cards = cards + base.copy(machine = base.machine.copy(id = id, name = "Home Mac"), sessions = emptyList(), asks = emptyList())
        tell()
        return id
    }

    override suspend fun removeMachine(machine: String) {
        delay(300)
        cards = cards.filter { it.machine.id != machine }
        tell()
    }

    override suspend fun renameMachine(machine: String, name: String) {
        delay(300)
        change(machine) { it.copy(machine = it.machine.copy(name = name)) }
    }

    override suspend fun setSettings(machine: String, settings: MachineSettings) {
        delay(200)
        change(machine) { it.copy(machine = it.machine.copy(settings = settings)) }
    }

    /** How long a computer takes to say which phones it lets in. */
    var phonesTake = 300L

    override suspend fun phones(machine: String): List<Phone> {
        delay(phonesTake)
        val day = 86_400L
        return listOf(
            Phone("p1", "Riley's Pixel", FakeData.ago(12 * day), FakeData.ago(5), true, true),
            Phone("p2", "Riley's iPad", FakeData.ago(3 * day), FakeData.ago(2 * 3600), false, false),
        )
    }

    override suspend fun removePhone(machine: String, phone: String) {
        delay(300)
    }

    override suspend fun setPushToken(token: PushToken?) {}

    private var finished = true
    override fun notifiesFinished() = finished
    override suspend fun setNotifyFinished(on: Boolean) { finished = on }

    override suspend fun download(machine: String, path: String, progress: TransferProgress): String {
        for (i in 1..5) {
            delay(120)
            if (!progress.progress((i * 20).toULong(), 100uL)) throw Trouble.Here("Stopped.")
        }
        val dir = File(context.filesDir, "core/downloads/${UUID.randomUUID()}").apply { mkdirs() }
        val file = File(dir, path.substringAfterLast('/'))
        if (path.endsWith(".png")) picture(file) else file.writeText(
            "export function Checkout() {\n  const [code, setCode] = useState(\"\");\n  return <Summary code={code} />;\n}\n")
        return file.path
    }

    private fun picture(file: File) {
        val bitmap = Bitmap.createBitmap(900, 600, Bitmap.Config.ARGB_8888)
        val canvas = Canvas(bitmap)
        canvas.drawColor(Color.rgb(240, 239, 235))
        val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply { textSize = 40f }
        listOf("Cart", "Code", "Total").forEachIndexed { i, word ->
            paint.color = if (i == 1) Color.rgb(253, 179, 51) else Color.rgb(68, 112, 95)
            canvas.drawRoundRect(80f + i * 270, 230f, 290f + i * 270, 370f, 24f, 24f, paint)
            paint.color = Color.WHITE
            canvas.drawText(word, 130f + i * 270, 315f, paint)
        }
        file.outputStream().use { bitmap.compress(Bitmap.CompressFormat.PNG, 100, it) }
    }

    override suspend fun upload(machine: String, session: String, path: String, name: String, progress: TransferProgress): Attachment {
        val size = File(path).length()
        for (i in 1..5) {
            delay(150)
            if (!progress.progress((i * 20).toULong(), 100uL)) throw Trouble.Here("Stopped.")
        }
        return Attachment(name, FileRef("${FakeData.HOME}/.kr/files/$name", name, size.toULong(), "application/octet-stream"))
    }

    /** A tiny page on this phone, standing in for the web app of a machine. */
    override suspend fun openWebApp(machine: String, port: UShort): WebApp {
        delay(200)
        val server = ServerSocket(0, 8, InetAddress.getByName("127.0.0.1"))
        thread(isDaemon = true) {
            val page = "<!doctype html><meta name=viewport content='width=device-width'><title>Shop</title>" +
                "<body style='font:17px system-ui;margin:24px'><h1>Shop</h1><p>Total: €42.00</p>" +
                "<input placeholder='Discount code' style='font:inherit;padding:10px;width:100%'>" +
                "<p><a href='/about'>About this shop</a></p>"
            while (!server.isClosed) {
                runCatching {
                    server.accept().use { socket ->
                        socket.getInputStream().bufferedReader().readLine()
                        val body = page.toByteArray()
                        socket.getOutputStream().apply {
                            write("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: ${body.size}\r\nConnection: close\r\n\r\n".toByteArray())
                            write(body)
                            flush()
                        }
                    }
                }
            }
        }
        return object : WebApp(NoHandle) {
            // The web view takes it for the door, whatever address it asks for.
            override fun proxy(path: String) = WebProxy(
                server.localPort.toUShort(), "kalareach", "fake", "fake",
                "http://localhost:${server.localPort}/${path.trimStart('/')}",
            )
            // Nothing ever breaks here.
            override suspend fun cut(): Boolean = awaitCancellation()
            override fun stop() {
                runCatching { server.close() }
            }
        }
    }

    /** All that was typed into a terminal, whichever stream brought it. */
    val typed = StringBuffer()

    override fun terminal(machine: String, session: String, fits: TermSize, screen: TerminalScreen): RemoteTerminal {
        var size = TermSize(96u, 30u)
        val worker = Handler(android.os.HandlerThread("fake-terminal").apply { start() }.looper)
        worker.postDelayed({
            screen.link(MachineLink.Connected)
            screen.size(size)
            screen.clear()
            screen.draw(FakeData.terminal.toByteArray())
        }, 120)
        return object : RemoteTerminal(NoHandle) {
            private var wanted = fits
            private val line = StringBuilder()

            override fun fits(size: TermSize) {
                wanted = size
            }

            override fun typeIn(bytes: ByteArray) {
                typed.append(bytes.decodeToString())
                worker.post {
                    // The terminal takes the phone's size with its input.
                    if (wanted != size) {
                        size = wanted
                        screen.size(size)
                    }
                    for (byte in bytes) {
                        when (byte.toInt()) {
                            13 -> {
                                screen.draw("\r\n${line.ifEmpty { "" }}${if (line.isEmpty()) "" else ": done\r\n"}riley@studio ~/work/shop % ".toByteArray())
                                line.setLength(0)
                            }
                            127 -> if (line.isNotEmpty()) {
                                line.setLength(line.length - 1)
                                screen.draw("\b \b".toByteArray())
                            }
                            else -> {
                                line.append(byte.toInt().toChar())
                                screen.draw(byteArrayOf(byte))
                            }
                        }
                    }
                }
            }

            override fun stop() {
                worker.looper.quitSafely()
            }
        }
    }
}
