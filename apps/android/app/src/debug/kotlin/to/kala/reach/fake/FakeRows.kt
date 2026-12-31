// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// What the plugins offer in each state. scripts/demo-rows.py writes this file.

package to.kala.reach.fake

import uniffi.kr_wire.Does
import uniffi.kr_wire.PaletteCommand
import uniffi.kr_wire.PickChoice

object FakeRows {
    val claudeAsks = listOf(
        PaletteCommand("claude/stop", "Stop", "Esc", "stop", Does.Run, 0u),
    )

    val claudeNew = listOf(
        PaletteCommand("claude/model", "Model: Opus", "/model", "model", Does.Pick(listOf(
            PickChoice("opus", "Opus", "Opus 5.6 · For complex work and everyday tasks · \$4/\$20 per Mtok"),
            PickChoice("fable", "Fable", "Fable 5.2 · For your toughest challenges · \$8/\$40 per Mtok"),
            PickChoice("sonnet", "Sonnet", "Sonnet 5.6 · Most efficient for simpler tasks · \$2/\$10 per Mtok"),
            PickChoice("haiku", "Haiku", "Haiku 5.5 · Fastest for quick answers · \$0.10/\$0.50 per Mtok (\$0.5 …"),
        ), "opus"), 0u),
        PaletteCommand("claude/mode", "Mode: Ask first", "", "plan", Does.Pick(listOf(
            PickChoice("default", "Ask first", "Asks before it changes or runs something"),
            PickChoice("acceptEdits", "Accept edits", "Changes files itself, asks before commands"),
            PickChoice("plan", "Plan", "Only plans, changes nothing"),
            PickChoice("auto", "Auto", "Decides itself, asks rarely"),
        ), "default"), 1u),
        PaletteCommand("claude/effort", "Effort: Medium", "/effort", "effort", Does.Pick(listOf(
            PickChoice("low", "Low", ""),
            PickChoice("medium", "Medium", ""),
            PickChoice("high", "High", ""),
            PickChoice("xhigh", "Very high", ""),
            PickChoice("max", "Maximum", ""),
        ), "medium"), 2u),
        PaletteCommand("claude/ultracode", "Turn on Ultracode", "/effort ultracode, uses more tokens", "boost", Does.Run, 3u),
        PaletteCommand("claude/new", "New conversation", "/clear", "new", Does.Run, 4u),
        PaletteCommand("claude/compact", "Summarise", "/compact", "compact", Does.Run, 5u),
        PaletteCommand("claude/review", "Review changes", "/review", "review", Does.Run, 6u),
        PaletteCommand("claude/context", "Context", "/context", "context", Does.Run, 7u),
        PaletteCommand("claude/usage", "Usage", "/usage", "usage", Does.Run, 8u),
        PaletteCommand("claude/resume", "Resume", "/resume", "resume", Does.Pick(listOf(
            PickChoice("8d327278-924b-4bf8-973a-da0b93def152", "Say apple.", "just now"),
        ), null), 9u),
        PaletteCommand("claude/init", "Set up CLAUDE.md", "/init", "file", Does.Run, 10u),
        PaletteCommand("claude/skill/sea:tides", "sea:tides", "/sea:tides", "run", Does.Fill("[day]"), 20u),
    )

    val claudeRests = listOf(
        PaletteCommand("claude/model", "Model: Opus", "/model", "model", Does.Pick(listOf(
            PickChoice("opus", "Opus", "Opus 5.6 · For complex work and everyday tasks · \$4/\$20 per Mtok"),
            PickChoice("fable", "Fable", "Fable 5.2 · For your toughest challenges · \$8/\$40 per Mtok"),
            PickChoice("sonnet", "Sonnet", "Sonnet 5.6 · Most efficient for simpler tasks · \$2/\$10 per Mtok"),
            PickChoice("haiku", "Haiku", "Haiku 5.5 · Fastest for quick answers · \$0.10/\$0.50 per Mtok (\$0.5 …"),
        ), "opus"), 0u),
        PaletteCommand("claude/mode", "Mode: Ask first", "", "plan", Does.Pick(listOf(
            PickChoice("default", "Ask first", "Asks before it changes or runs something"),
            PickChoice("acceptEdits", "Accept edits", "Changes files itself, asks before commands"),
            PickChoice("plan", "Plan", "Only plans, changes nothing"),
            PickChoice("auto", "Auto", "Decides itself, asks rarely"),
        ), "default"), 1u),
        PaletteCommand("claude/effort", "Effort: Medium", "/effort", "effort", Does.Pick(listOf(
            PickChoice("low", "Low", ""),
            PickChoice("medium", "Medium", ""),
            PickChoice("high", "High", ""),
            PickChoice("xhigh", "Very high", ""),
            PickChoice("max", "Maximum", ""),
        ), "medium"), 2u),
        PaletteCommand("claude/ultracode", "Turn on Ultracode", "/effort ultracode, uses more tokens", "boost", Does.Run, 3u),
        PaletteCommand("claude/new", "New conversation", "/clear", "new", Does.Pick(listOf(
            PickChoice("start", "Start a new conversation", "Resume brings this one back."),
        ), null), 4u),
        PaletteCommand("claude/compact", "Summarise", "/compact", "compact", Does.Pick(listOf(
            PickChoice("start", "Summarise the conversation", "Claude goes on with a summary only. You can still read everything here."),
        ), null), 5u),
        PaletteCommand("claude/review", "Review changes", "/review", "review", Does.Run, 6u),
        PaletteCommand("claude/context", "Context", "/context", "context", Does.Run, 7u),
        PaletteCommand("claude/usage", "Usage", "/usage", "usage", Does.Run, 8u),
        PaletteCommand("claude/resume", "Resume", "/resume", "resume", Does.Pick(listOf(
            PickChoice("8d327278-924b-4bf8-973a-da0b93def152", "Say apple.", "just now"),
        ), null), 9u),
        PaletteCommand("claude/init", "Set up CLAUDE.md", "/init", "file", Does.Run, 10u),
        PaletteCommand("claude/skill/sea:tides", "sea:tides", "/sea:tides", "run", Does.Fill("[day]"), 20u),
    )

    val claudeWorks = listOf(
        PaletteCommand("claude/stop", "Stop", "Esc", "stop", Does.Run, 0u),
        PaletteCommand("claude/mode", "Mode: Ask first", "", "plan", Does.Pick(listOf(
            PickChoice("default", "Ask first", "Asks before it changes or runs something"),
            PickChoice("acceptEdits", "Accept edits", "Changes files itself, asks before commands"),
            PickChoice("plan", "Plan", "Only plans, changes nothing"),
            PickChoice("auto", "Auto", "Decides itself, asks rarely"),
        ), "default"), 1u),
        PaletteCommand("claude/ultracode", "Turn on Ultracode", "/effort ultracode, uses more tokens", "boost", Does.Run, 2u),
    )

    val codexAsks = listOf(
        PaletteCommand("codex/stop", "Stop", "Esc", "stop", Does.Run, 0u),
        PaletteCommand("codex/model", "Model: GPT-6.3-Astra", "/model", "model", Does.Pick(listOf(
            PickChoice("gpt-6.3-astra", "GPT-6.3-Astra", "Our most capable and intuitive model."),
            PickChoice("gpt-6.2-sol", "GPT-6.2-Sol", "Fast, go-to model for coding and everyday work."),
        ), "gpt-6.3-astra"), 1u),
        PaletteCommand("codex/effort", "Effort: Medium", "/model", "effort", Does.Pick(listOf(
            PickChoice("low", "Low", "Fast responses with lighter reasoning"),
            PickChoice("medium", "Medium", "Balances speed and reasoning depth for everyday tasks"),
            PickChoice("high", "High", "Greater reasoning depth for complex problems"),
        ), "medium"), 2u),
        PaletteCommand("codex/permissions", "Permissions: Ask for approval", "/permissions", "permissions", Does.Pick(listOf(
            PickChoice("read-only", "Read Only", ""),
            PickChoice("default", "Ask for approval", ""),
            PickChoice("auto-review", "Approve for me", ""),
            PickChoice("full", "Full Access", ""),
        ), "default"), 3u),
        PaletteCommand("codex/plan", "Plan mode: Off", "/plan", "plan", Does.Pick(listOf(
            PickChoice("default", "Off", ""),
            PickChoice("plan", "On", ""),
        ), "default"), 4u),
        PaletteCommand("codex/quit", "Quit", "/quit", "exit", Does.Run, 5u),
    )

    val codexNew = listOf(
        PaletteCommand("codex/new", "New conversation", "/new", "new", Does.Run, 0u),
        PaletteCommand("codex/resume", "Resume", "/resume", "resume", Does.Pick(listOf(
            PickChoice("th-0", "Why do the uploads time out?", "3 h ago"),
        ), null), 1u),
        PaletteCommand("codex/model", "Model: GPT-6.3-Astra", "/model", "model", Does.Pick(listOf(
            PickChoice("gpt-6.3-astra", "GPT-6.3-Astra", "Our most capable and intuitive model."),
            PickChoice("gpt-6.2-sol", "GPT-6.2-Sol", "Fast, go-to model for coding and everyday work."),
        ), "gpt-6.3-astra"), 2u),
        PaletteCommand("codex/effort", "Effort: Medium", "/model", "effort", Does.Pick(listOf(
            PickChoice("low", "Low", "Fast responses with lighter reasoning"),
            PickChoice("medium", "Medium", "Balances speed and reasoning depth for everyday tasks"),
            PickChoice("high", "High", "Greater reasoning depth for complex problems"),
        ), "medium"), 3u),
        PaletteCommand("codex/permissions", "Permissions: Ask for approval", "/permissions", "permissions", Does.Pick(listOf(
            PickChoice("read-only", "Read Only", ""),
            PickChoice("default", "Ask for approval", ""),
            PickChoice("auto-review", "Approve for me", ""),
            PickChoice("full", "Full Access", ""),
        ), "default"), 4u),
        PaletteCommand("codex/plan", "Plan mode: Off", "/plan", "plan", Does.Pick(listOf(
            PickChoice("default", "Off", ""),
            PickChoice("plan", "On", ""),
        ), "default"), 5u),
        PaletteCommand("codex/compact", "Summarise", "/compact", "compact", Does.Run, 6u),
        PaletteCommand("codex/review", "Review changes", "/review", "review", Does.Run, 7u),
        PaletteCommand("codex/init", "Set up AGENTS.md", "/init", "file", Does.Run, 8u),
        PaletteCommand("codex/quit", "Quit", "/quit", "exit", Does.Run, 9u),
    )

    val codexRests = listOf(
        PaletteCommand("codex/new", "New conversation", "/new", "new", Does.Pick(listOf(
            PickChoice("start", "Start a new conversation", "Resume brings this one back."),
        ), null), 0u),
        PaletteCommand("codex/resume", "Resume", "/resume", "resume", Does.Pick(listOf(
            PickChoice("th-0", "Why do the uploads time out?", "3 h ago"),
        ), null), 1u),
        PaletteCommand("codex/model", "Model: GPT-6.3-Astra", "/model", "model", Does.Pick(listOf(
            PickChoice("gpt-6.3-astra", "GPT-6.3-Astra", "Our most capable and intuitive model."),
            PickChoice("gpt-6.2-sol", "GPT-6.2-Sol", "Fast, go-to model for coding and everyday work."),
        ), "gpt-6.3-astra"), 2u),
        PaletteCommand("codex/effort", "Effort: Medium", "/model", "effort", Does.Pick(listOf(
            PickChoice("low", "Low", "Fast responses with lighter reasoning"),
            PickChoice("medium", "Medium", "Balances speed and reasoning depth for everyday tasks"),
            PickChoice("high", "High", "Greater reasoning depth for complex problems"),
        ), "medium"), 3u),
        PaletteCommand("codex/permissions", "Permissions: Ask for approval", "/permissions", "permissions", Does.Pick(listOf(
            PickChoice("read-only", "Read Only", ""),
            PickChoice("default", "Ask for approval", ""),
            PickChoice("auto-review", "Approve for me", ""),
            PickChoice("full", "Full Access", ""),
        ), "default"), 4u),
        PaletteCommand("codex/plan", "Plan mode: Off", "/plan", "plan", Does.Pick(listOf(
            PickChoice("default", "Off", ""),
            PickChoice("plan", "On", ""),
        ), "default"), 5u),
        PaletteCommand("codex/compact", "Summarise", "/compact", "compact", Does.Pick(listOf(
            PickChoice("start", "Summarise the conversation", "Codex goes on with a summary only. You can still read everything here."),
        ), null), 6u),
        PaletteCommand("codex/review", "Review changes", "/review", "review", Does.Run, 7u),
        PaletteCommand("codex/init", "Set up AGENTS.md", "/init", "file", Does.Run, 8u),
        PaletteCommand("codex/quit", "Quit", "/quit", "exit", Does.Run, 9u),
    )

    val codexWorks = listOf(
        PaletteCommand("codex/stop", "Stop", "Esc", "stop", Does.Run, 0u),
        PaletteCommand("codex/model", "Model: GPT-6.3-Astra", "/model", "model", Does.Pick(listOf(
            PickChoice("gpt-6.3-astra", "GPT-6.3-Astra", "Our most capable and intuitive model."),
            PickChoice("gpt-6.2-sol", "GPT-6.2-Sol", "Fast, go-to model for coding and everyday work."),
        ), "gpt-6.3-astra"), 1u),
        PaletteCommand("codex/effort", "Effort: Medium", "/model", "effort", Does.Pick(listOf(
            PickChoice("low", "Low", "Fast responses with lighter reasoning"),
            PickChoice("medium", "Medium", "Balances speed and reasoning depth for everyday tasks"),
            PickChoice("high", "High", "Greater reasoning depth for complex problems"),
        ), "medium"), 2u),
        PaletteCommand("codex/permissions", "Permissions: Ask for approval", "/permissions", "permissions", Does.Pick(listOf(
            PickChoice("read-only", "Read Only", ""),
            PickChoice("default", "Ask for approval", ""),
            PickChoice("auto-review", "Approve for me", ""),
            PickChoice("full", "Full Access", ""),
        ), "default"), 3u),
        PaletteCommand("codex/plan", "Plan mode: Off", "/plan", "plan", Does.Pick(listOf(
            PickChoice("default", "Off", ""),
            PickChoice("plan", "On", ""),
        ), "default"), 4u),
        PaletteCommand("codex/quit", "Quit", "/quit", "exit", Does.Run, 5u),
    )

    val nanoOpen = listOf(
        PaletteCommand("nano/save", "Save", "^O", "save", Does.Run, 0u),
        PaletteCommand("nano/exit", "Exit", "^X", "exit", Does.Run, 1u),
        PaletteCommand("nano/find", "Find", "^W", "search", Does.Fill("Text to find"), 2u),
        PaletteCommand("nano/cut", "Cut line", "^K", "", Does.Run, 3u),
        PaletteCommand("nano/paste", "Paste", "^U", "paste", Does.Run, 4u),
        PaletteCommand("nano/page-up", "Page up", "^Y", "", Does.Run, 5u),
        PaletteCommand("nano/page-down", "Page down", "^V", "", Does.Run, 6u),
        PaletteCommand("nano/line", "Go to line", "^_", "", Does.Fill("Line number"), 7u),
        PaletteCommand("nano/justify", "Justify", "^J", "", Does.Run, 8u),
        PaletteCommand("nano/insert", "Read file", "^R", "", Does.Fill("File name"), 9u),
        PaletteCommand("nano/position", "Cursor position", "^C", "", Does.Run, 10u),
        PaletteCommand("nano/spell", "Check spelling", "^T", "", Does.Run, 11u),
        PaletteCommand("nano/help", "Help", "^G", "help", Does.Run, 12u),
        PaletteCommand("nano/up", "Up", "↑", "", Does.Run, 13u),
        PaletteCommand("nano/down", "Down", "↓", "", Does.Run, 14u),
        PaletteCommand("nano/left", "Left", "←", "", Does.Run, 15u),
        PaletteCommand("nano/right", "Right", "→", "", Does.Run, 16u),
        PaletteCommand("nano/word-left", "Word left", "^←", "", Does.Run, 17u),
        PaletteCommand("nano/word-right", "Word right", "^→", "", Does.Run, 18u),
    )

    val opencodeNew = listOf(
        PaletteCommand("opencode/resume", "Resume", "/sessions", "resume", Does.Pick(listOf(
            PickChoice("ses_1", "Fix the build", "just now"),
            PickChoice("ses_2", "Write the notes", "4 h ago"),
        ), null), 0u),
        PaletteCommand("opencode/model", "Model", "/models", "model", Does.Pick(listOf(
            PickChoice("opencode/crux-alpha", "Crux-Alpha Free", "opencode"),
            PickChoice("opencode/flint", "Flint 1.1 Free", "opencode"),
        ), null), 1u),
        PaletteCommand("opencode/agent", "Plan or build", "/agents", "plan", Does.Pick(listOf(
            PickChoice("build", "Build", ""),
            PickChoice("plan", "Plan", ""),
        ), null), 2u),
        PaletteCommand("opencode/command/init", "Set up AGENTS.md", "/init", "file", Does.Run, 3u),
        PaletteCommand("opencode/command/review", "Review changes", "/review", "review", Does.Run, 4u),
        PaletteCommand("opencode/command/goal", "Set a goal", "/goal", "run", Does.Fill("The goal, or pause, resume or clear"), 5u),
        PaletteCommand("opencode/command/automation", "Set an automation", "/automation", "run", Does.Fill("What to do and when, or list"), 6u),
        PaletteCommand("opencode/quit", "Quit", "/quit", "exit", Does.Run, 7u),
    )

    val opencodeRests = listOf(
        PaletteCommand("opencode/new", "New conversation", "/new", "new", Does.Pick(listOf(
            PickChoice("start", "Start a new conversation", "Resume brings this one back."),
        ), null), 0u),
        PaletteCommand("opencode/resume", "Resume", "/sessions", "resume", Does.Pick(listOf(
            PickChoice("ses_2", "Write the notes", "4 h ago"),
        ), null), 1u),
        PaletteCommand("opencode/model", "Model: Crux-Alpha Free", "/models", "model", Does.Pick(listOf(
            PickChoice("opencode/crux-alpha", "Crux-Alpha Free", "opencode"),
            PickChoice("opencode/flint", "Flint 1.1 Free", "opencode"),
        ), "opencode/crux-alpha"), 2u),
        PaletteCommand("opencode/agent", "Mode: Build", "/agents", "plan", Does.Pick(listOf(
            PickChoice("build", "Build", ""),
            PickChoice("plan", "Plan", ""),
        ), "build"), 3u),
        PaletteCommand("opencode/compact", "Summarise", "/compact", "compact", Does.Pick(listOf(
            PickChoice("start", "Summarise the conversation", "OpenCode goes on with a summary only. You can still read everything here."),
        ), null), 4u),
        PaletteCommand("opencode/command/init", "Set up AGENTS.md", "/init", "file", Does.Run, 5u),
        PaletteCommand("opencode/command/review", "Review changes", "/review", "review", Does.Run, 6u),
        PaletteCommand("opencode/command/goal", "Set a goal", "/goal", "run", Does.Fill("The goal, or pause, resume or clear"), 7u),
        PaletteCommand("opencode/command/automation", "Set an automation", "/automation", "run", Does.Fill("What to do and when, or list"), 8u),
        PaletteCommand("opencode/quit", "Quit", "/quit", "exit", Does.Run, 9u),
    )

    val opencodeWorks = listOf(
        PaletteCommand("opencode/stop", "Stop", "Esc", "stop", Does.Run, 0u),
        PaletteCommand("opencode/model", "Model: Crux-Alpha Free", "/models", "model", Does.Pick(listOf(
            PickChoice("opencode/crux-alpha", "Crux-Alpha Free", "opencode"),
            PickChoice("opencode/flint", "Flint 1.1 Free", "opencode"),
        ), "opencode/crux-alpha"), 1u),
        PaletteCommand("opencode/agent", "Mode: Build", "/agents", "plan", Does.Pick(listOf(
            PickChoice("build", "Build", ""),
            PickChoice("plan", "Plan", ""),
        ), "build"), 2u),
        PaletteCommand("opencode/quit", "Quit", "/quit", "exit", Does.Run, 3u),
    )
}
