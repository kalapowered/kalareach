# How KalaReach works

One page. If the code and this page disagree, fix one of them.

## The parts

**`kr`** is one Rust program on each machine. It runs in four roles:

- **The command** a person types: `kr`, `kr status`, `kr pair`, `kr remove`, `kr close`, `kr update`, `kr uninstall`.
- **A holder** for every session. It owns the terminal (PTY or ConPTY) with the person's shell in it, keeps the last megabytes of raw output, and passes bytes. It knows nothing about agents, keys or the network. It uses threads, no async runtime, and a short list of messages that only ever gets additions, because a holder from an old version must work with every later `kr`. It also keeps a few blobs for the main process (its "stash"), so session state lives and dies with the session and never touches the disk.
- **A window**: `kr` in a terminal at the desk. It talks to the holder directly over a local socket, so typing never waits for anything else, and it works while the main process is down.
- **The main process**, one per user, started by launchd, systemd or a Windows logon task. It has the network, the paired phones, the agents, pushes and updates. It can be killed or replaced at any time: it finds the holders again and reads its state back from their stashes.

**The apps** are native (SwiftUI, Compose) over one Rust core, `kr-core`, through UniFFI. The core has the connection, the keys and the session data. The apps have the screens, the notifications and an existing terminal view.

**Our server** has three small jobs and stores as little as it can: it introduces a phone to a machine during pairing, it forwards sealed pushes to Apple and Google, and it serves signed updates. The relay is a separate server that runs a released `iroh-relay`.

## Sessions

Setup adds a few lines to the top of the shell's own start file (`.zshrc`, `.bashrc`, a file in fish's `conf.d`, the PowerShell profile). They act only in an interactive terminal that isn't already a session, isn't an editor's built-in terminal and isn't a script. They ask `kr` for a session with a two second limit. If `kr` is missing, broken or stuck, the start file carries on and the person has their normal prompt. The login shell is never changed and nothing uses `exec`.

The window starts the holder itself, so the session inherits the terminal's environment, folder and macOS permissions. Sessions started from a phone are started by the main process, as a login shell in the chosen folder, with or without a window on the machine's screen. Closing a session from anywhere ends the programs in it and closes its window. Closing the window detaches: if only an idle shell is left and no phone is looking at it, the main process ends the session, otherwise it carries on.

Output has absolute byte offsets. Everything that attaches says the offset it has and gets the rest, or a snapshot of the screen and scrollback (as escape sequences) plus everything after it. The main process makes the snapshots with a terminal emulator that follows each session, and leaves the latest in the stash, so a window can attach without it. Input has a sequence number per client and the holder ignores a number it has seen, so nothing typed runs twice after a reconnect. The terminal takes the size of whichever screen was typed on last. Typing in Conversation doesn't change it. One attached window answers the queries that programs send to the terminal; if there is none, the main process does.

After a reboot the main process starts the sessions that were open again, in the folders they were in.

## Conversation

The phone gets a list of items per session (said, wrote, ran, edited, file, link, plan, asked, note), each with an id and a revision. It says the last revision it has and gets what changed. Who makes the items depends on the program in front:

- **A shell**: from marks (OSC 133 and OSC 7) that our shell lines print around each command. Prompts are never read, so a clock in a prompt adds nothing.
- **An agent**: from its own hooks, API or transcript, never from the screen. A permission is answered through the hook or API that asked, never with typed keys. Each agent is one Rust module. `kr` adds its hooks and one instruction when the agent starts inside a session, through the agent's own launch options, and never edits the person's config. If the main process is down, the hook gives up at once and the agent shows its normal prompt.
- **Any other full-screen program** (nano, vim, htop): a live copy of the text on screen with its cursor.

The command palette is a list that the machine sends for the program in front. The app orders it by use and keeps the pins.

## Pairing and trust

Every machine and every phone has an Ed25519 key, which is its iroh identity. A machine accepts a connection only from the keys in its list of phones. Being paired means full control of that user's terminals, and nothing else gives it: not our server, not the relay, not an account.

`kr pair` shows a code of eight base58 characters, as text and as a QR code of `https://reach.kala.to/p#<code>`. The first three characters are a public label: the machine leaves its public key and relay name on our server under it. The other five are secret and go to nobody. The phone looks up the label, connects to that key, and both sides run SPAKE2 with the whole code as the password and both public keys in the transcript, then confirm. So our server, or anybody who guesses labels, gets one try in 656 million per attempt, and three failed attempts kill the code. A code works once and for five minutes. The machine then prints the phone's name.

Removing a phone deletes its key and closes its connections at once. Removing a machine on the phone tells the machine to forget the phone and takes back its push pass.

Signing in (later) only makes machines and phones show up for each other. A new phone gets into a machine when a phone that machine already trusts vouches for its key, after the person has compared a short number on both screens.

## The connection

iroh 1.x, one stable relay name built in, no public relays, no published addresses, no discovery. A phone reaches a machine by key and relay name, and iroh moves to a direct path when it can. Everything is encrypted end to end, so the relay sees keys, addresses and sizes.

One connection per machine, with one stream per purpose: control (JSON messages), a terminal (raw bytes), an upload, a download, a forwarded port. `crates/kr-wire` has the types. Fields are only added, unknown ones are ignored, and a new `kr` works with the app from the release before. Every action from the app has its own key, so a retry after a dropped connection is done once.

A phone that opens `localhost:5173` from a session gets a listener on the phone that carries each connection to that port on the machine.

## Asking and pushing

A permission or a question is an *ask* with its own id. It is open until somebody answers it, the agent goes on, or the program ends. The first answer wins and everybody else is told. Answers name the ask, so an old notification can't answer a new one.

A phone registers its push token with our server and gives each machine a pass that can only push to that phone. The phone can take a pass back. The machine seals the text with a key that only it and the phone have, and the phone opens it in its notification extension. Allow asks for Face ID, Deny doesn't. The answer goes straight to the machine over iroh, and if the machine doesn't confirm it, the phone says so. While somebody types in that session at the desk, the push waits a few seconds first.

## Updates

`kr` looks for an update when it starts and every few hours. It takes one only if a manifest is signed by our release key, whose public half is built in and whose private half is never on a server, and only if it is newer. The new version is put beside the old one, checked, and swapped in, and the main process restarts. If the new one doesn't report healthy, the old one comes back. Holders and windows keep running the version they started with.

## On disk

`~/.kalareach` (user only): `bin/kr`, `versions/`, the machine's key, the list of phones, a few settings, the list of open sessions with their folders, sockets, a short log. No terminal content.

## Licences

`crates/kr`, `crates/kr-core` and the apps are GPL-3.0-or-later with the plugin exception. `crates/kr-wire` is Apache-2.0 and depends on nothing of ours. The name and logo live in `brand/` only.
