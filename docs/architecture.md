# How KalaReach works

If there is a conflict between this and the code, change the code or the docs.

## The parts

**`kr`** is a single Rust binary on every computer. It acts as:

- **A CLI tool**: `kr`, `kr status`, `kr pair`, `kr remove`, `kr close`, `kr open`, `kr update`, `kr uninstall`, `kr stop`, `kr start`.
- **A session holder**, one for every session (`crates/kr-hold`). It holds the terminal that contains the user's shell, stores recent raw output (a few megabytes), and relays data. It is not aware of agents, keys or the internet. It cannot be updated in-place, and is therefore a separate crate that uses threads, `std` and `libc`, and has a small and append-only set of commands. It stores some data for the main process ("stash"), such that KalaReach's knowledge of the session exists only as long as the session. The stash is never written to disk. It is small (16 MB), so of a conversation that doesn't fit the long outputs and diffs of older items are left out first, then the oldest items, and the conversation says at the top that they are gone.
- **A window**, a session in a terminal on the desktop. The window communicates with the session holder directly via a local socket, so input is never delayed and it works even if the main process is not running.
- **A main process** for each user. The main process handles the internet, paired phones, agents, pushes and updates. It may be stopped or updated at any moment; it will rediscover session holders and resume based on their stashes. So it may end, but it must not hang: a thread of its own asks it what a window asks, and when no answer comes for about half a minute, it writes down what hangs and starts anew. `kr stop` switches it off until `kr start`, also over restarts of the computer and updates: every `kr main` looks for a mark and leaves, and no new window starts a session. Sessions that run go on in their holders.

**Apps** that are native (SwiftUI, Compose) on top of a shared Rust core, `crates/kr-core`. The core manages the connection, keys and state. The apps manage UI, notifications and an existing terminal view.

**Our server** performs a few limited functions and retains minimal data: helping a phone and computer find each other for pairing, forwarding encrypted pushes via Apple and Google, and providing signed updates. Our server can see what phone a push is being sent to, from what computer and at what time, and Apple or Google can see that the phone received a push. They cannot see its contents. If you have signed in, our server stores your account, which contains the information listed in [accounts.md](accounts.md#what-our-server-keeps). If a new phone or computer signs in, our server sends a notice to the other phones in the account. This notice to the other phones is not encrypted end to end. The notice only states that a phone or computer has joined; it does not include a name. We use a separate server running a release of `iroh-relay` as the relay.

Local sockets are Unix sockets in a user-readable-only directory, or on Windows user-readable-only named pipes. We don't use TCP because it could be accessed by all users or webpages open on the computer. The exception is OpenCode, which is accessed only via TCP. The server for `kr opencode` runs on 127.0.0.1 with a random password, the terminal screen and KalaReach reach it through an address of `kr`'s own on 127.0.0.1, and `kr` does not use a server that answers a request without the password. Note that admins on a computer can access anything on the computer, including KalaReach, and on Windows so can the SYSTEM account.

## Starting a session

Installation modifies the actual startup file used by the user's shell by adding a few lines. These lines start a session only in an interactive shell that is not already a session, not inside an IDE and not a script.

1. These lines query `kr` for a session. The shell enforces a maximum delay of two seconds for this query (ten just after the computer starts), since a hung process cannot enforce its own timeout. If there is no response, the user will get a regular prompt, and the remainder of the startup file will execute as usual.
2. `kr` will spawn the session holder and return its identifier. The window then opens on that session.
3. The terminal in the window will exit when the session finishes. In case the session terminates with an error shortly after starting, the user will see their normal shell prompt and an error message.

The window starts a session that someone at the computer starts in it, giving its processes on macOS the file access permissions of the terminal app. The main process starts a session a phone asks for, window or not. For a session with a window, the main process runs `kr` in a terminal app, and that `kr` reports back what it would have started the session with: its environment, shell, dimensions and terminal settings. Then it displays the session.

Because iTerm2 checks with the user on screen before executing a file, Terminal, iTerm2, and Warp are not given an executable on macOS. Instead, they are told to open a directory named for the session, and statements in the shell's initialization script invoke `kr` for the session based on the current directory.

So that a phone soon gets its answer, on macOS the program waits three seconds for a report from a window, and ten seconds elsewhere. After this time, the program initiates the session anyway, and a window arriving later displays it. If it still has none eight seconds later, it attempts again on macOS, running an executable via Terminal. If it still hasn't received a report from a window, it reports this to the user in the conversation.

A session a phone asked for takes its id from the phone's request, so a repeated request creates only one session.

So on macOS the processes of every session a phone asked for belong to `kr`, and nobody has to be at the computer to answer a permission question about the terminal app. Shortly after a phone is paired, macOS asks for access to the folders of the user, and Conversation says when a command is waiting for that permission or was denied it.

Holders are independent of their creators. They run in a separate process session, and on Linux with lingering enabled in a systemd scope of their own, so stopping the main process leaves them running. Where systemd is not available, the main process is launched by `kr`.

## In a session

Program output is recorded in a ring buffer by the holder, with an offset for every byte. Readers track their own position in the buffer and are informed of the current start of the buffer if they fall out. The program is never held back for a phone. It is for a desktop window that is more than 1 MB behind, like in a terminal, which prevents dropping lines there, but no longer once that window's terminal does not read for two seconds. Sizes are sent on the same stream so all readers can tell what they apply to.

- **Reconnecting**: a reader provides its current offset and receives any missing data. If the data is no longer available, the reader is sent a snapshot (rendering escape sequences for the screen and scrollback) and any subsequent output; a desktop window that falls behind continues with what is left, and redraws only for a full-screen program. Snapshots are generated by the main process using a terminal emulator that tracks all sessions. Queries to the terminal are not re-sent for historical output. Phones additionally report how much they have rendered, and are sent a new snapshot if they are too far behind.
- **Input**: each screen has its own id, and input is sequenced per screen. The holder tracks the latest sequence number per screen so that retransmission after connection loss does not result in duplicate input.
- **Typing for a program**: what the main process types for a program in front, such as a message or a key press from a phone, names that program. The holder types it only while that program is the one that reads the terminal, and once it isn't, throws away whatever it had not read, so that a shell behind it doesn't run it. Where the session's own shell started the program, that shell is held still from the first byte until then, so it can't read first (not on Windows); a shell in between is left alone, and there the holder flushes the moment the program ends. It can't do any of this where another terminal is in between, as with `ssh` or `tmux`, which read at once, and it can't see half a line in a program that reads whole lines. Ctrl+C and its like are typed at once.
- **Passwords**: when the program in front hides what is typed after a prompt, the phone shows a password field. Its words reach only that program, while it still hides them, and are kept nowhere. Not on Windows.
- **Questions**: when a command stops behind a question (`[Y/n]`, `Name:`, a list to move in), the phone gets a card with that piece of the screen, a button for each answer the question names, and one that stops the command. It is one rule read from the screen, for every program, so it can miss a question or take a line for one; a line that only ends in ":" has to stand for five seconds. A line that asks for a password, a token or another secret gets no card. What a button types goes to the program only while it has printed nothing more than the phone was shown, and an answer goes in once. On Windows only questions in a line are seen.
- **Screen size**: the terminal uses the size from the most recently typed-on screen. This is unaffected by viewers or by Conversation, except that if a phone opens Terminal for a session that has no desktop window or other phone viewers, it immediately sets the size and updates it when rotating or opening the keyboard. A screen that gets the size back is redrawn from a snapshot.
- **Terminal queries**: if there is a desktop window, the desktop terminal responds to terminal queries from programs. If not, the main process does.
- **Closing**: a session can be closed from any client, which terminates the programs in the session and closes the desktop window. If a desktop window alone is closed, the session closes after 30 seconds if only the shell runs in it, no command is running and nothing waits to be seen; otherwise (including if there are background jobs) it is left running. A window opened over SSH says in one line which other sessions are running something, so that after a dropped or hung connection nobody starts it a second time.
- **Staying awake**: on mains power, a computer with a paired phone doesn't go to sleep by itself, so the phone can always reach it. On battery it sleeps as usual, unless the user changes that in the app.
- **Reboot**: when the user logs in after a reboot, any sessions that were open are restarted, as new sessions, in their directories. If a desktop window is opened in the same directory, it takes the place, and the number, of a session there that had a window and has not been used. A session that never had a window is not replaced. A restored session that stays unused through several restarts is dropped.

## Conversation

The phone displays a per-session feed of items (said, wrote, thought, ran, edited, file, link, plan, todo, asked, note), where updates are sequenced per conversation, and the phone reports its latest sequence number and receives updates. Items are generated depending on the foreground program:

- **Shell**: based on markers printed by our shell lines around commands. Items are only begun when commands are begun. Prompts are not parsed, so clocks in prompts have no effect.
- **Agent**: based mainly on the agent's own hooks, API or transcript; the screen fills the gaps, such as dialogs. There is a Rust module per agent. When an agent is run in a session, `kr` connects through its hooks or its server, and adds a single instruction, using the agent's own launch configuration, and does not modify the user's configuration.
  When `codex` is run in a session, this runs `kr codex`, which runs its own app server and proxies the Codex UI. The main process connects using a local socket. If this is not possible, it runs regular Codex.
- **Other apps** (nano, vim, an SSH session): a live copy of the visible text and the cursor.

The host provides the command palette for the program in front, which the app sorts by frequency, with pinned commands kept in place. Whatever the phone sends names the program it is for; if that program is no longer running the host rejects it, preventing a Claude Code prompt being interpreted by the surrounding shell.

## Asks and pushes

A permission or a question is an *ask* with a random id, owned by the requesting process (the agent's hook or API), which waits for a response; the main process just relays it. The hook can reconnect with the same ask if the main process restarts. If the main process is not available when the ask is created, the hook exits immediately and the agent displays its normal prompt. The first response is used and everyone else is notified; the phone is only notified that the response was accepted once the agent has processed it. Responses refer to the ask's id, so an outdated notification cannot respond to a newer ask.

The phone registers its push token with our server and provisions each host with a token that can only send pushes to that phone, and can be revoked by the phone. Notifications and their actions (content, host, session, ask, options) are encrypted by the host using a shared secret with the phone. The phone extension decrypts notifications and only uses decrypted content to construct actions. All responses except Deny require Face ID or the phone to be unlocked. There is no app lock, so anyone with an unlocked phone can respond and enter text. Face ID can be required to open any app on iOS. Responses are sent directly to the host via iroh and the phone reports if the host does not acknowledge them. If there was keyboard input in the session's desktop window within the last 30 seconds, the push is delayed by 10 seconds.

## Pairing and trust

All hosts and phones have an Ed25519 key used as their iroh identity. Hosts only communicate using the main protocol with keys on their list of phones. A host opens no connection for phones at all until a phone is paired, `kr pair` is used or it is signed in to an account. A paired phone has complete control over the user's terminals. Our server, the relay or an account alone cannot give that control.

`kr pair` displays an eight character base58 pairing code, both as text and as a QR code that is not a web link, preventing the code from being sent to a web page. The QR code should be scanned using the app, since another app on the phone could handle `kalareach:` links and receive a code scanned by the phone's camera. The first three characters are a public identifier: the host publishes its public key to our server using it. The remaining five characters are not shared with anyone. The phone uses the identifier to retrieve the host key and establish a connection using a separate pairing-only protocol. Both parties perform SPAKE2 using the entire code as the password, with the protocol name, identifier, both keys and both roles in the transcript, and then both confirm, the phone first.

Pairing codes are valid for five minutes, can be used once and support three sequential attempts, each counted when it starts. This gives our server or a guesser three attempts out of 656 million. `kr pair` automatically displays the next code after one expires, with a 10 second delay if failed attempts used it up, and exits after three codes used up that way. Each attempt communicates a proof to only one host, so each attempt is one guess. `kr pair` exits once a phone is paired and displays instructions to remove it. The code continues to be monitored until it would have expired: a phone that presents it and knows all of it is told that it was used, paired phones are notified and `kr status` reports it for a day. New pairings have a random id which is persisted by both parties when the code is consumed, and removing references the id, so an outdated removal cannot revert a newer pairing. Existing paired phones are notified about the new pairing.

Removing a phone immediately disconnects it. A removed phone that was away is still told when it next connects: the computer goes on listening for it for up to seven days, and gives it nothing but that refusal. Removing a computer on the phone instructs it to remove the phone and revokes its push token.

Signing in with the same email address on a computer and a phone can introduce them to each other, but gives nobody control: a human still verifies a short number on two screens to authorize it. A trusted phone can sign to admit a new phone, with each computer independently verifying that signature. Our server passes that signature on and cannot make one. A phone removed on another phone is cut off by each signed-in computer. Any phone on the account can do that, because removing only takes access away. Details in [accounts.md](accounts.md).

## The connection

We use iroh 1.x with two relay names of our own built in, but no public relays or advertised addresses or discovery. A computer is on the first relay and moves to the second only while the first does not answer, so that an app that knows one name still finds it; a phone tries both. A computer on the second relay asks for the first every 10 seconds and goes back as soon as it answers, without cutting a connection; until then a phone with the release before, which knows only the first, shows the computer as away unless the two are connected directly. Phones can contact computers using their key and the relay names, with iroh upgrading to direct connections where possible. All traffic is end-to-end encrypted, including from the relay (although it can see keys, addresses and sizes). macOS asks the person before a program may use the local network and, until the answer is yes, drops what the program sends there, so a connection that takes a direct path goes silent. A Mac therefore listens through the relay only until a phone is paired and that permission is given.

Each computer has a single connection to the phone, with a stream for each type of traffic: control (JSON messages), a terminal, an upload, a download, a forwarded port. Types live in `crates/kr-wire`. Messages only gain fields; unrecognized fields are ignored. A new `kr` can talk to both the store version of the app and the previous one, regardless of how many versions of `kr` have been released in the meantime.

A `localhost:5173` link inside a session is opened in the app, which listens on the phone for that port and proxies connections to the computer.

## Plugins

A `kr` plugin file describes a program to `kr`: the names that it can be called, how to invoke it, its buttons, and the treatment of text input to it. These files are all stored in the plugins repository. `kr` contains a copy (`crates/kr/plugins`), and continuous integration verifies that the copy matches the plugins repository at the specified revision. Between releases, `kr update` downloads a release-key-signed list of plugin files, and only uses it if it is more recent than the version in `kr`. User-supplied plugin files in `~/.kalareach/plugins` take precedence. These files are data, they are never executed, and files that fail to parse are ignored.

## Updates

The main process checks for an update on startup and periodically every few hours. If the main process cannot launch, a fresh window checks for an update. Updates are only accepted if their manifest is signed by one of two release keys (the latter being an offline backup) and are more recent. Public keys are compiled in; private keys never touch a server.

When initially installing, there is no key to verify against, so we rely on our website: both the script that is executed and the list that the binary is verified against are fetched from our website. All subsequent updates require a release key. Whether a computer receives test releases is set when it is installed and changed with `kr update`. One that got them only because there was no stable release yet moves to the stable releases by itself once a signed stable list has a program for it; one whose user asked for test releases stays on them. A list that is missing or can't be trusted changes nothing.

When updating, the new version is installed to a separate directory. The previous version verifies its hash and allows it to perform some sanity checks (a scratch holder and shell, then the main process, then a window) before `bin/kr` points to it. The main process moves to it at once, unless a code for a phone or for signing in is waiting to be used: then it waits for that, for ten minutes at most. If the new main process fails three times in a row, or is not healthy within a minute, we roll back and don't try that version again. In the meantime, no on-disk state is modified incompatibly and removed phones remain removed. Holders and windows continue running the version they were launched with, which is retained on disk until they exit.

## On disk

`~/.kalareach` (only for the user): `bin/kr`, `versions/`, the computer's key, registered phones, some configuration, active sessions and their directories, sockets, a limited log. No terminal content. On Windows the program (`bin\kr.exe` and `versions\`) is in `%LOCALAPPDATA%\Programs\KalaReach`, where the programs of one person go, and Settings > Apps lists it.

## Licences

`crates/kr`, `crates/kr-hold`, `crates/kr-net`, `crates/kr-core`, apps: GPL-3.0-or-later with the plugin exception. `crates/kr-wire`: Apache-2.0, which depends on none of our other crates. The logo and the trademark rules are in `brand/`.
