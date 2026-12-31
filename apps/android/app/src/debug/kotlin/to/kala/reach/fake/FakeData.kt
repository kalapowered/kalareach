// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The demo that the fake core shows: every kind of item and state.

package to.kala.reach.fake

import uniffi.kr_core.AccountCard
import uniffi.kr_core.AccountDevice
import uniffi.kr_core.HowCut
import uniffi.kr_core.MachineCard
import uniffi.kr_core.MachineLink
import uniffi.kr_core.Waiting
import uniffi.kr_wire.Ask
import uniffi.kr_wire.AskWhat
import uniffi.kr_wire.Choice
import uniffi.kr_wire.DetailIs
import uniffi.kr_wire.Does
import uniffi.kr_wire.FileRef
import uniffi.kr_wire.InstalledApp
import uniffi.kr_wire.Item
import uniffi.kr_wire.Machine
import uniffi.kr_wire.MachineSettings
import uniffi.kr_wire.Os
import uniffi.kr_wire.PaletteCommand
import uniffi.kr_wire.PickChoice
import uniffi.kr_wire.Question
import uniffi.kr_wire.RunState
import uniffi.kr_wire.ScreenText
import uniffi.kr_wire.Session
import uniffi.kr_wire.SessionKind
import uniffi.kr_wire.SessionState
import uniffi.kr_wire.Spot
import uniffi.kr_wire.TermSize
import uniffi.kr_wire.TodoEntry
import uniffi.kr_wire.TodoState
import uniffi.kr_wire.What

object FakeData {
    const val HOME = "/Users/riley"

    fun ago(seconds: Long): ULong = (System.currentTimeMillis() - seconds * 1000).toULong()

    private fun machine(id: String, name: String, os: Os = Os.MAC, system: String = "macOS 27.2", home: String = HOME) =
        Machine(id, name, os, system, "0.1.0", home, os != Os.LINUX, false, MachineSettings(false))

    fun session(
        id: String,
        title: String,
        app: String?,
        folder: String,
        state: SessionState,
        line: String = "",
        kind: SessionKind,
        canQueue: Boolean = false,
    ) = Session(
        id, title, app, 1uL, folder, state, line, kind, false, TermSize(96u, 30u), ago(3600), ago(30),
        emptyList(), canQueue, takesFiles = kind == SessionKind.AGENT,
    )

    /** The card as its computer sends it, with what each session offers at this moment and what it did last. */
    fun sent(card: MachineCard, items: (String) -> List<Item> = ::items) = card.copy(
        sessions = card.sessions.map { it.copy(commands = commands(it, card), detail = detail(it, items(it.id))) })

    /** What tells one at rest from the others: the last message to an agent, the last command of a shell. */
    private fun detail(session: Session, items: List<Item>): String {
        val what = items.map { it.what }
        val idle = session.state is SessionState.Idle
        val last = when {
            session.kind == SessionKind.AGENT && (idle || session.state is SessionState.Finished) ->
                what.filterIsInstance<What.Said>().lastOrNull { !it.queued && !it.held }?.text
            session.kind == SessionKind.SHELL && idle -> what.filterIsInstance<What.Ran>().lastOrNull()?.title
            else -> null
        }
        return last.orEmpty()
    }

    private fun command(id: String, name: String, hint: String, icon: String, does: Does = Does.Run) =
        PaletteCommand(id, name, hint, icon, does, 0u)

    private fun choice(id: String, name: String, detail: String = "") = PickChoice(id, name, detail)

    /** A choice whose button says what is on. */
    private fun setting(id: String, name: String, hint: String, icon: String, now: String, choices: List<PickChoice>): PaletteCommand {
        val on = choices.firstOrNull { it.id == now }
        return command(id, if (on == null) name else "$name: ${on.name}", hint, icon, Does.Pick(choices, now))
    }

    /**
     * What `kr` and its plugins offer in a session at this moment, by their own names and in their order. The
     * pictures in the stores show these buttons, so there is none here that a real session doesn't have.
     * FakeData.swift has the same.
     */
    private fun commands(session: Session, card: MachineCard): List<PaletteCommand> {
        val asks = card.asks.any { it.session == session.id }
        val works = session.state is SessionState.Working
        return when (session.app) {
            "claude" -> claude(asks, works)
            "codex" -> codex(asks || works)
            "opencode" -> opencode(asks || works, new = session.state is SessionState.Idle)
            "nano" -> nano
            else -> when {
                session.password != null -> listOf(command("shell/stop", "Stop", "^C", "stop"))
                works -> running
                else -> prompt(card.apps)
            }
        }
    }

    private fun claude(asks: Boolean, works: Boolean): List<PaletteCommand> {
        val stop = command("claude/stop", "Stop", "Esc", "stop")
        if (asks) return listOf(stop)
        val mode = setting(
            "claude/mode", "Mode", "", "plan", "default",
            listOf(
                choice("default", "Ask first", "Asks before it changes or runs something"),
                choice("acceptEdits", "Accept edits", "Changes files itself, asks before commands"),
                choice("plan", "Plan", "Only plans, changes nothing"),
                choice("auto", "Auto", "Decides itself, asks rarely"),
            ),
        )
        val ultracode = command("claude/ultracode", "Turn on Ultracode", "/effort ultracode, uses more tokens", "boost")
        if (works) return listOf(stop, mode, ultracode)
        return listOf(
            setting(
                "claude/model", "Model", "/model", "model", "opus",
                listOf(
                    choice("opus", "Opus", "Opus 5.6 · For complex work and everyday tasks"),
                    choice("fable", "Fable", "Fable 5.2 · For your toughest challenges"),
                    choice("sonnet", "Sonnet", "Sonnet 5.6 · Most efficient for simpler tasks"),
                    choice("haiku", "Haiku", "Haiku 5.5 · Fastest for quick answers"),
                ),
            ),
            mode,
            setting(
                "claude/effort", "Effort", "/effort", "effort", "medium",
                listOf(
                    choice("low", "Low"), choice("medium", "Medium"), choice("high", "High"),
                    choice("xhigh", "Very high"), choice("max", "Maximum"),
                ),
            ),
            ultracode,
            command("claude/new", "New conversation", "/clear", "new"),
            command("claude/compact", "Summarise", "/compact", "compact"),
            command("claude/review", "Review changes", "/review", "review"),
            command("claude/context", "Context", "/context", "context"),
            command("claude/usage", "Usage", "/usage", "usage"),
            command(
                "claude/resume", "Resume", "/resume", "resume",
                Does.Pick(
                    listOf(
                        choice("past-1", "Explain the shipping rates", "2 h ago"),
                        choice("past-2", "Fix the test of the cart", "yesterday"),
                    ),
                    null,
                ),
            ),
            command("claude/init", "Set up CLAUDE.md", "/init", "file"),
            // One that the person wrote.
            command("claude/cmd/release", "release", "/release", "run", Does.Fill("[version]")),
        )
    }

    private fun codex(busy: Boolean): List<PaletteCommand> {
        val settings = listOf(
            setting(
                "codex/model", "Model", "/model", "model", "gpt-6.3-astra",
                listOf(
                    choice("gpt-6.3-astra", "GPT-6.3-Astra", "Our most capable and intuitive model."),
                    choice("gpt-6.2-sol", "GPT-6.2-Sol", "Fast, go-to model for coding and everyday work."),
                ),
            ),
            setting(
                "codex/effort", "Effort", "/model", "effort", "medium",
                listOf(
                    choice("low", "Low", "Fast responses with lighter reasoning"),
                    choice("medium", "Medium", "Balances speed and reasoning depth for everyday tasks"),
                    choice("high", "High", "Greater reasoning depth for complex problems"),
                ),
            ),
            setting(
                "codex/permissions", "Permissions", "/permissions", "permissions", "default",
                listOf(
                    choice("read-only", "Read Only"), choice("default", "Ask for approval"),
                    choice("auto-review", "Approve for me"), choice("full", "Full Access"),
                ),
            ),
            setting(
                "codex/plan", "Plan mode", "/plan", "plan", "default",
                listOf(choice("default", "Off"), choice("plan", "On")),
            ),
        )
        val quit = command("codex/quit", "Quit", "/quit", "exit")
        if (busy) return listOf(command("codex/stop", "Stop", "Esc", "stop")) + settings + quit
        return listOf(
            command("codex/new", "New conversation", "/new", "new"),
            command(
                "codex/resume", "Resume", "/resume", "resume",
                Does.Pick(listOf(choice("past-1", "Why do the uploads time out?", "3 h ago")), null),
            ),
        ) + settings + listOf(
            command("codex/compact", "Summarise", "/compact", "compact"),
            command("codex/review", "Review changes", "/review", "review"),
            command("codex/init", "Set up AGENTS.md", "/init", "file"),
            quit,
        )
    }

    /** Until the first message nothing says which model and mode it takes. */
    private fun opencode(busy: Boolean, new: Boolean): List<PaletteCommand> {
        val settings = listOf(
            setting(
                "opencode/model", "Model", "/models", "model", if (new) "" else "opencode/crux-alpha",
                listOf(
                    choice("opencode/crux-alpha", "Crux-Alpha Free", "opencode"),
                    choice("opencode/flint", "Flint 1.1 Free", "opencode"),
                ),
            ),
            setting(
                "opencode/agent", if (new) "Plan or build" else "Mode", "/agents", "plan", if (new) "" else "build",
                listOf(choice("build", "Build"), choice("plan", "Plan")),
            ),
        )
        val quit = command("opencode/quit", "Quit", "/quit", "exit")
        if (busy) return listOf(command("opencode/stop", "Stop", "Esc", "stop")) + settings + quit
        return listOfNotNull(
            command("opencode/new", "New conversation", "/new", "new").takeUnless { new },
            command(
                "opencode/resume", "Resume", "/sessions", "resume",
                Does.Pick(listOf(choice("past-1", "Write the notes", "4 h ago")), null),
            ),
        ) + settings + listOfNotNull(
            command("opencode/compact", "Summarise", "/compact", "compact").takeUnless { new },
            command("opencode/command/init", "Set up AGENTS.md", "/init", "file"),
            command("opencode/command/review", "Review changes", "/review", "review"),
            command("opencode/command/goal", "Set a goal", "/goal", "run", Does.Fill("The goal, or pause, resume or clear")),
            command("opencode/command/automation", "Set an automation", "/automation", "run", Does.Fill("What to do and when, or list")),
            quit,
        )
    }

    private val nano = listOf(
        command("nano/save", "Save", "^O", "save"),
        command("nano/exit", "Exit", "^X", "exit"),
        command("nano/find", "Find", "^W", "search", Does.Fill("Text to find")),
        command("nano/cut", "Cut line", "^K", ""),
        command("nano/paste", "Paste", "^U", "paste"),
        command("nano/page-up", "Page up", "^Y", ""),
        command("nano/page-down", "Page down", "^V", ""),
        command("nano/line", "Go to line", "^_", "", Does.Fill("Line number")),
        command("nano/justify", "Justify", "^J", ""),
        command("nano/insert", "Read file", "^R", "", Does.Fill("File name")),
        command("nano/position", "Cursor position", "^C", ""),
        command("nano/spell", "Check spelling", "^T", ""),
        command("nano/help", "Help", "^G", "help"),
        command("nano/up", "Up", "↑", ""),
        command("nano/down", "Down", "↓", ""),
        command("nano/left", "Left", "←", ""),
        command("nano/right", "Right", "→", ""),
        command("nano/word-left", "Word left", "^←", ""),
        command("nano/word-right", "Word right", "^→", ""),
    )

    /** A shell that waits for a command. */
    private fun prompt(apps: List<InstalledApp>): List<PaletteCommand> = apps.map { app ->
        if (app.id != "docker") return@map command("start/${app.id}", "Start ${app.name}", app.id, "start")
        val lines = listOf("ps", "ps -a", "images", "compose up", "compose up -d", "compose down", "compose logs -f")
        command("start/docker", "Docker", "docker", "start", Does.Pick(lines.map { choice(it, it) }, null))
    } + listOf(
        command(
            "shell/history", "Past commands", "↑", "resume",
            Does.Pick(listOf("npm test", "cd ~/work/shop", "git status").map { choice(it, it) }, null),
        ),
        command("shell/folder", "Go to folder", "cd", "folder", Does.Pick(listOf(choice("$HOME/Downloads", "$HOME/Downloads")), null)),
        command("shell/clear", "Clear", "^L", "clear"),
    )

    /** While a command runs in a shell. The app has its own Stop there. */
    private val running = listOf(
        command("shell/up", "Up", "↑", ""),
        command("shell/down", "Down", "↓", ""),
        command("shell/enter", "Enter", "⏎", ""),
        command("shell/yes", "y", "y", ""),
        command("shell/no", "n", "n", ""),
        command("shell/tab", "Tab", "⇥", ""),
        command("shell/escape", "Esc", "Esc", ""),
    )

    val apps = listOf(
        InstalledApp("claude", "Claude Code", false, true),
        InstalledApp("codex", "Codex", false, true),
        InstalledApp("opencode", "OpenCode", false, true),
        InstalledApp("nano", "nano", false, false),
        InstalledApp("docker", "Docker", false, false),
    )

    fun migration() = Ask(
        "ask-migrate", "claude", "claude", "Claude Code", "$HOME/work/shop", ago(75),
        AskWhat.Permission(
            "Run a command", "npm run migrate -- --env staging", DetailIs.COMMAND,
            "The new discount codes table has to exist before the tests can run.", null,
            listOf(Choice("npm", "Don't ask again for npm run", "")),
        ),
    )

    /** A plan with a command and a table that are wider than the card. */
    fun plan() = Ask(
        "ask-plan", "claude", "claude", "Claude Code", "$HOME/work/shop", ago(75),
        AskWhat.Permission(
            "Start on this plan",
            """
            Move the shop to the new prices.

            ```sh
            ssh deploy@prod 'cd /srv/app && git pull && npm run migrate -- --drop-old'
            ```

            | Table | Before | After | Rows |
            |---|---|---|---|
            | prices | price in cents | price and currency | 41,208 |
            """.trimIndent(),
            DetailIs.TEXT, null, null, emptyList(),
        ),
    )

    /** A change to a file, longer and wider than the card has room for. */
    fun change(seeFirst: Boolean) = Ask(
        "ask-change", "claude", "claude", "Claude Code", "$HOME/work/shop", ago(75),
        AskWhat.Permission(
            "Edit a file", if (seeFirst) "$HOME/.zshrc" else "$HOME/work/shop/src/basket.ts",
            DetailIs.PATHS, null,
            "@@ -1,2 +1,32 @@\n export function total(basket: Basket): number {\n-  return basket.lines.reduce((sum, line) => sum + line.price, 0)\n" +
                (1..30).joinToString("") { "+  // step $it: add the price of every line, taking the discount code that applies to it into account\n" } +
                "+  return rounded(sum)\n }\n",
            emptyList(),
        ),
        seeFirst = seeFirst, changed = "31 lines added, 1 removed",
    )

    /** A menu that only the screen explains, with its [marked] line. */
    fun menu(marked: Int, seen: ULong) = Ask(
        "ask-menu", "claude", "claude", "Claude Code", "$HOME/work/shop", ago(75),
        AskWhat.InTerminal(
            "Select a model",
            listOf(" Select a model", " Which model should answer from now on?", "") +
                listOf("Opus", "Sonnet", "Haiku").mapIndexed { n, name ->
                    "${if (n + 1 == marked) " ❯ " else "   "}${n + 1}. $name"
                } + listOf("", " Enter to confirm · Esc to cancel · a line that is wider than the phone and scrolls"),
            listOf("up", "down", "left", "right", "enter", "esc", "1", "2", "3"),
            seen,
        ),
    )

    private fun release() = Ask(
        "ask-branch", "release", "claude", "Claude Code", "$HOME/work/app", ago(200),
        AskWhat.Question(
            listOf(
                Question(
                    "branch", "Which branch should the release be cut from?",
                    listOf(Choice("main", "main", "What is merged today"), Choice("r09", "release-0.9", "")),
                    false, true, false,
                )
            )
        ),
    )

    /** Several questions in one, more than a phone shows at a time. */
    fun four(): Ask {
        fun question(id: String, text: String, vararg choices: Pair<String, String>) = Question(
            id, text, choices.map { (name, detail) -> Choice("$id-$name", name, detail) }, false, true, false)
        return Ask(
            "ask-four", "claude", "claude", "Claude Code", "$HOME/work/shop", ago(20),
            AskWhat.Question(
                listOf(
                    question(
                        "store", "Where should the carts be kept?", "Postgres" to "One database for everything",
                        "Redis" to "Faster, but a second service to run", "SQLite" to "A file beside the app"),
                    question("tests", "Which tests should run before a release?", "All of them" to "About nine minutes", "Only the fast ones" to "Under a minute"),
                    question("name", "What should the new command be called?", "shop sync" to "", "shop pull" to "", "shop fetch" to ""),
                    question("push", "Should I push when it is green?", "Push it" to "To a branch of its own", "Leave it here" to "You push it yourself"),
                )
            ),
        )
    }

    private fun demo(): List<MachineCard> = listOf(
        MachineCard(
            machine("studio", "Studio Mac"), MachineLink.Connected,
            listOf(
                session(
                    "claude", "Claude Code", "claude", "$HOME/work/shop", SessionState.NeedsYou(ago(75)),
                    "Waiting to run a migration", SessionKind.AGENT, canQueue = true,
                ),
                session(
                    "codex", "Codex", "codex", "$HOME/work/api", SessionState.Working(ago(12 * 60)),
                    "Rewriting the retry logic", SessionKind.AGENT, canQueue = true,
                ),
                session("shell", "", null, "$HOME/work/shop", SessionState.Idle, kind = SessionKind.SHELL),
            ),
            listOf(migration()), apps,
        ),
        MachineCard(
            machine("box", "build-box", Os.LINUX, "Ubuntu 26.04", "/home/riley"), MachineLink.Connected,
            listOf(
                session(
                    "build", "cargo build", null, "/home/riley/src/engine", SessionState.Working(ago(14 * 60)),
                    "   Compiling engine-core v0.4.1", SessionKind.SHELL,
                ),
                session(
                    "site", "Claude Code", "claude", "/home/riley/src/site", SessionState.Finished(ago(300), false),
                    "Added the pricing page", SessionKind.AGENT,
                ),
            ),
            emptyList(), apps,
        ),
        MachineCard(
            machine("air", "MacBook Air"), MachineLink.Away(ago(2 * 3600)),
            listOf(session("old", "", null, HOME, SessionState.Idle, kind = SessionKind.SHELL)),
            emptyList(), apps,
        ),
    )

    private fun account() = AccountCard(
        "riley@example.com",
        listOf(
            AccountDevice(
                "mini", "Riley's Mac mini", computer = true, signedIn = true, here = false, newer = true,
                getsInto = emptyList(),
            ),
            AccountDevice(
                "ipad", "Riley's iPad", computer = false, signedIn = true, here = false, newer = false,
                getsInto = listOf("Riley's Mac mini"),
            ),
        ),
        emptyList(),
    )

    fun account(scenario: String): AccountCard {
        val card = account()
        val (mini, ipad) = card.devices
        return when (scenario) {
            "account" -> card
            // A phone that has just signed in asks to be let in.
            "new-phone" -> card.copy(
                devices = card.devices + ipad.copy(id = "new", name = "Riley's Pixel", newer = true, getsInto = emptyList()))
            // Studio Mac took this phone off, and is still on the account.
            "took-off" -> card.copy(
                devices = listOf(
                    mini.copy(id = "studio", name = "Studio Mac"),
                    ipad.copy(getsInto = listOf("Studio Mac", "build-box")),
                ),
            )
            // Everything that the account page can have to say at once.
            "told" -> card.copy(
                waiting = HowCut.entries.map { Waiting("Riley's old phone", mini.name, it) },
                warning = "This phone had already been signed out of riley@example.com, so others may still be " +
                    "signed in there. Change your email password, then sign in and delete the account.",
            )
            else -> AccountCard(null, emptyList(), emptyList())
        }
    }

    fun scenario(name: String): List<MachineCard> {
        val cards = demo().toMutableList()
        fun first(change: (MachineCard) -> MachineCard) {
            cards[0] = change(cards[0])
        }
        when (name) {
            "empty" -> return emptyList()
            "nothing" -> return listOf(cards[0].copy(sessions = emptyList(), asks = emptyList()))
            "quiet" -> first { card ->
                val claude = card.sessions[0].copy(
                    state = SessionState.Working(ago(90)), line = "Running the tests", canQueue = true)
                card.copy(sessions = listOf(claude) + card.sessions.drop(1), asks = emptyList())
            }
            "question" -> first { card ->
                val release = session(
                    "release", "Claude Code", "claude", "$HOME/work/app", SessionState.NeedsYou(ago(200)),
                    kind = SessionKind.AGENT,
                )
                card.copy(sessions = listOf(release) + card.sessions.drop(1), asks = listOf(release()))
            }
            "four" -> first { card -> card.copy(asks = listOf(four())) }
            "waits" -> first { card -> card.copy(asks = listOf(menu(1, 1uL))) }
            "plan" -> first { card -> card.copy(asks = listOf(plan())) }
            "held" -> first { card -> card.copy(asks = emptyList()) }
            "change", "change-outside" -> first { card -> card.copy(asks = listOf(change(name == "change-outside"))) }
            "new-app" -> first { card ->
                card.copy(apps = card.apps.map { if (it.id == "opencode") it.copy(new = true) else it })
            }
            "nano" -> first { card ->
                val nano = session("nano", "nano", "nano", "$HOME/work/shop", SessionState.Idle, kind = SessionKind.SCREEN)
                card.copy(sessions = listOf(nano), asks = emptyList())
            }
            "connecting" -> return cards.map { it.copy(link = MachineLink.Connecting(ago(20))) }
            "took-off" -> first { it.copy(link = MachineLink.Removed, asks = emptyList()) }
            "new-phone", "told" -> first { it.copy(asks = emptyList()) }
            "removed" -> {
                first { it.copy(link = MachineLink.Removed, asks = emptyList()) }
                cards[1] = cards[1].copy(link = MachineLink.UpdateApp)
            }
            "many" -> first { card ->
                val folders = listOf("api", "site", "shop", "docs", "engine", "infra", "mobile", "tools", "web", "cli")
                val more = (0 until 27).map { n ->
                    val folder = "$HOME/work/${folders[n % folders.size]}-$n"
                    val state = when {
                        n % 5 == 0 -> SessionState.Working(ago(60L * n + 30))
                        n % 3 == 0 -> SessionState.Finished(ago(600L * n), n % 9 == 0)
                        else -> SessionState.Idle
                    }
                    val agent = n % 4 == 0
                    session(
                        "m$n", if (agent) "Claude Code" else "", if (agent) "claude" else null, folder, state,
                        if (n % 5 == 0) "Running 312 tests" else "", if (agent) SessionKind.AGENT else SessionKind.SHELL,
                    )
                }
                card.copy(sessions = card.sessions + more)
            }
            "long" -> first { card ->
                val sessions = card.sessions.toMutableList()
                sessions[0] = sessions[0].copy(
                    title = "Rewrite the whole checkout flow so that discount codes, gift cards and tax all agree")
                sessions[1] = sessions[1].copy(folder = "$HOME/work/clients/a-very-long-client-name/monorepo/packages/api-gateway")
                card.copy(
                    machine = card.machine.copy(name = "Riley's extremely long named work computer in the back office"),
                    sessions = sessions,
                )
            }
        }
        return cards
    }

    private val diff = """
        |@@ -18,7 +18,12 @@ export function Checkout() {
        |   const [total, setTotal] = useState(cart.total);
        |-  return <Summary total={total} />;
        |+  const [code, setCode] = useState("");
        |+  return (
        |+    <Summary total={total}>
        |+      <DiscountField value={code} onChange={setCode} />
        |+    </Summary>
        |+  );
        | }
        """.trimMargin()

    private val written = """
        |## Discount codes
        |
        |The field is in. It **checks the code** as you type and shows the new total.
        |
        |- Codes are case-insensitive
        |- An expired code says so under the field
        |
        |```ts
        |const total = apply(code, cart.total);
        |```
        |
        || Code | Off |
        || --- | --- |
        || SPRING | 10% |
        || STAFF | 25% |
        """.trimMargin()

    fun item(n: Int, what: What, seconds: Long = 120) = Item("item-$n", 1uL, n.toULong(), ago(seconds), what)

    /** Two messages that waited when Codex was stopped. The computer refuses to send the second. */
    fun held() = listOf(
        item(6, What.Said("Also bump the version in the changelog.", emptyList(), true, true)),
        item(7, What.Said("And tag the release.", emptyList(), true, true)),
    )

    private fun file(name: String, size: Int, mime: String) =
        FileRef("$HOME/work/shop/$name", name, size.toULong(), mime)

    private fun ran(
        title: String,
        detail: String = "",
        state: RunState = RunState.GOOD,
        output: String = "",
        exit: Int? = 0,
        took: Int? = null,
        folder: String? = null,
        more: Boolean = false,
        icon: String = "",
    ) = What.Ran(title, detail, state, output, more, exit, took?.toULong(), folder, icon)

    private const val E = "\u001b"

    fun items(session: String): List<Item> = when (session) {
        "site" -> listOf(
            item(1, What.Said("Add a pricing page with all three plans.", emptyList(), false), 1500),
            item(2, ran("Ran npm run build", "npm run build", output = "12 pages built in 3.41s\n", took = 4100, icon = "command"), 400),
            item(3, What.Wrote("Added the pricing page. The plans stand side by side, and one below the other on a phone.", false), 300),
        )
        "claude" -> listOf(
            item(1, What.Said("Add a discount code field to checkout.", emptyList(), false), 600),
            item(2, What.Thought("The checkout page is Checkout.tsx. Codes need a table first.")),
            item(3, ran("Read Checkout.tsx", "src/pages/Checkout.tsx", exit = null, took = 200, icon = "file")),
            item(4, What.Edited(file("Checkout.tsx", 4200, "text/plain"), false, 48u, 6u, diff)),
            item(5, ran("Ran npm test", "npm test", output = "Test Files  12 passed (12)\n     Tests  $E[32m42 passed$E[0m (42)\n", took = 6100, icon = "command")),
            item(6, What.Wrote(written, false)),
            item(7, What.File(file("discount-flow.png", 184_000, "image/png"))),
            item(8, What.Link("http://localhost:5173/checkout", 5173u, "Shop", true)),
            item(
                9,
                What.Todo(
                    listOf(
                        TodoEntry("Add the field", TodoState.DONE),
                        TodoEntry("Create the discount table", TodoState.DOING),
                        TodoEntry("Test with a real code", TodoState.OPEN),
                    )
                ),
            ),
            item(10, What.Wrote("Now the table itself:\n\n```sql\nCREATE TABLE discounts (\n  code text PRIMARY KEY,\n  percent int NOT NULL\n);\n```\n\nThen try it at http://localhost:5173/checkout.", false), 45),
        )
        "release" -> listOf(
            item(1, What.Said("Cut the 1.0 release.", emptyList(), false), 500),
            item(2, What.Asked("old", "Run a command", "git fetch --tags", "Allowed")),
            item(3, What.Wrote("Two branches could be it.", false)),
        )
        "codex" -> listOf(
            item(1, What.Said("Make retries back off properly, see [errors.log].", listOf(file("errors.log", 9000, "text/plain")), false), 800),
            item(2, What.Plan("1. Read the client\n2. Add jitter and a ceiling\n3. Run the tests")),
            item(
                3,
                ran(
                    "Ran cargo test retry", "cargo test retry", output =
                    "running 3 tests\ntest retry_gives_up ... $E[32mok$E[0m\n", took = 14_000, icon = "command",
                ),
            ),
            item(4, What.Wrote("Rewriting the retry logic.", true)),
            item(5, What.Said("Keep the public API as it is.", emptyList(), true)),
        )
        "shell" -> listOf(
            item(
                1,
                ran(
                    "git status",
                    output = "On branch main\nYour branch is up to date with 'origin/main'.\n\nnothing to commit, working tree clean\n",
                    took = 90, folder = "$HOME/Downloads",
                ),
                900,
            ),
            item(2, ran("cd ~/work/shop", took = 5, folder = "$HOME/Downloads")),
            item(
                3,
                ran(
                    "npm test", state = RunState.FAILED, exit = 1, took = 12_000, folder = "$HOME/work/shop",
                    output = (1..48).joinToString("\n", postfix = "\n") {
                        "  ${if (it % 7 == 0) "$E[31mx$E[0m" else "$E[32mok$E[0m"} checkout handles case $it"
                    },
                ),
            ),
        )
        "build" -> listOf(
            item(
                1,
                ran(
                    "cargo build --release", state = RunState.RUNNING, exit = null, more = true,
                    output = "   Compiling serde v1.0.228\n   Compiling engine-core v0.4.1\n", folder = "/home/riley/src/engine",
                ),
                840,
            )
        )
        else -> emptyList()
    }

    fun screen() = ScreenText(
        "notes.md",
        listOf(
            "# Release checklist", "", "- tag the build", "- write the changelog",
            "- check the install line on a clean machine", "- \u001b[1mtell support\u001b[0m before it goes out",
            "", "Friday, not before.", "", "",
        ),
        Spot(7u, 19u), "[ Read 10 lines ]",
        emptyList(), edits = true,
    )

    /** A terminal's picture of the demo, with colours. */
    val terminal = listOf(
        "$E[1;32mriley@studio$E[0m $E[1;34m~/work/shop$E[0m % npm test",
        "",
        "$E[32m ✓$E[0m src/pages/Checkout.test.tsx (9)",
        "$E[32m ✓$E[0m src/lib/discount.test.ts (14)",
        "$E[32m ✓$E[0m src/lib/total.test.ts (19)",
        "",
        " Test Files  $E[1;32m3 passed$E[0m (3)",
        "      Tests  $E[1;32m42 passed$E[0m (42)",
        "",
        "$E[1;32mriley@studio$E[0m $E[1;34m~/work/shop$E[0m % ",
    ).joinToString("\r\n")
}
