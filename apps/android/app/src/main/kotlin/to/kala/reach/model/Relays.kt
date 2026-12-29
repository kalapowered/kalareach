// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The core calls listeners on its own threads. These bring what it says to the main thread.

package to.kala.reach.model

import android.os.Handler
import android.os.Looper
import uniffi.kr_core.AccountCard
import uniffi.kr_core.AccountListener
import uniffi.kr_core.ConversationListener
import uniffi.kr_core.JoinListener
import uniffi.kr_core.JoinStep
import uniffi.kr_core.MachineCard
import uniffi.kr_core.MachineLink
import uniffi.kr_core.MachinesListener
import uniffi.kr_core.PairListener
import uniffi.kr_core.PairStep
import uniffi.kr_core.Sending
import uniffi.kr_core.TransferProgress
import uniffi.kr_wire.AskOver
import uniffi.kr_wire.Item
import uniffi.kr_wire.ScreenText
import uniffi.kr_wire.Session
import java.util.concurrent.atomic.AtomicBoolean

val mainThread = Handler(Looper.getMainLooper())

fun onMain(block: () -> Unit) {
    if (Looper.myLooper() == Looper.getMainLooper()) block() else mainThread.post(block)
}

class MachinesRelay(
    private val list: (List<MachineCard>) -> Unit,
    private val over: (String, String, AskOver) -> Unit,
) : MachinesListener {
    override fun machines(machines: List<MachineCard>) = onMain { list(machines) }
    override fun askOver(machine: String, ask: String, over: AskOver) = onMain { this.over(machine, ask, over) }
}

sealed interface ConversationEvent {
    data class Items(val items: List<Item>, val fresh: Boolean, val older: Boolean) : ConversationEvent
    data class Outbox(val sending: List<Sending>) : ConversationEvent
    data class Now(val session: Session) : ConversationEvent
    data class Screen(val screen: ScreenText?) : ConversationEvent
    data class Link(val link: MachineLink) : ConversationEvent
    data object Ended : ConversationEvent
}

class ConversationRelay(private val take: (ConversationEvent) -> Unit) : ConversationListener {
    private fun send(event: ConversationEvent) = onMain { take(event) }
    override fun items(items: List<Item>, fresh: Boolean, older: Boolean) = send(ConversationEvent.Items(items, fresh, older))
    override fun sending(sending: List<Sending>) = send(ConversationEvent.Outbox(sending))
    override fun session(session: Session) = send(ConversationEvent.Now(session))
    override fun screen(screen: ScreenText?) = send(ConversationEvent.Screen(screen))
    override fun link(link: MachineLink) = send(ConversationEvent.Link(link))
    override fun ended() = send(ConversationEvent.Ended)
}

class AccountRelay(private val take: (AccountCard) -> Unit) : AccountListener {
    override fun account(account: AccountCard) = onMain { take(account) }
}

class JoinRelay(private val reached: (JoinStep) -> Unit) : JoinListener {
    override fun step(step: JoinStep) = onMain { reached(step) }
}

class PairRelay(private val reached: (PairStep) -> Unit) : PairListener {
    override fun step(step: PairStep) = onMain { reached(step) }
}

/** Progress of a file on its way; [stop] makes the core give up at the next report. */
class TransferRelay(private val fraction: (Float) -> Unit) : TransferProgress {
    private val stopped = AtomicBoolean(false)
    fun stop() = stopped.set(true)
    override fun progress(done: ULong, total: ULong): Boolean {
        val part = if (total == 0uL) 0f else (done.toDouble() / total.toDouble()).toFloat()
        onMain { fraction(part) }
        return !stopped.get()
    }
}
