// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// What the fake core shows: one demo with every kind of item and state.

#if DEBUG
import Foundation

enum FakeData {
    static let account = AccountCard(
        email: "riley@example.com",
        devices: [
            AccountDevice(
                id: "mini", name: "Riley's Mac mini", computer: true, signedIn: true, here: false,
                newer: true, getsInto: []),
            AccountDevice(
                id: "ipad", name: "Riley's iPad", computer: false, signedIn: true, here: false,
                newer: false, getsInto: ["Riley's Mac mini"]),
        ],
        waiting: [])

    /// The same account, with a phone that has just signed in and asks to be let in.
    static var asked: AccountCard {
        var card = account
        card.devices.append(AccountDevice(
            id: "new", name: "Riley's iPhone", computer: false, signedIn: true, here: false, newer: true,
            getsInto: []))
        return card
    }

    /// Studio Mac took this phone off, and is still on the account.
    static var tookOff: AccountCard {
        var card = account
        card.devices[0].id = "studio"
        card.devices[0].name = "Studio Mac"
        card.devices[1].getsInto = ["Studio Mac", "build-box"]
        return card
    }

    /// Everything that the account page can have to say at once.
    static var told: AccountCard {
        var card = account
        card.waiting = [HowCut.coming, .off, .byHand, .again].map {
            Waiting(phone: "Riley's old phone", computer: "Riley's Mac mini", how: $0)
        }
        card.warning = "This phone had already been signed out of riley@example.com, so others may still be signed "
            + "in there. Change your email password, then sign in and delete the account."
        return card
    }

    static let home = "/Users/riley"

    static func ago(_ seconds: Double) -> UInt64 { Date.now.addingTimeInterval(-seconds).millis }

    static func machine(
        _ id: String, _ name: String, os: Os = .mac, system: String = "macOS 27.2", home: String = home
    ) -> Machine {
        Machine(
            id: id, name: name, os: os, system: system, version: "0.1.0", home: home, canShowWindows: os != .linux,
            updating: false, settings: MachineSettings(awakeOnBattery: false))
    }

    static func session(
        _ id: String, _ title: String, app: String?, folder: String, state: SessionState, line: String = "",
        kind: SessionKind, canQueue: Bool = false
    ) -> Session {
        Session(
            id: id, title: title, app: app, front: 1, folder: folder, state: state, line: line, kind: kind,
            window: false, size: TermSize(cols: 96, rows: 30), started: ago(3600), active: ago(30),
            commands: [], canQueue: canQueue, takesFiles: kind == .agent)
    }

    /// What tells one at rest from the others: the last message to an agent, the last command of a shell.
    static func detail(_ session: Session, _ items: [Item]) -> String {
        let last: [String] = switch (session.kind, session.state) {
        case (.agent, .idle), (.agent, .finished):
            items.compactMap { if case .said(let text, _, false, false) = $0.what { text } else { nil } }
        case (.shell, .idle):
            items.compactMap { if case .ran(let title, _, _, _, _, _, _, _, _) = $0.what { title } else { nil } }
        default: []
        }
        return last.last ?? ""
    }

    private static func command(
        _ id: String, _ name: String, _ hint: String, _ icon: String, _ does: Does = .run
    ) -> PaletteCommand {
        PaletteCommand(id: id, name: name, hint: hint, icon: icon, does: does, order: 0)
    }

    private static func choice(_ id: String, _ name: String, _ detail: String = "") -> PickChoice {
        PickChoice(id: id, name: name, detail: detail)
    }

    /// A choice whose button says what is on.
    private static func setting(
        _ id: String, _ name: String, _ hint: String, _ icon: String, _ now: String, _ choices: [PickChoice]
    ) -> PaletteCommand {
        let on = choices.first { $0.id == now }.map { "\(name): \($0.name)" }
        return command(id, on ?? name, hint, icon, .pick(choices: choices, now: now))
    }

    /// What `kr` and its plugins offer in a session at this moment, by their own names and in their order. The
    /// pictures in the stores show these buttons, so there is none here that a real session doesn't have. FakeData.kt
    /// has the same.
    static func commands(_ session: Session, on card: MachineCard, scenario: String) -> [PaletteCommand] {
        let asks = card.waits.contains { $0.session == session.id }
        let works = if case .working = session.state { true } else { false }
        let all = switch session.app {
        case "claude": claude(asks: asks, works: works)
        case "codex": codex(busy: asks || works)
        case "opencode": opencode(busy: asks || works, new: session.state == .idle)
        case "nano": nano
        default:
            session.password != nil ? [command("shell/stop", "Stop", "^C", "stop")]
                : works ? running : prompt(card.apps, scenario == "aliases" ? aliases : [])
        }
        // A computer from before the pictures of an agent's commands.
        guard scenario == "older" else { return all }
        return all.map { command($0.id, $0.name, $0.hint, "", $0.does) }
    }

    private static func claude(asks: Bool, works: Bool) -> [PaletteCommand] {
        let stop = command("claude/stop", "Stop", "Esc", "stop")
        if asks { return [stop] }
        let mode = setting("claude/mode", "Mode", "", "plan", "default", [
            choice("default", "Ask first", "Asks before it changes or runs something"),
            choice("acceptEdits", "Accept edits", "Changes files itself, asks before commands"),
            choice("plan", "Plan", "Only plans, changes nothing"),
            choice("auto", "Auto", "Decides itself, asks rarely"),
        ])
        let ultracode = command("claude/ultracode", "Turn on Ultracode", "/effort ultracode, uses more tokens", "boost")
        if works { return [stop, mode, ultracode] }
        return [
            setting("claude/model", "Model", "/model", "model", "opus", [
                choice("opus", "Opus", "Opus 5.6 · For complex work and everyday tasks"),
                choice("fable", "Fable", "Fable 5.2 · For your toughest challenges"),
                choice("sonnet", "Sonnet", "Sonnet 5.6 · Most efficient for simpler tasks"),
                choice("haiku", "Haiku", "Haiku 5.5 · Fastest for quick answers"),
            ]),
            mode,
            setting("claude/effort", "Effort", "/effort", "effort", "medium", [
                choice("low", "Low"), choice("medium", "Medium"), choice("high", "High"),
                choice("xhigh", "Very high"), choice("max", "Maximum"),
            ]),
            ultracode,
            command("claude/new", "New conversation", "/clear", "new"),
            command("claude/compact", "Summarise", "/compact", "compact"),
            command("claude/review", "Review changes", "/review", "review"),
            command("claude/context", "Context", "/context", "context"),
            command("claude/usage", "Usage", "/usage", "usage"),
            command("claude/resume", "Resume", "/resume", "resume", .pick(choices: [
                choice("past-1", "Explain the shipping rates", "2 h ago"),
                choice("past-2", "Fix the test of the cart", "yesterday"),
            ], now: nil)),
            command("claude/init", "Set up CLAUDE.md", "/init", "file"),
            // One that the person wrote.
            command("claude/cmd/release", "release", "/release", "run", .fill(hint: "[version]")),
        ]
    }

    private static func codex(busy: Bool) -> [PaletteCommand] {
        let settings = [
            setting("codex/model", "Model", "/model", "model", "gpt-6.3-astra", [
                choice("gpt-6.3-astra", "GPT-6.3-Astra", "Our most capable and intuitive model."),
                choice("gpt-6.2-sol", "GPT-6.2-Sol", "Fast, go-to model for coding and everyday work."),
            ]),
            setting("codex/effort", "Effort", "/model", "effort", "medium", [
                choice("low", "Low", "Fast responses with lighter reasoning"),
                choice("medium", "Medium", "Balances speed and reasoning depth for everyday tasks"),
                choice("high", "High", "Greater reasoning depth for complex problems"),
            ]),
            setting("codex/permissions", "Permissions", "/permissions", "permissions", "default", [
                choice("read-only", "Read Only"), choice("default", "Ask for approval"),
                choice("auto-review", "Approve for me"), choice("full", "Full Access"),
            ]),
            setting("codex/plan", "Plan mode", "/plan", "plan", "default", [
                choice("default", "Off"), choice("plan", "On"),
            ]),
        ]
        let quit = command("codex/quit", "Quit", "/quit", "exit")
        if busy { return [command("codex/stop", "Stop", "Esc", "stop")] + settings + [quit] }
        return [
            command("codex/new", "New conversation", "/new", "new"),
            command("codex/resume", "Resume", "/resume", "resume", .pick(choices: [
                choice("past-1", "Why do the uploads time out?", "3 h ago"),
            ], now: nil)),
        ] + settings + [
            command("codex/compact", "Summarise", "/compact", "compact"),
            command("codex/review", "Review changes", "/review", "review"),
            command("codex/init", "Set up AGENTS.md", "/init", "file"),
            quit,
        ]
    }

    /// Until the first message nothing says which model and mode it takes.
    private static func opencode(busy: Bool, new: Bool) -> [PaletteCommand] {
        let settings = [
            setting("opencode/model", "Model", "/models", "model", new ? "" : "opencode/crux-alpha", [
                choice("opencode/crux-alpha", "Crux-Alpha Free", "opencode"),
                choice("opencode/flint", "Flint 1.1 Free", "opencode"),
            ]),
            setting("opencode/agent", new ? "Plan or build" : "Mode", "/agents", "plan", new ? "" : "build", [
                choice("build", "Build"), choice("plan", "Plan"),
            ]),
        ]
        let quit = command("opencode/quit", "Quit", "/quit", "exit")
        if busy { return [command("opencode/stop", "Stop", "Esc", "stop")] + settings + [quit] }
        return (new ? [] : [command("opencode/new", "New conversation", "/new", "new")]) + [
            command("opencode/resume", "Resume", "/sessions", "resume", .pick(choices: [
                choice("past-1", "Write the notes", "4 h ago"),
            ], now: nil)),
        ] + settings + (new ? [] : [command("opencode/compact", "Summarise", "/compact", "compact")]) + [
            command("opencode/command/init", "Set up AGENTS.md", "/init", "file"),
            command("opencode/command/review", "Review changes", "/review", "review"),
            command("opencode/command/goal", "Set a goal", "/goal", "run",
                    .fill(hint: "The goal, or pause, resume or clear")),
            command("opencode/command/automation", "Set an automation", "/automation", "run",
                    .fill(hint: "What to do and when, or list")),
            quit,
        ]
    }

    private static let nano = [
        command("nano/save", "Save", "^O", "save"), command("nano/exit", "Exit", "^X", "exit"),
        command("nano/find", "Find", "^W", "search", .fill(hint: "Text to find")),
        command("nano/cut", "Cut line", "^K", ""), command("nano/paste", "Paste", "^U", "paste"),
        command("nano/page-up", "Page up", "^Y", ""), command("nano/page-down", "Page down", "^V", ""),
        command("nano/line", "Go to line", "^_", "", .fill(hint: "Line number")),
        command("nano/justify", "Justify", "^J", ""),
        command("nano/insert", "Read file", "^R", "", .fill(hint: "File name")),
        command("nano/position", "Cursor position", "^C", ""), command("nano/spell", "Check spelling", "^T", ""),
        command("nano/help", "Help", "^G", "help"), command("nano/up", "Up", "↑", ""),
        command("nano/down", "Down", "↓", ""), command("nano/left", "Left", "←", ""),
        command("nano/right", "Right", "→", ""), command("nano/word-left", "Word left", "^←", ""),
        command("nano/word-right", "Word right", "^→", ""),
    ]

    /// A shell that waits for a command.
    private static func prompt(_ apps: [InstalledApp], _ aliases: [PaletteCommand]) -> [PaletteCommand] {
        let starts = apps.filter { !$0.id.hasPrefix("alias/") }.map { app in
            switch app.id {
            case "docker":
                command("start/docker", "Docker", "docker", "start", .pick(
                    choices: ["ps", "ps -a", "images", "compose up", "compose up -d", "compose down", "compose logs -f"]
                        .map { choice($0, $0) }, now: nil))
            case "less": command("start/less", "Start less", "less", "start", .fill(hint: "File to read"))
            default: command("start/\(app.id)", "Start \(app.name)", app.id, "start")
            }
        }
        return starts + aliases + [
            command("shell/history", "Past commands", "↑", "resume", .pick(
                choices: ["npm test", "cd ~/work/shop", "git status"].map { choice($0, $0) }, now: nil)),
            command("shell/folder", "Go to folder", "cd", "folder", .pick(
                choices: [choice(home + "/Downloads", home + "/Downloads")], now: nil)),
            command("shell/clear", "Clear", "^L", "clear"),
        ]
    }

    /// While a command runs in a shell. The app has its own Stop there.
    private static let running = [
        command("shell/up", "Up", "↑", ""), command("shell/down", "Down", "↓", ""),
        command("shell/enter", "Enter", "⏎", ""), command("shell/yes", "y", "y", ""),
        command("shell/no", "n", "n", ""), command("shell/tab", "Tab", "⇥", ""),
        command("shell/escape", "Esc", "Esc", ""),
    ]

    /// Shell aliases of the person's: one that starts an agent, one that is used often, and so many plain ones that the
    /// whole list gets a search field.
    private static var aliases: [PaletteCommand] {
        let started = [("work", "codex --profile work"), ("gst", "git status")]
        let plain = [("gs", "git status"), ("gd", "git diff"), ("gl", "git log --oneline"), ("ll", "ls -lah"),
                     ("k", "kubectl"), ("dc", "docker compose"), ("t", "tmux attach")]
        return started.map { name, means in
            var alias = command("alias/\(name)", name, means, "")
            alias.start = true
            return alias
        } + plain.map { command("alias/\($0.0)", $0.0, $0.1, "") }
    }

    static let apps = [
        InstalledApp(id: "claude", name: "Claude Code", new: false, agent: true),
        InstalledApp(id: "codex", name: "Codex", new: false, agent: true),
        InstalledApp(id: "opencode", name: "OpenCode", new: false, agent: true),
        InstalledApp(id: "nano", name: "nano", new: false, agent: false),
        InstalledApp(id: "docker", name: "Docker", new: false, agent: false),
    ]

    static var migration: Ask {
        Ask(
            id: "ask-migrate", session: "claude", app: "claude", appName: "Claude Code",
            folder: home + "/work/shop", since: ago(40),
            what: .permission(
                title: "Run a command", detail: "npm run migrate -- --env staging", detailIs: .command,
                why: "The new discount codes table has to exist before the tests can run.", diff: nil,
                always: [Choice(id: "npm", name: "Don't ask again for npm run", detail: "")]))
    }

    static var proposal: Ask {
        var ask = migration
        ask.id = "ask-plan"
        ask.what = .permission(
            title: "Start on this plan",
            detail: """
                ## Retry with backoff

                1. Read the client's `send` and its callers.
                2. Retry **only** what is safe to send twice.
                3. Add jitter, at most four tries.

                ```sh
                ssh deploy@prod 'cd /srv/app && git pull && npm run migrate -- --drop-old'
                ```

                Nothing else changes.
                """,
            detailIs: .text, why: nil, diff: nil, always: [])
        return ask
    }

    /// Two questions at once: the second is out of sight on a card.
    static var twice: Ask {
        var ask = release
        guard case .question(var questions) = ask.what else { return ask }
        questions.append(
            Question(
                id: "when", text: "When should it go out?",
                choices: [Choice(id: "now", name: "Now", detail: "As soon as the tests are green"),
                          Choice(id: "morning", name: "Tomorrow at nine", detail: "")],
                many: false, free: true, secret: false))
        ask.what = .question(questions: questions)
        return ask
    }

    /// A question with as many choices as an agent gives.
    private static let totals = Question(
        id: "one", text: "Which totals should the invoice show?",
        choices: ["Before tax", "After tax", "Both, one below the other", "None"].map {
            Choice(id: $0, name: $0, detail: "A few words on it")
        },
        many: false, free: true, secret: false)

    static var one: Ask {
        var ask = release
        ask.what = .question(questions: [totals])
        return ask
    }

    /// One to choose or write, and one that is only written.
    static var writtenAfter: Ask {
        var ask = release
        ask.what = .question(questions: [
            totals,
            Question(
                id: "name", text: "What should the branch be called?", choices: [], many: false, free: true,
                secret: false),
        ])
        return ask
    }

    /// As many as an agent asks at once. More than two don't fit on a card at any size of text.
    static var four: Ask {
        var ask = release
        ask.what = .question(questions: [
            ("Which colour?", ["Red", "Blue", "Green"]), ("Which fruit?", ["Apple", "Mango", "Cherry"]),
            ("Which season?", ["Spring", "Summer", "Autumn"]), ("Which animal?", ["Otter", "Heron", "Badger"]),
        ].enumerated().map { number, one in
            Question(
                id: "\(number)", text: one.0,
                choices: one.1.map { Choice(id: $0, name: $0, detail: "A few words on it") },
                many: false, free: true, secret: false)
        })
        return ask
    }

    static var release: Ask {
        Ask(
            id: "ask-branch", session: "release", app: "claude", appName: "Claude Code",
            folder: home + "/work/app", since: ago(200),
            what: .question(questions: [
                Question(
                    id: "branch", text: "Which branch should the release be cut from?",
                    choices: [Choice(id: "main", name: "main", detail: "What is merged today"),
                              Choice(id: "r09", name: "release-0.9", detail: "")],
                    many: false, free: true, secret: false)
            ]))
    }

    /// A dialog that Claude Code shows on its screen only.
    static var trust: Ask {
        Ask(
            id: "ask-trust", session: "claude", app: "claude", appName: "Claude Code",
            folder: home + "/work/shop", since: ago(20),
            what: .inTerminal(
                text: "Claude Code asks about this folder",
                rows: ["Do you trust the files in this folder?", "/Users/riley/work/shop", "",
                       "❯ 1. Yes, proceed", "  2. No, exit", "", "Enter to confirm · Esc to exit"],
                keys: ["1", "2", "up", "down", "enter", "esc"], seen: 1))
    }

    /// Signing in on another device: a link to open and a code to type there. The last row is the
    /// computer's own address, to open through the computer.
    static var login: Ask {
        var ask = trust
        ask.appName = "Codex"
        ask.what = .inTerminal(
            text: "Open the link and enter the code. Codex goes on by itself.",
            rows: ["  Finish signing in via your browser", "", "  1. Open this link in your browser and sign in", "",
                   "  https://auth.openai.com/codex/device", "",
                   "  2. Enter this one-time code after you are signed in (expires in 15 minutes)", "",
                   "  TVEK-GOSV9", "", "  Or open http://localhost:1455/device on this computer"],
            keys: ["esc"], seen: 1)
        return ask
    }

    /// A list without numbers: nothing on it can be a button of its own, so it gets keys.
    static var list: Ask {
        var ask = trust
        ask.what = .inTerminal(
            text: "",
            rows: ["  Verbose output                 false", "❯ Terminal progress bar          true",
                   "  Show turn duration             true", "  Time format                    24h",
                   "  ↓ 22 more", "", "↑/↓ to navigate · space to toggle · esc to close"],
            keys: ["up", "down", "left", "right", "space", "esc", "enter"], seen: 1)
        return ask
    }

    /// A change to a file that is longer than a card shows. One to a file that runs by itself has
    /// to be seen to its end before it can be allowed.
    static func edit(seeFirst: Bool) -> Ask {
        let removed = (1...6).map { "-  const total\($0) = cart.total;" }
        let added = (1...48).map { n in
            n == 3 ? "+  // A code is checked as it is typed, and the total below shows what it takes off the cart."
                : "+  const step\(n) = apply(code, cart.total);"
        }
        let diff = (["@@ -18,6 +18,48 @@ export function Checkout() {"] + removed + added).joined(separator: "\n")
        let path = home + "/work/shop/" + (seeFirst ? ".zshrc" : "src/pages/Checkout.tsx")
        var ask = Ask(
            id: "ask-edit", session: "claude", app: "claude", appName: "Claude Code",
            folder: home + "/work/shop", since: ago(30),
            what: .permission(
                title: "Edit a file", detail: path, detailIs: .paths, why: nil, diff: diff, always: []))
        ask.seeFirst = seeFirst
        ask.changed = "48 lines added, 6 removed"
        return ask
    }

    /// A whole screen: the conversation, then a menu whose choices say much about themselves.
    static var picker: Ask {
        var ask = trust
        ask.what = .inTerminal(
            text: "Claude Code asks which model to use",
            rows: ["● The field is in. It checks the code as you type.", "", "❯ /model", "",
                   "────────────────────────────────────────────────", " Select model",
                   " Switch between models. Your pick is kept for new sessions.", "",
                   " ❯ 1. Default (recommended)   Opus, the most capable",
                   "   2. Sonnet                  Best for everyday tasks",
                   "   3. Haiku                   Fastest for quick answers", "",
                   " ● High effort (default) ← → to adjust", "", " Use /fast to turn on fast mode.",
                   " Enter to confirm · s to use this session only", " Esc to cancel"],
            keys: ["1", "2", "3", "up", "down", "enter", "esc"], seen: 1)
        return ask
    }

    /// A dialog whose own words don't fit above its choices, under older talk.
    static var tall: Ask {
        var ask = trust
        let talk = (1...12).map { "● Older talk, line \($0)" }
        let words = (1...16).map { "The tool will do step \($0) of its plan." }
        ask.what = .inTerminal(
            text: "Codex asks to use a tool",
            rows: talk + [String(repeating: "─", count: 40), " Allow the tool to run?", ""] + words
                + ["", "❯ 1. Yes", "  2. No"],
            keys: ["1", "2", "up", "down", "enter", "esc"], seen: 1)
        return ask
    }

    /// More choices than a card can show at once.
    static var many: Ask {
        var ask = trust
        ask.what = .inTerminal(
            text: "Claude Code asks which one",
            rows: ["Which one?", ""] + (1...9).map { ($0 == 1 ? "❯ " : "  ") + "\($0). Choice number \($0)" },
            keys: (1...9).map(String.init) + ["up", "down", "enter", "esc"], seen: 1)
        return ask
    }

    /// A screen that only the computer may say yes to.
    static var sale: Ask {
        var ask = trust
        ask.what = .inTerminal(
            text: "", rows: ["Buy 500 more requests for $20?", "", "❯ 1. Buy", "  2. Not now"],
            keys: ["esc"], seen: 1)
        return ask
    }

    static func demo() -> [MachineCard] {
        [
            MachineCard(
                machine: machine("studio", "Studio Mac"), link: .connected,
                sessions: [
                    session("claude", "Claude Code", app: "claude", folder: home + "/work/shop",
                            state: .needsYou(since: ago(40)), line: "Waiting to run a migration", kind: .agent),
                    session("codex", "Codex", app: "codex", folder: home + "/work/api",
                            state: .working(since: ago(12 * 60)), line: "Rewriting the retry logic", kind: .agent,
                            canQueue: true),
                    session("shell", "", app: "shell", folder: home + "/work/shop", state: .idle, kind: .shell),
                ],
                asks: [migration], apps: apps),
            MachineCard(
                machine: machine("box", "build-box", os: .linux, system: "Ubuntu 26.04", home: "/home/riley"),
                link: .connected,
                sessions: [
                    session("build", "cargo build", app: "shell", folder: "/home/riley/src/engine",
                            state: .working(since: ago(14 * 60)),
                            line: "   Compiling engine-core v0.4.1", kind: .shell),
                    session("site", "Claude Code", app: "claude", folder: "/home/riley/src/site",
                            state: .finished(at: ago(300), failed: false), line: "Added the pricing page",
                            kind: .agent),
                ],
                asks: [], apps: apps),
            MachineCard(
                machine: machine("air", "MacBook Air"), link: .away(since: ago(2 * 3600)),
                sessions: [
                    session("old", "", app: "shell", folder: home, state: .idle, kind: .shell)
                ],
                asks: [], apps: apps),
        ]
    }

    static func scenario(_ name: String) -> [MachineCard] {
        var cards = demo()
        switch name {
        // The computer that is paired in "first-ask" has a question waiting. In "broken" the connection
        // breaks at the last step, and the computer has kept the phone all the same.
        case "empty", "first-ask", "broken":
            return []
        case "aliases":
            cards[0].apps.append(InstalledApp(
                id: "alias/work", name: "work", new: false, agent: true, hint: "codex --profile work"))
        case "long-talk", "long-way", "new-phone", "added-late", "asks-over", "asks-over-choice":
            cards[0].asks = []
        case "asks-later":
            cards[0].asks = []
            // Its button asks for a line.
            cards[0].apps.insert(InstalledApp(id: "less", name: "less", new: false, agent: false), at: 4)
        case "stream", "stream-long", "stream-pause":
            cards[0].asks = []
            if let i = cards[0].sessions.firstIndex(where: { $0.id == "claude" }) { cards[0].sessions[i].state = .idle }
        case "edit", "edit-see":
            cards[0].asks = [edit(seeFirst: name == "edit-see")]
        case "edit-files":
            // Two files with the line ends of Windows, and a third that goes.
            var ask = edit(seeFirst: false)
            let diff = "--- C:\\shop\\total.ts\n+++ C:\\shop\\total.ts\n@@ -4,2 +4,2 @@\n-  return sum;\r\n+  return sum - off;\r\n }\r\n"
                + "\n--- C:\\shop\\codes.ts\n+++ C:\\shop\\codes.ts\n@@ -0,0 +1,1 @@\n+export const codes = [\"SPRING\"];\r\n"
                + "\n--- C:\\shop\\old.ts\n+++ /dev/null\n@@ -1,1 +0,0 @@\n-export {};\r\n"
            ask.what = .permission(
                title: "Edit files", detail: "C:\\shop\\total.ts\nC:\\shop\\codes.ts\nC:\\shop\\old.ts", detailIs: .paths, why: nil,
                diff: diff, always: [])
            ask.changed = "2 lines added, 2 removed, 1 file deleted"
            cards[0].asks = [ask]
        case "edit-old":
            var ask = edit(seeFirst: false)
            ask.changed = ""
            cards[0].asks = [ask]
        case "edit-none":
            var ask = edit(seeFirst: true)
            if case .permission(let title, let detail, let detailIs, let why, _, let always) = ask.what {
                ask.what = .permission(
                    title: title, detail: detail, detailIs: detailIs, why: why, diff: nil, always: always)
            }
            ask.changed = ""
            cards[0].asks = [ask]
        case "edit-cut":
            var ask = edit(seeFirst: false)
            ask.partlyShown = true
            cards[0].asks = [ask]
        case "dialog-code":
            cards[0].asks = [login]
        case "dialog-long":
            cards[0].asks = [picker]
        case "dialog-tall":
            cards[0].asks = [tall]
        case "dialog-many":
            cards[0].asks = [many]
        case "dialog-esc":
            cards[0].asks = [sale]
        case "lines":
            cards[0].sessions[2].line = "curl -fsSL https://example.com/install.sh… finished"
            cards[0].sessions[2].dark = true
        case "password":
            cards[0].asks = []
            cards[0].sessions[2].state = .needsYou(since: ago(5))
            cards[0].sessions[2].password = 1
        case "newapp":
            cards[0].apps[2].new = true
        case "no-agents":
            cards[0].apps = cards[0].apps.filter { !$0.agent }
        case "away-ask":
            // The only question is one of the computer that is offline.
            cards[0].asks = []
            cards[0].sessions[0].state = .idle
            var ask = migration
            ask.session = "old"
            cards[2].asks = [ask]
        case "nothing":
            cards[0].sessions = []
            cards[0].asks = []
            return [cards[0]]
        case "quiet":
            cards[0].asks = []
            cards[0].sessions[0].state = .working(since: ago(90))
            cards[0].sessions[0].line = "Running the tests"
            cards[0].sessions[0].canQueue = true
        case "evening":
            // Everything is done, and the agents were left open.
            cards[0].asks = []
            let folders = ["api", "site", "shop", "docs", "engine", "infra", "tools", "web"]
            cards[0].sessions = []
            for (n, folder) in folders.enumerated() {
                let state: SessionState = n < 3 ? .finished(at: ago(Double(1200 * (n + 1))), failed: false) : .idle
                let agent = n % 2 == 0
                cards[0].sessions.append(
                    session("e\(n)", agent ? "Claude Code" : "", app: agent ? "claude" : "shell",
                            folder: home + "/work/" + folder, state: state, kind: agent ? .agent : .shell))
            }
            return [cards[0]]
        case "plan":
            cards[0].asks = [proposal]
        case "dialog", "dialog-moves":
            cards[0].asks = [trust]
        case "dialog-list":
            cards[0].asks = [list]
        case "older":
            // Nothing works, or Stop would have its square.
            cards[0].asks = []
            for i in cards[0].sessions.indices { cards[0].sessions[i].state = .idle }
        case "question", "two-questions", "two-questions-away", "questions", "four-questions", "one-question",
             "question-goes", "written-question":
            cards[0].sessions.insert(
                session("release", "Claude Code", app: "claude", folder: home + "/work/app",
                        state: .needsYou(since: ago(200)), kind: .agent), at: 0)
            cards[0].asks = switch name {
            case "two-questions", "two-questions-away": [release, migration]
            case "questions": [twice]
            case "four-questions": [four]
            case "one-question", "question-goes": [one]
            case "written-question": [writtenAfter]
            default: [release]
            }
        case "nano":
            cards[0].asks = []
            cards[0].sessions = [
                session("nano", "nano", app: "nano", folder: home + "/work/shop", state: .idle, kind: .screen)
            ]
        case "connecting":
            for i in cards.indices { cards[i].link = .connecting(since: ago(20)) }
        case "opened-page", "page-and-question":
            // A resting Claude Code, and somebody tapped "Usage". Then a helper of it may ask.
            cards[0].asks = [Ask(
                id: "page", session: "claude", app: "claude", appName: "Claude Code", folder: home + "/work/shop",
                since: ago(60), what: page("Usage"))]
            if name == "page-and-question" { cards[0].asks.append(migration) }
            if let i = cards[0].sessions.firstIndex(where: { $0.id == "claude" }) { cards[0].sessions[i].state = .idle }
        case "no-network":
            for i in cards.indices { cards[i].link = .offline(since: ago(20)) }
        case "took-off":
            cards[0].link = .removed
            cards[0].asks = []
        case "told":
            cards[0].asks = []
        case "removed":
            cards[0].link = .removed
            cards[0].asks = []
            cards[1].link = .updateApp
        case "many":
            let folders = ["api", "site", "shop", "docs", "engine", "infra", "mobile", "tools", "web", "cli"]
            var more: [Session] = []
            for n in 0..<27 {
                let folder = home + "/work/" + folders[n % folders.count] + "-\(n)"
                let state: SessionState = n % 5 == 0 ? .working(since: ago(Double(60 * n + 30)))
                    : n % 3 == 0 ? .finished(at: ago(Double(600 * n)), failed: n % 9 == 0) : .idle
                let agent = n % 4 == 0
                more.append(session("m\(n)", agent ? "Claude Code" : "", app: agent ? "claude" : "shell",
                                    folder: folder, state: state, line: n % 5 == 0 ? "Running 312 tests" : "",
                                    kind: agent ? .agent : .shell))
            }
            cards[0].sessions += more
        case "long":
            cards[0].machine.name = "Riley's extremely long named work computer in the back office"
            cards[0].sessions[0].title =
                "Rewrite the whole checkout flow so that discount codes, gift cards and tax all agree"
            cards[0].sessions[1].folder = home + "/work/clients/a-very-long-client-name/monorepo/packages/api-gateway"
            cards[0].asks[0].what = .permission(
                title: "Run a command",
                detail: "docker run --rm -v \"$PWD/packages/api-gateway:/src\" -w /src -e DATABASE_URL -e STRIPE_KEY "
                    + "node:24-bookworm sh -c 'npm ci && npm run migrate -- --env staging --only discount-codes && "
                    + "npm test -- --reporter=dot checkout discounts gift-cards && rm -rf coverage/tmp && "
                    + "git add -A && git commit -m \"Add discount codes\" && git push origin discount-codes'",
                detailIs: .command,
                why: "The new discount codes table has to exist before the tests can run, and the branch has to be pushed for the review.",
                diff: nil, always: [Choice(id: "docker", name: "Don't ask again for docker run", detail: "")])
        default:
            break
        }
        return cards
    }

    static let diff = """
        @@ -18,7 +18,12 @@ export function Checkout() {
           const [total, setTotal] = useState(cart.total);
        -  return <Summary total={total} />;
        +  const [code, setCode] = useState("");
        +  return (
        +    <Summary total={total}>
        +      <DiscountField value={code} onChange={setCode} />
        +    </Summary>
        +  );
         }
        """

    static func item(_ n: Int, _ what: What, at seconds: Double = 120) -> Item {
        Item(id: "item-\(n)", rev: 1, place: UInt64(n), at: ago(seconds), what: what)
    }

    static func count(_ to: Int) -> String {
        (1...to).map { "\($0). The number \($0), and a short remark about it." }.joined(separator: "\n")
    }

    /// What Claude Code shows for "/usage", as `kr` sends it: whole rows from the top, without its frame.
    static func page(_ name: String, further: Bool = false, used: Int = 38, seen: UInt64 = 1) -> AskWhat {
        let days = { (month: String) in
            (1...24).map { "  \($0 < 10 ? "0" : "")\($0) \(month)   \(12 + $0 * 3) messages   \(40 + $0 * 7)k tokens" }
        }
        let rows = name != "Usage" ? ["Version   2.1.358", "Folder    ~/work/shop", "Model     Opus 5.6", "Account   Riley"]
            : further ? ["The month before", ""] + days("Nov") : [
            "Current session", "  ████░░░░░░  \(used)% used", "  Resets at 14:00", "",
            "Current week, all models", "  ██░░░░░░░░  21% used", "  Resets on 4 January at 09:00", "",
            "What counts toward it", "",
            "  Long conversations use more of it with each message, because all that was said is read again. /compact makes them short.",
            "", "Each day", "",
        ] + days("Dec")
        return .inTerminal(
            text: "Claude Code is waiting for you", rows: rows,
            keys: ["left", "right", "esc"] + (name != "Usage" ? [] : [further ? "pageup" : "pagedown"]),
            seen: seen, page: name)
    }

    static var long: [Item] {
        var list: [Item] = []
        for n in 0..<50 {
            list.append(item(2 * n + 1, .said(text: "Question \(n + 1)", files: [], queued: false)))
            let text = switch n % 5 {
            case 0: "Short answer \(n + 1)."
            case 1: "## Plan \(n + 1)\n\nRead the callers, then change **send**.\n\n- one\n- two\n- three"
            case 2: "Here is the code:\n\n```swift\nfunc send(_ text: String) throws {\n    guard !text.isEmpty else { return }\n    try queue.add(text)\n    flush()\n}\n```\n\nIt keeps the order."
            case 3: "| File | Lines | State |\n|---|---|---|\n| Checkout.tsx | 48 | done |\n| Cart.tsx | 12 | open |\n| total.ts | 7 | done |"
            default: (1...6).map { "Paragraph \($0) of answer \(n + 1): the discount applies before tax and after the gift card." }.joined(separator: "\n\n")
            }
            list.append(item(2 * n + 2, .wrote(text: text, writing: false)))
        }
        list.append(item(101, .said(text: "Count to 100", files: [], queued: false)))
        list.append(item(102, .wrote(text: count(100), writing: false)))
        list.append(item(103, .said(text: "Count again", files: [], queued: false)))
        list.append(item(104, .wrote(text: count(100), writing: false)))
        return list
    }

    static func file(_ name: String, _ size: UInt64, _ mime: String) -> FileRef {
        FileRef(path: home + "/work/shop/" + name, name: name, size: size, mime: mime)
    }

    static func items(_ session: String, scenario: String = "") -> [Item] {
        // As a session looks just after "claude" was typed: hardly anything.
        if scenario == "stream" {
            return [item(1, .ran(title: "claude", detail: "", state: .open, output: "", more: false,
                                 exit: nil, took: nil, folder: nil), at: 5)]
        }
        // A page an agent wrote.
        if scenario == "page", session == "claude" {
            let page = file("tides.html", 2000, "text/html")
            let lines = (1...44).map { "+<p>Line \($0) of a page about tides.</p>" }
            return [
                item(1, .ran(title: "Check for an existing folder, busy ports and the version of Python that is installed",
                             detail: "ls -la /tmp/tides 2>&1; ss -ltn | grep -E ':(8000|8123)'; python3 --version",
                             state: .good, output: "", more: false, exit: 0, took: 1200, folder: nil, icon: "command")),
                item(2, .edited(file: page, created: true, added: 44, removed: 0,
                                diff: (["@@ -0,0 +1,44 @@"] + lines).joined(separator: "\n"))),
                item(3, .file(file: page)),
            ]
        }
        // Lines that an agent broke itself.
        if scenario == "lines", session == "claude" {
            return [item(1, .wrote(text: """
            Tests: 12 passed
            Lint: **clean**

            > The first line.
            > The second line.

            - A point
              and more of it
            - Another

            What is left:

            - [ ] Buy **milk** at [the shop](https://example.com)
            - [x] Call the bank
              - [ ] Ask for the new card
            - [y] is no box
            - `[x]` is code

            1. [ ] keeps its number

            In two
            lines
            ===

            | Table | Rows |
            |-|-|
            | prices | 41,208 |
            """, writing: false))]
        }
        // Colours that a program chose for a dark screen.
        if scenario == "lines", session == "shell" {
            return [item(1, .ran(title: "./install.sh", detail: "./install.sh", state: .good, output: """
                \u{1B}[38;2;153;153;153m  Version: \u{1B}[38;2;215;119;87m2.1.0\u{1B}[0m
                \u{1B}[38;2;153;153;153m  Location: \u{1B}[38;2;255;255;255m~/.local/bin/tool\u{1B}[0m
                \u{1B}[38;5;220m! Setup notes:\u{1B}[0m
                \u{1B}[48;2;20;60;120;38;2;255;255;255m On its own ground \u{1B}[0m

                """, more: false, exit: 0, took: 19_000, folder: nil))]
        }
        // A shell once more, after an agent in it has ended.
        if scenario == "ended", session == "shell" {
            let shell = { (n: Int, title: String, output: String) in
                item(n, .ran(title: title, detail: "", state: .good, output: output, more: false, exit: 0,
                             took: 90, folder: home + "/work/shop"))
            }
            return [
                shell(1, "git status", "nothing to commit, working tree clean\n"),
                item(2, .said(text: "Say when the tide is high.", files: [], queued: false, held: false)),
                item(3, .ran(title: "Read tides.py", detail: "", state: .good, output: "", more: false, exit: nil,
                             took: 200, folder: nil, icon: "file")),
                item(4, .ran(title: "Ran python3 tides.py", detail: "python3 tides.py", state: .good,
                             output: "High at 14:20\n", more: false, exit: 0, took: 1400, folder: nil)),
                item(5, .wrote(text: "High tide is at 14:20.", writing: false)),
                item(6, .ran(title: "Compared the tables", detail: "", state: .unknown, output: "", more: false,
                             exit: nil, took: nil, folder: nil, icon: "other")),
                shell(7, "git log --oneline", "4f2a91c Read the tides from a file\n"),
            ]
        }
        // An empty shell, where the big buttons are.
        if scenario == "aliases", session == "shell" { return [] }
        // A long conversation: a hundred things, with code, tables and two very long answers.
        if scenario == "long-way", session == "claude" {
            return (1...220).map { item($0, .wrote(text: "Row \($0). " + String(repeating: "It has a few words. ", count: Int($0) % 5 * 2), writing: false)) }
        }
        if scenario == "long-talk", session == "claude" {
            return long
        }
        return switch session {
        case "site":
            [
                item(1, .said(text: "Add a pricing page with all three plans.", files: [], queued: false, held: false), at: 1500),
                item(2, .ran(title: "Ran npm run build", detail: "npm run build", state: .good,
                             output: "12 pages built in 3.41s\n", more: false, exit: 0, took: 4100, folder: nil,
                             icon: "command"), at: 400),
                item(3, .wrote(text: "Added the pricing page. The plans stand side by side, and one below the other on a phone.",
                               writing: false), at: 300),
            ]
        case "claude":
            [
                item(1, .said(text: "Add a discount code field to checkout.", files: [], queued: false, held: false), at: 600),
                item(2, .thought(text: "The checkout page is Checkout.tsx. Codes need a table first.")),
                item(3, .ran(title: "Read Checkout.tsx", detail: "src/pages/Checkout.tsx", state: .good,
                             output: "", more: false, exit: nil, took: 200, folder: nil, icon: "file")),
                item(4, .edited(file: file("Checkout.tsx", 4200, "text/plain"), created: false, added: 48,
                                removed: 6, diff: diff)),
                item(5, .ran(title: "Ran npm test", detail: "npm test", state: .good,
                             output: "Test Files  12 passed (12)\n     Tests  \u{1B}[32m42 passed\u{1B}[0m (42)\n",
                             more: false, exit: 0, took: 6100, folder: nil, icon: "command")),
                item(6, .wrote(text: wrote, writing: false)),
                item(7, .file(file: file("discount-flow.png", 184_000, "image/png"))),
                item(8, .link(url: "http://localhost:5173/checkout", port: 5173, title: "Shop", up: true)),
                item(9, .todo(entries: [
                    TodoEntry(text: "Add the field", state: .done),
                    TodoEntry(text: "Create the discount table", state: .doing),
                    TodoEntry(text: "Test with a real code", state: .open),
                ])),
                item(10, .wrote(text: "Now the table itself. I'll run the migration on staging.", writing: false),
                     at: 45),
            ]
        case "release":
            [
                item(1, .said(text: "Cut the 1.0 release.", files: [], queued: false, held: false), at: 500),
                item(2, .asked(ask: "old", title: "Run a command", detail: "git fetch --tags", reply: "Allowed")),
                item(3, .wrote(text: "Two branches could be it.", writing: false)),
            ]
        case "codex":
            [
                item(1, .said(text: "Make retries back off properly, see [errors.log].",
                              files: [file("errors.log", 9000, "text/plain")], queued: false, held: false), at: 800),
                item(2, .plan(text: "1. Read the client\n2. Add jitter and a ceiling\n3. Run the tests")),
                item(3, .ran(title: "Ran cargo test retry", detail: "cargo test retry", state: .good,
                             output: "running 1 test\ntest retry_gives_up ... \u{1B}[32mok\u{1B}[0m\n",
                             more: false, exit: 0, took: 14_000, folder: nil, icon: "command")),
                item(4, .wrote(text: "Rewriting the retry logic.", writing: true)),
                item(5, .said(text: "Keep the public API as it is.", files: [], queued: true, held: false)),
            ] + (scenario == "held" ? [
                item(6, .said(text: "Then update the changelog.", files: [], queued: true, held: true)),
                item(7, .said(text: "Then tag the release.", files: [], queued: true, held: true)),
            ] : [])
        case "shell":
            [
                item(1, .ran(title: "git status", detail: "", state: .good,
                             output: "On branch main\nYour branch is up to date with 'origin/main'.\n\nnothing to commit, working tree clean\n",
                             more: false, exit: 0, took: 90, folder: home + "/Downloads"), at: 900),
                item(2, .ran(title: "cd ~/work/shop", detail: "", state: .good, output: "", more: false, exit: 0,
                             took: 5, folder: home + "/Downloads")),
                item(3, .ran(title: "npm test", detail: "", state: .failed,
                             output: (1...48).map { "  \($0 % 7 == 0 ? "\u{1B}[31mx\u{1B}[0m" : "\u{1B}[32mok\u{1B}[0m") checkout handles case \($0)" }.joined(separator: "\n") + "\n",
                             more: false, exit: 1, took: 12_000, folder: home + "/work/shop")),
            ]
        case "build":
            [
                item(1, .ran(title: "cargo build --release", detail: "", state: .running,
                             output: "   Compiling serde v1.0.228\n   Compiling engine-core v0.4.1\n",
                             more: true, exit: nil, took: nil, folder: "/home/riley/src/engine"), at: 840)
            ]
        default:
            []
        }
    }

    private static let wrote = """
        ## Discount codes

        The field is in. It **checks the code** as you type and shows the new total.

        - Codes are case-insensitive
        - An expired code says so under the field

        ```ts
        const total = apply(code, cart.total);
        ```

        | Code | Off |
        | --- | --- |
        | SPRING | 10% |
        | STAFF | 25% |
        """

    static let screen = ScreenText(
        title: "notes.md",
        rows: [
            "# Release checklist", "", "- tag the build", "- write the changelog",
            "- check the install line on a clean machine", "- \u{1B}[1mtell support\u{1B}[0m before it goes out",
            "", "Friday, not before.", "", "",
        ],
        cursor: Spot(row: 7, col: 19), status: "[ Read 10 lines ]", wraps: [], edits: true)

    /// A terminal's picture of the demo, with colours.
    static let terminal = """
        \u{1B}[1;32mriley@studio\u{1B}[0m \u{1B}[1;34m~/work/shop\u{1B}[0m % npm test\r
        \r
        \u{1B}[32m ✓\u{1B}[0m src/pages/Checkout.test.tsx (9)\r
        \u{1B}[32m ✓\u{1B}[0m src/lib/discount.test.ts (14)\r
        \u{1B}[32m ✓\u{1B}[0m src/lib/total.test.ts (19)\r
        \r
         Test Files  \u{1B}[1;32m3 passed\u{1B}[0m (3)\r
              Tests  \u{1B}[1;32m42 passed\u{1B}[0m (42)\r
        \r
        \u{1B}[1;32mriley@studio\u{1B}[0m \u{1B}[1;34m~/work/shop\u{1B}[0m % \u{20}
        """
}
#endif
