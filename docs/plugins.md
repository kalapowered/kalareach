# Plugins

KalaReach learns about each program from a small file, which we call a plugin. It describes the name of the program, the buttons it wants on your phone and how it handles the text it receives. KalaReach's built-in plugins live in the [kalareach-plugins](https://github.com/kalapowered/kalareach-plugins) repository. Around every six hours KalaReach downloads a signed list of them, so new buttons can appear without a new version of KalaReach.

## Write your own

You can add your own plugin by creating a file in the plugins directory. Here's a plugin for GitUI that adds a Help button:

```toml
version = 1
name = 'GitUI'
commands = ['gitui']
quit = 'q'

[[button]]
id = 'help'
name = 'Help'
hint = 'h'
keys = 'h'
icon = 'help'
```

Once you save this in `~/.kalareach/plugins/gitui.toml`, the button will be shown within a minute, including in existing sessions. The plugin id is the file name and must be lowercase letters, numbers and hyphens. For the commands it names, your file takes precedence over the KalaReach plugin, so you can experiment locally before submitting. You cannot add buttons to Claude Code, Codex, OpenCode or nano, because KalaReach makes those itself. If your file cannot be parsed, KalaReach will ignore it and use its plugin instead, and `kr plugins check ~/.kalareach/plugins` will report the error.

Plugins are plain text files. They don't execute any code, but they can send key presses to your terminal, so check the contents of any plugin you get from someone else.

## What a file says

| Line | What it does | If left out |
|---|---|---|
| `version` | The version of this format, `1` | needed |
| `name` | The name on the buttons | needed |
| `commands` | The names that the program runs under | needed |
| `icon` | The picture on its Start button | `start` |
| `agent` | A coding agent, listed first | `false` |
| `stays` | `false` for a program that only runs commands, such as `docker` | `true` |
| `start` | What Start types. `{command}` is the program | `{command}` |
| `ask`, `pick` | Start asks for a line, or offers choices, which go where `{value}` is | neither |
| `submit` | `line` types your message and presses Enter, `text` types it without Enter | `line` |
| `cursor` | A tap moves the cursor | `true` |
| `quit` | The keys that leave the program | `<ctrl+d>` |
| `order` | Where its button stands, lower first | `100` |
| `[[button]]` | One button: `id`, `name` and `keys`, and if wanted `hint`, `icon`, `ask` or `pick` | |

When a button is pinned on the phone, the button's id is remembered, so it is important not to change the id of a button that is in use.

## Keys

Text in angle brackets represents named keys, and other text is sent verbatim. Use `<<` and `{{` for literal `<` and `{`. `{value}` indicates text that the user enters in response to a prompt or menu. This will always be entered as text, and will not be interpreted as key presses.

The named keys are `<enter>`, `<esc>`, `<tab>`, `<space>`, `<backspace>`, `<up>`, `<down>`, `<left>`, `<right>`, `<home>`, `<end>`, `<pageup>`, `<pagedown>`, `<insert>`, `<delete>`, `<f1>` to `<f12>`, and combinations such as `<ctrl+o>`, `<alt+f>` and `<shift+tab>`.

`<pause>` waits a moment before the rest. tmux, for one, takes keys that arrive all at once for pasted text, so two of its commands in one button need it: `<ctrl+b>o<pause><ctrl+b>z`.

The apps draw these pictures: `model`, `compact`, `clear`, `review`, `resume`, `new`, `save`, `exit`, `search`, `help`, `plan`, `run`, `folder`, `file`, `copy`, `paste`, `undo` and `start`. Any other name shows none.

## Send it in

If you'd like your plugin to be included for everyone, submit a pull request to [kalareach-plugins](https://github.com/kalapowered/kalareach-plugins). You can validate your plugins with `kr plugins check <folder>`, which works in the same way as our validation. Plugins are licensed under the Apache-2.0 licence.
