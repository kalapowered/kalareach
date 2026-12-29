# How KalaReach works

If the code and this page disagree, fix one of them.

## The parts

**`kr`** is one Rust program on each machine. It runs in four roles:

- **The command** a person types: `kr`, `kr status`, `kr pair`, `kr remove`, `kr close`, `kr open`, `kr update`, `kr uninstall`.
- **A holder** for every session (`crates/kr-hold`). It owns the terminal with the person's shell in it, keeps the last megabytes of raw output, and passes bytes. It knows nothing about agents, keys or the network. It can never be updated while it runs, so it has its own crate with threads, `std` and `libc`, and a short list of messages that only ever gets additions. It also keeps a few blobs for the main process (its "stash"), so what KalaReach knows about a session lives and dies with the session and never touches the disk.
- **A window**: a session shown in a terminal at the desk. It talks to the holder directly over a local socket, so typing never waits for anything else, and it works while the main process is down.
- **The main process**, one per user. It has the network, the paired phones, the agents, pushes and updates. It can be killed or replaced at any time: it finds the holders again and goes on from their stashes.

**The apps** are native (SwiftUI, Compose) over one Rust core, `crates/kr-core`. The core has the connection, the keys and the state. The apps have the screens, the notifications and an existing terminal view.

**Our server** has three small jobs and stores as little as it can: it introduces a phone to a machine during pairing, it passes sealed pushes on to Apple and Google, and it serves signed updates. The relay is a separate server that runs a released `iroh-relay`.

Local sockets are Unix sockets in a folder that only this user can open, and on Windows named pipes that only this user can open. Never TCP, because every user and every web page on the machine could reach it.

## Starting a session

Setup adds a few lines to the start file that the person's shell really reads. They act only in an interactive terminal that isn't a session yet, isn't an editor's built-in terminal and isn't a script.

1. The lines ask `kr` for a session. The shell itself waits at most two seconds for the answer, because a stuck program can't time itself. No answer means a normal prompt, and the rest of the start file runs as always.
2. `kr` starts the holder and gives its name back. Then the window opens on it.
3. When the session ends, the window's terminal closes too. If the session failed right after its start, the person gets their normal prompt and one line that says why.

A session with a window always starts from that window, also when a phone asked for it: the main process opens a terminal window that runs `kr`. So its programs get the terminal app's environment and, on macOS, its permission to open files. Only a session without a window is started by the main process, as the person's own shell in the chosen folder. Both ways give the holder the same start record: environment, folder, shell and size. A request from a phone has an id, the session's name is made from it, and so a request that is sent twice starts one session.

On a Mac, what a session without a window opens counts as `kr`'s. So macOS asks about the person's folders right after a phone is paired, and Conversation says when a command waits for an answer or was refused.

Holders don't belong to whoever started them. On macOS they have their own process session. On Linux they have their own systemd scope, the main process's unit never kills more than itself, and setup turns lingering on. Where there is no systemd, `kr` starts the main process itself.

## In a session

Everything the program prints goes into the holder's ring, and every byte has an offset. Each reader has its own place in the ring, and one that falls out of it is told where the ring starts now. A phone is never waited for. A window at the desk is, as a terminal would be: the program is held back while the window is more than 1 MB behind, so no line is lost there, and a window whose terminal takes nothing for two seconds no longer holds anybody back. The size is part of the same stream, so everybody knows which bytes belong to which size.

- **Coming back**: whoever attaches says the offset it has and gets the rest. If that is gone, it gets a snapshot (escape sequences that draw the scrollback and the screen) and what came after it. The main process makes snapshots with a terminal emulator that follows every session. Old output never makes a terminal answer a query again. A phone also says how far it has drawn, and one that falls far behind gets a fresh snapshot instead of everything in between.
- **Typing**: every screen has an id of its own and numbers its input. The holder remembers the last number of each, so input that is sent again after a lost connection is typed once.
- **Size**: the terminal takes the size of the screen that was typed on last. Looking doesn't change it, and neither does Conversation, with one exception: a phone that opens Terminal while no window at the desk and no other phone shows the session gives it its size at once, and again when it turns or its keyboard opens. Nobody else sees the session change, and the phone doesn't get a session that is cut off at the side. A screen that gets the size back draws itself again from a snapshot.
- **Queries**: when a window is there, its terminal answers what programs ask the terminal. When there is none, the main process does.
- **Closing**: closing a session from anywhere ends its programs and closes its window. Closing only the window ends the session if the shell is alone in it. If anything else still runs there, background jobs included, it goes on.
- **After a reboot**, the sessions that were open start again in their folders, as new ones, once the person has logged in. A window that opens in the same folder replaces one that nobody has used yet.

## Conversation

The phone follows a list of items per session (said, wrote, ran, edited, file, link, plan, asked, note). Every change gets the next number of that conversation, so a phone says the last number it has and gets what changed. Who makes the items depends on the program in front:

- **A shell**: from the marks that our shell lines print around each command. An item starts only when a command starts. Prompts are never read, so a clock in a prompt adds nothing.
- **An agent**: from its own hooks, API or transcript, never from the screen. Each agent is one Rust module. `kr` adds its hooks and one instruction when the agent starts inside a session, through the agent's own launch options, and never edits the person's settings.
  `codex` in a session is `kr codex`, which runs a private app server and stands between it and the Codex screen. The main process joins over a local socket. If that can't start, plain Codex runs.
- **Anything else** (nano, vim, a remote shell): a live copy of the text on screen with its cursor.

The machine sends the palette for the program in front, and the app orders it by use and keeps the pins. What a phone sends names the program that it was meant for. If that program has ended, the machine refuses, so a sentence for Claude Code can never run as a command in the shell behind it.

## Asks and pushes

A permission or a question is an *ask* with a random id. The process that asks (the agent's hook, or its API) owns it and waits, and the main process only carries it. If the main process restarts, the hook connects again with the same ask. If the main process isn't there when the ask starts, the hook gives up at once and the agent shows its normal prompt. The first answer wins, everybody else is told, and the phone hears "done" only after the agent has taken the answer. An answer names its ask, so an old notification can't answer a new one.

A phone registers its push token with our server and gives each machine a pass that can push to that phone only. The phone can take it back. The machine seals everything that a notification says and does (text, machine, session, ask, choices) with a key that only it and the phone have. The phone's extension opens it and builds the buttons from that and nothing else. Every answer but Deny needs Face ID or an unlocked phone. The answer goes straight to the machine over iroh, and if the machine doesn't confirm it, the phone says so. If somebody typed in that session's window in the last half minute, the push waits ten seconds first.

## Pairing and trust

Every machine and every phone has an Ed25519 key, which is its iroh identity. A machine speaks the main protocol only with the keys in its list of phones. Until a phone is paired or `kr pair` runs, it opens no connection for phones at all. Being paired means full control of that user's terminals, and nothing else gives it: not our server, not the relay, not an account.

`kr pair` shows a code of eight base58 characters, as text and as a QR code that only our app understands, so the code never reaches a web page. The first three characters are a public label: the machine leaves its public key on our server under it. The other five go to nobody. The phone looks the label up, connects to that key with a separate protocol that can do nothing but pair, and both sides run SPAKE2 with the whole code as the password. The protocol's name, the label, both keys and both roles are in the transcript, and both sides confirm, the phone first.

A code lives five minutes, allows three tries, one at a time and counted when they start, and works once. So our server, or anybody who guesses, has three chances in 656 million. When a code dies, `kr pair` shows the next one by itself, after ten seconds if wrong tries used it up, and after three codes used up that way it stops. The phone sends its proof to one machine for each attempt, so one attempt is one guess. `kr pair` ends as soon as a phone is paired and says how to remove it. The code stays watched until it would have expired: a phone that brings it and knows it is told that it was used, the paired phones get a notification, and `kr status` says so for a day. A new pairing has a random id, both sides store it in the same step that uses the code up, and removing names the id, so an old removal can't undo a new pairing. The phones that were already paired get a notification about the new one.

Removing a phone closes its connections at once. Removing a machine on the phone tells the machine to forget the phone and takes back its push pass.

Signing in (later) only makes machines and phones show up for each other. Trust still needs the person: both screens show the same short number, and they confirm it on both.

## The connection

iroh 1.x with one relay name of ours built in, no public relays, no published addresses, no discovery. A phone reaches a machine by key and relay name, and iroh moves to a direct path when it can. Everything is encrypted end to end, so the relay sees keys, addresses and sizes.

One connection per machine, one stream per purpose: control (JSON messages), a terminal, an upload, a download, a forwarded port. `crates/kr-wire` has the types. Fields are only added, and unknown ones are ignored. A new `kr` works with the app that is in the stores and the one before it, however many updates of `kr` came in between.

A link to `localhost:5173` in a session opens inside the app, which listens on that port on the phone and carries each connection to the machine.

## Updates

The main process looks for an update as the first thing it does and every few hours. If it can't start, a new window looks. An update is taken only if its manifest is signed by one of two release keys (the second is a spare that stays offline) and it is newer. The public halves are built in, the private halves are never on a server.

A first install has no key to check with: it trusts our website. The script it runs comes from there, and it checks the program only against a list from the same place. Every update after that needs a release key. Whether a machine also gets test versions is set when it is installed, and only `kr update` changes that.

The new version goes into its own folder beside the old one. The old version checks its hash and lets it test itself: a holder, a window and a shell in a scratch terminal, then a main process. Only then does `bin/kr` point to it. If the new main process fails three times in a row, the old version comes back and the new one isn't tried again. During that time nothing on disk changes in a way that the old version can't read, and a removed phone stays removed. Holders and windows keep running the version they started with, and that version stays on disk as long as they do.

## On disk

`~/.kalareach` (user only): `bin/kr`, `versions/`, the machine's key, the list of phones, a few settings, the list of open sessions with their folders, sockets, a short log. No terminal content.

## Licences

`crates/kr`, `crates/kr-hold`, `crates/kr-net`, `crates/kr-core` and the apps are GPL-3.0-or-later with the plugin exception. `crates/kr-wire` is Apache-2.0 and depends on nothing of ours. The name and logo live in `brand/` only.
