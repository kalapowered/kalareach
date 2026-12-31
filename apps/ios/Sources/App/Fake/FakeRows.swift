// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// What the plugins offer in each state. scripts/demo-rows.py writes this file.

#if DEBUG
enum FakeRows {
    static let claudeAsks: [PaletteCommand] = [
        PaletteCommand(id: "claude/stop", name: "Stop", hint: "Esc", icon: "stop", does: .run, order: 0),
    ]

    static let claudeNew: [PaletteCommand] = [
        PaletteCommand(id: "claude/model", name: "Model: Opus", hint: "/model", icon: "model", does: .pick(choices: [
            PickChoice(id: "opus", name: "Opus", detail: "Opus 5.6 · For complex work and everyday tasks · $4/$20 per Mtok"),
            PickChoice(id: "fable", name: "Fable", detail: "Fable 5.2 · For your toughest challenges · $8/$40 per Mtok"),
            PickChoice(id: "sonnet", name: "Sonnet", detail: "Sonnet 5.6 · Most efficient for simpler tasks · $2/$10 per Mtok"),
            PickChoice(id: "haiku", name: "Haiku", detail: "Haiku 5.5 · Fastest for quick answers · $0.10/$0.50 per Mtok ($0.5 …"),
        ], now: "opus"), order: 0),
        PaletteCommand(id: "claude/mode", name: "Mode: Ask first", hint: "", icon: "plan", does: .pick(choices: [
            PickChoice(id: "default", name: "Ask first", detail: "Asks before it changes or runs something"),
            PickChoice(id: "acceptEdits", name: "Accept edits", detail: "Changes files itself, asks before commands"),
            PickChoice(id: "plan", name: "Plan", detail: "Only plans, changes nothing"),
            PickChoice(id: "auto", name: "Auto", detail: "Decides itself, asks rarely"),
        ], now: "default"), order: 1),
        PaletteCommand(id: "claude/effort", name: "Effort: Medium", hint: "/effort", icon: "effort", does: .pick(choices: [
            PickChoice(id: "low", name: "Low", detail: ""),
            PickChoice(id: "medium", name: "Medium", detail: ""),
            PickChoice(id: "high", name: "High", detail: ""),
            PickChoice(id: "xhigh", name: "Very high", detail: ""),
            PickChoice(id: "max", name: "Maximum", detail: ""),
        ], now: "medium"), order: 2),
        PaletteCommand(id: "claude/ultracode", name: "Turn on Ultracode", hint: "/effort ultracode, uses more tokens", icon: "boost", does: .run, order: 3),
        PaletteCommand(id: "claude/new", name: "New conversation", hint: "/clear", icon: "new", does: .run, order: 4),
        PaletteCommand(id: "claude/compact", name: "Summarise", hint: "/compact", icon: "compact", does: .run, order: 5),
        PaletteCommand(id: "claude/review", name: "Review changes", hint: "/review", icon: "review", does: .run, order: 6),
        PaletteCommand(id: "claude/context", name: "Context", hint: "/context", icon: "context", does: .run, order: 7),
        PaletteCommand(id: "claude/usage", name: "Usage", hint: "/usage", icon: "usage", does: .run, order: 8),
        PaletteCommand(id: "claude/resume", name: "Resume", hint: "/resume", icon: "resume", does: .pick(choices: [
            PickChoice(id: "8d327278-924b-4bf8-973a-da0b93def152", name: "Say apple.", detail: "just now"),
        ], now: nil), order: 9),
        PaletteCommand(id: "claude/init", name: "Set up CLAUDE.md", hint: "/init", icon: "file", does: .run, order: 10),
        PaletteCommand(id: "claude/skill/sea:tides", name: "sea:tides", hint: "/sea:tides", icon: "run", does: .fill(hint: "[day]"), order: 20),
    ]

    static let claudeRests: [PaletteCommand] = [
        PaletteCommand(id: "claude/model", name: "Model: Opus", hint: "/model", icon: "model", does: .pick(choices: [
            PickChoice(id: "opus", name: "Opus", detail: "Opus 5.6 · For complex work and everyday tasks · $4/$20 per Mtok"),
            PickChoice(id: "fable", name: "Fable", detail: "Fable 5.2 · For your toughest challenges · $8/$40 per Mtok"),
            PickChoice(id: "sonnet", name: "Sonnet", detail: "Sonnet 5.6 · Most efficient for simpler tasks · $2/$10 per Mtok"),
            PickChoice(id: "haiku", name: "Haiku", detail: "Haiku 5.5 · Fastest for quick answers · $0.10/$0.50 per Mtok ($0.5 …"),
        ], now: "opus"), order: 0),
        PaletteCommand(id: "claude/mode", name: "Mode: Ask first", hint: "", icon: "plan", does: .pick(choices: [
            PickChoice(id: "default", name: "Ask first", detail: "Asks before it changes or runs something"),
            PickChoice(id: "acceptEdits", name: "Accept edits", detail: "Changes files itself, asks before commands"),
            PickChoice(id: "plan", name: "Plan", detail: "Only plans, changes nothing"),
            PickChoice(id: "auto", name: "Auto", detail: "Decides itself, asks rarely"),
        ], now: "default"), order: 1),
        PaletteCommand(id: "claude/effort", name: "Effort: Medium", hint: "/effort", icon: "effort", does: .pick(choices: [
            PickChoice(id: "low", name: "Low", detail: ""),
            PickChoice(id: "medium", name: "Medium", detail: ""),
            PickChoice(id: "high", name: "High", detail: ""),
            PickChoice(id: "xhigh", name: "Very high", detail: ""),
            PickChoice(id: "max", name: "Maximum", detail: ""),
        ], now: "medium"), order: 2),
        PaletteCommand(id: "claude/ultracode", name: "Turn on Ultracode", hint: "/effort ultracode, uses more tokens", icon: "boost", does: .run, order: 3),
        PaletteCommand(id: "claude/new", name: "New conversation", hint: "/clear", icon: "new", does: .pick(choices: [
            PickChoice(id: "start", name: "Start a new conversation", detail: "Resume brings this one back."),
        ], now: nil), order: 4),
        PaletteCommand(id: "claude/compact", name: "Summarise", hint: "/compact", icon: "compact", does: .pick(choices: [
            PickChoice(id: "start", name: "Summarise the conversation", detail: "Claude goes on with a summary only. You can still read everything here."),
        ], now: nil), order: 5),
        PaletteCommand(id: "claude/review", name: "Review changes", hint: "/review", icon: "review", does: .run, order: 6),
        PaletteCommand(id: "claude/context", name: "Context", hint: "/context", icon: "context", does: .run, order: 7),
        PaletteCommand(id: "claude/usage", name: "Usage", hint: "/usage", icon: "usage", does: .run, order: 8),
        PaletteCommand(id: "claude/resume", name: "Resume", hint: "/resume", icon: "resume", does: .pick(choices: [
            PickChoice(id: "8d327278-924b-4bf8-973a-da0b93def152", name: "Say apple.", detail: "just now"),
        ], now: nil), order: 9),
        PaletteCommand(id: "claude/init", name: "Set up CLAUDE.md", hint: "/init", icon: "file", does: .run, order: 10),
        PaletteCommand(id: "claude/skill/sea:tides", name: "sea:tides", hint: "/sea:tides", icon: "run", does: .fill(hint: "[day]"), order: 20),
    ]

    static let claudeWorks: [PaletteCommand] = [
        PaletteCommand(id: "claude/stop", name: "Stop", hint: "Esc", icon: "stop", does: .run, order: 0),
        PaletteCommand(id: "claude/mode", name: "Mode: Ask first", hint: "", icon: "plan", does: .pick(choices: [
            PickChoice(id: "default", name: "Ask first", detail: "Asks before it changes or runs something"),
            PickChoice(id: "acceptEdits", name: "Accept edits", detail: "Changes files itself, asks before commands"),
            PickChoice(id: "plan", name: "Plan", detail: "Only plans, changes nothing"),
            PickChoice(id: "auto", name: "Auto", detail: "Decides itself, asks rarely"),
        ], now: "default"), order: 1),
        PaletteCommand(id: "claude/ultracode", name: "Turn on Ultracode", hint: "/effort ultracode, uses more tokens", icon: "boost", does: .run, order: 2),
    ]

    static let codexAsks: [PaletteCommand] = [
        PaletteCommand(id: "codex/stop", name: "Stop", hint: "Esc", icon: "stop", does: .run, order: 0),
        PaletteCommand(id: "codex/model", name: "Model: GPT-6.3-Astra", hint: "/model", icon: "model", does: .pick(choices: [
            PickChoice(id: "gpt-6.3-astra", name: "GPT-6.3-Astra", detail: "Our most capable and intuitive model."),
            PickChoice(id: "gpt-6.2-sol", name: "GPT-6.2-Sol", detail: "Fast, go-to model for coding and everyday work."),
        ], now: "gpt-6.3-astra"), order: 1),
        PaletteCommand(id: "codex/effort", name: "Effort: Medium", hint: "/model", icon: "effort", does: .pick(choices: [
            PickChoice(id: "low", name: "Low", detail: "Fast responses with lighter reasoning"),
            PickChoice(id: "medium", name: "Medium", detail: "Balances speed and reasoning depth for everyday tasks"),
            PickChoice(id: "high", name: "High", detail: "Greater reasoning depth for complex problems"),
        ], now: "medium"), order: 2),
        PaletteCommand(id: "codex/permissions", name: "Permissions: Ask for approval", hint: "/permissions", icon: "permissions", does: .pick(choices: [
            PickChoice(id: "read-only", name: "Read Only", detail: ""),
            PickChoice(id: "default", name: "Ask for approval", detail: ""),
            PickChoice(id: "auto-review", name: "Approve for me", detail: ""),
            PickChoice(id: "full", name: "Full Access", detail: ""),
        ], now: "default"), order: 3),
        PaletteCommand(id: "codex/plan", name: "Plan mode: Off", hint: "/plan", icon: "plan", does: .pick(choices: [
            PickChoice(id: "default", name: "Off", detail: ""),
            PickChoice(id: "plan", name: "On", detail: ""),
        ], now: "default"), order: 4),
        PaletteCommand(id: "codex/quit", name: "Quit", hint: "/quit", icon: "exit", does: .run, order: 5),
    ]

    static let codexNew: [PaletteCommand] = [
        PaletteCommand(id: "codex/new", name: "New conversation", hint: "/new", icon: "new", does: .run, order: 0),
        PaletteCommand(id: "codex/resume", name: "Resume", hint: "/resume", icon: "resume", does: .pick(choices: [
            PickChoice(id: "th-0", name: "Why do the uploads time out?", detail: "3 h ago"),
        ], now: nil), order: 1),
        PaletteCommand(id: "codex/model", name: "Model: GPT-6.3-Astra", hint: "/model", icon: "model", does: .pick(choices: [
            PickChoice(id: "gpt-6.3-astra", name: "GPT-6.3-Astra", detail: "Our most capable and intuitive model."),
            PickChoice(id: "gpt-6.2-sol", name: "GPT-6.2-Sol", detail: "Fast, go-to model for coding and everyday work."),
        ], now: "gpt-6.3-astra"), order: 2),
        PaletteCommand(id: "codex/effort", name: "Effort: Medium", hint: "/model", icon: "effort", does: .pick(choices: [
            PickChoice(id: "low", name: "Low", detail: "Fast responses with lighter reasoning"),
            PickChoice(id: "medium", name: "Medium", detail: "Balances speed and reasoning depth for everyday tasks"),
            PickChoice(id: "high", name: "High", detail: "Greater reasoning depth for complex problems"),
        ], now: "medium"), order: 3),
        PaletteCommand(id: "codex/permissions", name: "Permissions: Ask for approval", hint: "/permissions", icon: "permissions", does: .pick(choices: [
            PickChoice(id: "read-only", name: "Read Only", detail: ""),
            PickChoice(id: "default", name: "Ask for approval", detail: ""),
            PickChoice(id: "auto-review", name: "Approve for me", detail: ""),
            PickChoice(id: "full", name: "Full Access", detail: ""),
        ], now: "default"), order: 4),
        PaletteCommand(id: "codex/plan", name: "Plan mode: Off", hint: "/plan", icon: "plan", does: .pick(choices: [
            PickChoice(id: "default", name: "Off", detail: ""),
            PickChoice(id: "plan", name: "On", detail: ""),
        ], now: "default"), order: 5),
        PaletteCommand(id: "codex/compact", name: "Summarise", hint: "/compact", icon: "compact", does: .run, order: 6),
        PaletteCommand(id: "codex/review", name: "Review changes", hint: "/review", icon: "review", does: .run, order: 7),
        PaletteCommand(id: "codex/init", name: "Set up AGENTS.md", hint: "/init", icon: "file", does: .run, order: 8),
        PaletteCommand(id: "codex/quit", name: "Quit", hint: "/quit", icon: "exit", does: .run, order: 9),
    ]

    static let codexRests: [PaletteCommand] = [
        PaletteCommand(id: "codex/new", name: "New conversation", hint: "/new", icon: "new", does: .pick(choices: [
            PickChoice(id: "start", name: "Start a new conversation", detail: "Resume brings this one back."),
        ], now: nil), order: 0),
        PaletteCommand(id: "codex/resume", name: "Resume", hint: "/resume", icon: "resume", does: .pick(choices: [
            PickChoice(id: "th-0", name: "Why do the uploads time out?", detail: "3 h ago"),
        ], now: nil), order: 1),
        PaletteCommand(id: "codex/model", name: "Model: GPT-6.3-Astra", hint: "/model", icon: "model", does: .pick(choices: [
            PickChoice(id: "gpt-6.3-astra", name: "GPT-6.3-Astra", detail: "Our most capable and intuitive model."),
            PickChoice(id: "gpt-6.2-sol", name: "GPT-6.2-Sol", detail: "Fast, go-to model for coding and everyday work."),
        ], now: "gpt-6.3-astra"), order: 2),
        PaletteCommand(id: "codex/effort", name: "Effort: Medium", hint: "/model", icon: "effort", does: .pick(choices: [
            PickChoice(id: "low", name: "Low", detail: "Fast responses with lighter reasoning"),
            PickChoice(id: "medium", name: "Medium", detail: "Balances speed and reasoning depth for everyday tasks"),
            PickChoice(id: "high", name: "High", detail: "Greater reasoning depth for complex problems"),
        ], now: "medium"), order: 3),
        PaletteCommand(id: "codex/permissions", name: "Permissions: Ask for approval", hint: "/permissions", icon: "permissions", does: .pick(choices: [
            PickChoice(id: "read-only", name: "Read Only", detail: ""),
            PickChoice(id: "default", name: "Ask for approval", detail: ""),
            PickChoice(id: "auto-review", name: "Approve for me", detail: ""),
            PickChoice(id: "full", name: "Full Access", detail: ""),
        ], now: "default"), order: 4),
        PaletteCommand(id: "codex/plan", name: "Plan mode: Off", hint: "/plan", icon: "plan", does: .pick(choices: [
            PickChoice(id: "default", name: "Off", detail: ""),
            PickChoice(id: "plan", name: "On", detail: ""),
        ], now: "default"), order: 5),
        PaletteCommand(id: "codex/compact", name: "Summarise", hint: "/compact", icon: "compact", does: .pick(choices: [
            PickChoice(id: "start", name: "Summarise the conversation", detail: "Codex goes on with a summary only. You can still read everything here."),
        ], now: nil), order: 6),
        PaletteCommand(id: "codex/review", name: "Review changes", hint: "/review", icon: "review", does: .run, order: 7),
        PaletteCommand(id: "codex/init", name: "Set up AGENTS.md", hint: "/init", icon: "file", does: .run, order: 8),
        PaletteCommand(id: "codex/quit", name: "Quit", hint: "/quit", icon: "exit", does: .run, order: 9),
    ]

    static let codexWorks: [PaletteCommand] = [
        PaletteCommand(id: "codex/stop", name: "Stop", hint: "Esc", icon: "stop", does: .run, order: 0),
        PaletteCommand(id: "codex/model", name: "Model: GPT-6.3-Astra", hint: "/model", icon: "model", does: .pick(choices: [
            PickChoice(id: "gpt-6.3-astra", name: "GPT-6.3-Astra", detail: "Our most capable and intuitive model."),
            PickChoice(id: "gpt-6.2-sol", name: "GPT-6.2-Sol", detail: "Fast, go-to model for coding and everyday work."),
        ], now: "gpt-6.3-astra"), order: 1),
        PaletteCommand(id: "codex/effort", name: "Effort: Medium", hint: "/model", icon: "effort", does: .pick(choices: [
            PickChoice(id: "low", name: "Low", detail: "Fast responses with lighter reasoning"),
            PickChoice(id: "medium", name: "Medium", detail: "Balances speed and reasoning depth for everyday tasks"),
            PickChoice(id: "high", name: "High", detail: "Greater reasoning depth for complex problems"),
        ], now: "medium"), order: 2),
        PaletteCommand(id: "codex/permissions", name: "Permissions: Ask for approval", hint: "/permissions", icon: "permissions", does: .pick(choices: [
            PickChoice(id: "read-only", name: "Read Only", detail: ""),
            PickChoice(id: "default", name: "Ask for approval", detail: ""),
            PickChoice(id: "auto-review", name: "Approve for me", detail: ""),
            PickChoice(id: "full", name: "Full Access", detail: ""),
        ], now: "default"), order: 3),
        PaletteCommand(id: "codex/plan", name: "Plan mode: Off", hint: "/plan", icon: "plan", does: .pick(choices: [
            PickChoice(id: "default", name: "Off", detail: ""),
            PickChoice(id: "plan", name: "On", detail: ""),
        ], now: "default"), order: 4),
        PaletteCommand(id: "codex/quit", name: "Quit", hint: "/quit", icon: "exit", does: .run, order: 5),
    ]

    static let nanoOpen: [PaletteCommand] = [
        PaletteCommand(id: "nano/save", name: "Save", hint: "^O", icon: "save", does: .run, order: 0),
        PaletteCommand(id: "nano/exit", name: "Exit", hint: "^X", icon: "exit", does: .run, order: 1),
        PaletteCommand(id: "nano/find", name: "Find", hint: "^W", icon: "search", does: .fill(hint: "Text to find"), order: 2),
        PaletteCommand(id: "nano/cut", name: "Cut line", hint: "^K", icon: "", does: .run, order: 3),
        PaletteCommand(id: "nano/paste", name: "Paste", hint: "^U", icon: "paste", does: .run, order: 4),
        PaletteCommand(id: "nano/page-up", name: "Page up", hint: "^Y", icon: "", does: .run, order: 5),
        PaletteCommand(id: "nano/page-down", name: "Page down", hint: "^V", icon: "", does: .run, order: 6),
        PaletteCommand(id: "nano/line", name: "Go to line", hint: "^_", icon: "", does: .fill(hint: "Line number"), order: 7),
        PaletteCommand(id: "nano/justify", name: "Justify", hint: "^J", icon: "", does: .run, order: 8),
        PaletteCommand(id: "nano/insert", name: "Read file", hint: "^R", icon: "", does: .fill(hint: "File name"), order: 9),
        PaletteCommand(id: "nano/position", name: "Cursor position", hint: "^C", icon: "", does: .run, order: 10),
        PaletteCommand(id: "nano/spell", name: "Check spelling", hint: "^T", icon: "", does: .run, order: 11),
        PaletteCommand(id: "nano/help", name: "Help", hint: "^G", icon: "help", does: .run, order: 12),
        PaletteCommand(id: "nano/up", name: "Up", hint: "↑", icon: "", does: .run, order: 13),
        PaletteCommand(id: "nano/down", name: "Down", hint: "↓", icon: "", does: .run, order: 14),
        PaletteCommand(id: "nano/left", name: "Left", hint: "←", icon: "", does: .run, order: 15),
        PaletteCommand(id: "nano/right", name: "Right", hint: "→", icon: "", does: .run, order: 16),
        PaletteCommand(id: "nano/word-left", name: "Word left", hint: "^←", icon: "", does: .run, order: 17),
        PaletteCommand(id: "nano/word-right", name: "Word right", hint: "^→", icon: "", does: .run, order: 18),
    ]

    static let opencodeNew: [PaletteCommand] = [
        PaletteCommand(id: "opencode/resume", name: "Resume", hint: "/sessions", icon: "resume", does: .pick(choices: [
            PickChoice(id: "ses_1", name: "Fix the build", detail: "just now"),
            PickChoice(id: "ses_2", name: "Write the notes", detail: "4 h ago"),
        ], now: nil), order: 0),
        PaletteCommand(id: "opencode/model", name: "Model", hint: "/models", icon: "model", does: .pick(choices: [
            PickChoice(id: "opencode/crux-alpha", name: "Crux-Alpha Free", detail: "opencode"),
            PickChoice(id: "opencode/flint", name: "Flint 1.1 Free", detail: "opencode"),
        ], now: nil), order: 1),
        PaletteCommand(id: "opencode/agent", name: "Plan or build", hint: "/agents", icon: "plan", does: .pick(choices: [
            PickChoice(id: "build", name: "Build", detail: ""),
            PickChoice(id: "plan", name: "Plan", detail: ""),
        ], now: nil), order: 2),
        PaletteCommand(id: "opencode/command/init", name: "Set up AGENTS.md", hint: "/init", icon: "file", does: .run, order: 3),
        PaletteCommand(id: "opencode/command/review", name: "Review changes", hint: "/review", icon: "review", does: .run, order: 4),
        PaletteCommand(id: "opencode/command/goal", name: "Set a goal", hint: "/goal", icon: "run", does: .fill(hint: "The goal, or pause, resume or clear"), order: 5),
        PaletteCommand(id: "opencode/command/automation", name: "Set an automation", hint: "/automation", icon: "run", does: .fill(hint: "What to do and when, or list"), order: 6),
        PaletteCommand(id: "opencode/quit", name: "Quit", hint: "/quit", icon: "exit", does: .run, order: 7),
    ]

    static let opencodeRests: [PaletteCommand] = [
        PaletteCommand(id: "opencode/new", name: "New conversation", hint: "/new", icon: "new", does: .pick(choices: [
            PickChoice(id: "start", name: "Start a new conversation", detail: "Resume brings this one back."),
        ], now: nil), order: 0),
        PaletteCommand(id: "opencode/resume", name: "Resume", hint: "/sessions", icon: "resume", does: .pick(choices: [
            PickChoice(id: "ses_2", name: "Write the notes", detail: "4 h ago"),
        ], now: nil), order: 1),
        PaletteCommand(id: "opencode/model", name: "Model: Crux-Alpha Free", hint: "/models", icon: "model", does: .pick(choices: [
            PickChoice(id: "opencode/crux-alpha", name: "Crux-Alpha Free", detail: "opencode"),
            PickChoice(id: "opencode/flint", name: "Flint 1.1 Free", detail: "opencode"),
        ], now: "opencode/crux-alpha"), order: 2),
        PaletteCommand(id: "opencode/agent", name: "Mode: Build", hint: "/agents", icon: "plan", does: .pick(choices: [
            PickChoice(id: "build", name: "Build", detail: ""),
            PickChoice(id: "plan", name: "Plan", detail: ""),
        ], now: "build"), order: 3),
        PaletteCommand(id: "opencode/compact", name: "Summarise", hint: "/compact", icon: "compact", does: .pick(choices: [
            PickChoice(id: "start", name: "Summarise the conversation", detail: "OpenCode goes on with a summary only. You can still read everything here."),
        ], now: nil), order: 4),
        PaletteCommand(id: "opencode/command/init", name: "Set up AGENTS.md", hint: "/init", icon: "file", does: .run, order: 5),
        PaletteCommand(id: "opencode/command/review", name: "Review changes", hint: "/review", icon: "review", does: .run, order: 6),
        PaletteCommand(id: "opencode/command/goal", name: "Set a goal", hint: "/goal", icon: "run", does: .fill(hint: "The goal, or pause, resume or clear"), order: 7),
        PaletteCommand(id: "opencode/command/automation", name: "Set an automation", hint: "/automation", icon: "run", does: .fill(hint: "What to do and when, or list"), order: 8),
        PaletteCommand(id: "opencode/quit", name: "Quit", hint: "/quit", icon: "exit", does: .run, order: 9),
    ]

    static let opencodeWorks: [PaletteCommand] = [
        PaletteCommand(id: "opencode/stop", name: "Stop", hint: "Esc", icon: "stop", does: .run, order: 0),
        PaletteCommand(id: "opencode/model", name: "Model: Crux-Alpha Free", hint: "/models", icon: "model", does: .pick(choices: [
            PickChoice(id: "opencode/crux-alpha", name: "Crux-Alpha Free", detail: "opencode"),
            PickChoice(id: "opencode/flint", name: "Flint 1.1 Free", detail: "opencode"),
        ], now: "opencode/crux-alpha"), order: 1),
        PaletteCommand(id: "opencode/agent", name: "Mode: Build", hint: "/agents", icon: "plan", does: .pick(choices: [
            PickChoice(id: "build", name: "Build", detail: ""),
            PickChoice(id: "plan", name: "Plan", detail: ""),
        ], now: "build"), order: 2),
        PaletteCommand(id: "opencode/quit", name: "Quit", hint: "/quit", icon: "exit", does: .run, order: 3),
    ]
}
#endif
