# KalaReach

KalaReach allows you to keep terminal sessions running on your computer and interact with them from your phone. To use KalaReach, download and install the app on your iOS and/or Android phone(s), then pair your phone with your computer. Once paired, your phone will communicate directly with your computer when they're on the same network, and via a relay server when they're not. To use the relay, you'll need to sign your computer in to a KalaReach account. When Claude Code or Codex waits for you in one of the sessions, KalaReach will send a notification to your phone. This software is open source, licensed under the BSD 3-Clause License.

## What works today

This is a tester build. The table says what each part does now, and where it stops.

| Part | What works | Where it stops |
| --- | --- | --- |
| Install | One command installs KalaReach, and `kr setup` does the rest | macOS 14 or later, or Linux with glibc 2.35 or later |
| Start | KalaReach starts when you sign in, or on Linux at boot, if you choose that in setup | On a Mac it serves only while someone is signed in. A restart of the computer ends every session |
| Phone | The iOS and Android applications pair with `kr pair` and list the sessions on your computer | |
| Sessions | `kr` typed alone in a terminal makes a session and attaches the terminal to it | |
| Agents | The phone gets a notification when Claude Code finishes a turn, and when Codex asks for approval after you trust its hooks | Claude Code asks for no permission in its default mode, so there is no notification for one |
| Answers | You answer an agent's question on the phone. For a permission prompt, the phone opens the session's terminal, and you answer the agent's own prompt there | Allow and Deny buttons on the phone are not in this build |
| Update | `kr host update` keeps sessions running. Rollback requires compatible data. | Update your computer and the phone application together |

## Install

KalaReach runs on macOS 14 or later and on Linux with glibc 2.35 or later, on arm64 and on x86-64.

Run the install command as your own user, without `sudo`:

```sh
curl -q --proto '=https' --proto-redir '=https' --tlsv1.2 --max-redirs 1 --max-time 120 -fsSL https://reach.kala.to/install | sh
```

On unsupported systems, the script will print an explanation and will not download anything. It will check the downloaded archive against two different digests and then install KalaReach for the current user. If it detects a running terminal, it will run `kr setup`. Otherwise, it tells you to run `kr setup` in a terminal.

Running `kr setup` is intended to be nearly unattended. First, it will not run as root. Then, in a terminal, it prints a short list of what it can do and asks once: press Enter to go on, or Ctrl-C to stop. The list runs no command of `kr` and reads no record of this computer, so nothing that a step finds later can make it false. A run with `--yes`, or one that takes no step, shows no list. That one Enter is the yes for every line of the list. Keys that you typed while the installer ran do not count. Only an empty line goes on. After that it asks nothing of its own: the one value that it waits for is the one that your phone shows when you pair. Each step then looks at its own work when it runs. It skips what is done already, and what the record shows as set up before and off now. For each operation it performs, it prints a short line, or nothing if the work is done already (the start choice and the network join print nothing). A step that could not read its state says so and changes nothing. The agents step is "partly done" where this run connected one agent and another agent could not be read or did not finish. The agent that was connected stays connected. It does the following things in the listed order:

1. The system check: it reads the system, the program store and whether Git is installed. On a Mac
   without Git it names `xcode-select --install`.
2. `kr` on your search path: it adds one marked block to the startup file of your shell.
3. The shell entry, so that shells you start under KalaReach open their bridge to it.
4. How KalaReach starts: standalone.
5. The network: it joins the KalaReach service, which gives your computer its relay and discovery
   settings.
6. The start of the daemon, with no session.
7. Start at login, on macOS and on a Linux desktop.
8. On Linux, start at boot.
9. On Linux, the lingering setting that boot needs.
10. On every computer, keeping the computer awake while an agent works, on mains power only (the
    list says so for a computer with a battery). A power value that you set yourself stays.
11. On macOS and Linux, new terminal windows as sessions, in each terminal program found (iTerm2
    and Terminal; GNOME Terminal, Ptyxis and Konsole), where the host starts at sign-in or at boot
    and your shell has its entry. The profile becomes the program's default, and the default it
    replaces is kept, so that `kr host terminal-profile remove` puts it back; a default that you
    choose yourself afterwards stays. Setup with `--yes` or `--json` leaves this step out.
12. Supports Claude Code and Codex. Looks on your path and can add hooks in your settings. Honors
    recorded removals.
13. Signing this computer in to a KalaReach account. To use the relay server, you need to sign in.
    In order to do so, the program will either open a web browser on your computer or print a web
    address for you to open in a browser. (In a remote shell, which setup knows only by
    `SSH_CONNECTION` or `SSH_TTY`, or on a computer with no display, it prints the address that the
    sign-in command gives.) In your browser, enter your email address and then the code that you
    receive in the email you get. The setup will then wait until you've signed in, the sign-in ends
    or cannot be read, or ten minutes pass; it does not wait for a sign-in that is open with no
    address. A sign-in that still waits for the browser after the ten minutes is named, with
    `kr account show`, in the last lines of the run. You can choose to skip it, but then your
    phone will only be able to connect to your computer if they're on the same network.
14. Pairing your phone, only where no device is paired yet: it tells you how to get the
    application, then runs `kr pair` at once.

Pass `--yes` to `kr setup` to run it with no opening or question. It leaves out the five steps that start by themselves, change power or change a terminal program's default (start at login, start at boot, lingering, the awake choice and the terminal profiles), and it stops before signing in and pairing, since those steps require you at the keyboard. To skip some of these steps, pass `--skip <step>` to `kr setup` where `<step>` is any step from above. If a step fails, `kr setup` will still finish, but will report as having failed. An agent install that fails does the same beside an agent that connected. The path, the shell, the login item, the boot start, lingering and the power step are not done again where the record shows a previous run did them and they are off now. The path has no command: its line names the directory to put first on your search path. You can run it again at any time: a step that is already done says nothing, and a run in which every step finds its work done changes nothing. The run ends with `Not done yet. Run:` and the commands of the steps that are not finished, once each. It says that KalaReach is ready only where no step is unfinished and the record could be kept. A path that you must put on your search path yourself does not count as unfinished. [Setup](docs/host/setup.md) describes each step.

### Install from a release archive

Each release will have a tag on GitHub starting with `host/v` and will be marked as a pre-release. It will contain an archive for each target: `kalareach-<target>-<release>.tar.gz`. It will also contain a file `SHA256SUMS` containing SHA256 digests for all four of the archives. You should download the archive appropriate for your system. If you are running macOS 14 or later, download either `aarch64-apple-darwin` or `x86_64-apple-darwin`. If you are running Linux with glibc 2.35 or later, download either `aarch64-unknown-linux-gnu` or `x86_64-unknown-linux-gnu`.

Download the archive and `SHA256SUMS` with `curl`, using the links on the release page. Name each
file as `SHA256SUMS` lists it:

```sh
curl -fL -o kalareach-<target>-<release>.tar.gz <the archive's link>
curl -fL -o SHA256SUMS <the link of SHA256SUMS>
```

Don’t use `curl -O` to download. The `+` in the release name gets encoded as `%2B` in the download link, and `curl -O` will name the downloaded file with the encoded character. That will cause the check below to not find the archive. If you download the file with Safari on macOS 26.6.2 with its default settings, it will decompress the archive for you. You will therefore not have the `.tar.gz` file to verify, but only a `.tar` file.

With both files in place, check the archive. Only if the check passes, unpack it and run the install
command:

```sh
shasum -a 256 --ignore-missing -c SHA256SUMS &&
tar -xzf kalareach-<target>-<release>.tar.gz &&
kalareach-<target>-<release>/bin/kr host install
```

On Linux, use `sha256sum --ignore-missing -c SHA256SUMS` instead of the first command in the block above. The block should print `kalareach-<target>-<release>.tar.gz: OK`. If it does not, the remaining two commands will not run. If it prints `FAILED`, the downloaded archive does not match what was released. If it indicates that `no file was verified` without printing `FAILED`, it was not able to find or read an archive with the name in the `SHA256SUMS` file. In both cases the block stops there, and nothing is unpacked or installed.

`kr host install` will verify the downloaded release’s signed manifest and its files before installing it as the current release. It will then print the directory you need to add to your `PATH`. The first time you install a release, it will only be able to verify the manifest against the root of the update channel, which is included in the archive. Therefore `SHA256SUMS` and the address you downloaded from are what vouch for the archive. The release notes list the identifiers of that root’s targets keys, the keys that sign a release. On macOS, all programs in the archive are signed by Kala Holdings Inc. and have been notarised by Apple. If you download the archive using `curl`, the programs will not have the quarantine flag set.

Add that directory to your `PATH`, open a new terminal and run `kr setup`.

## Pair your phone

Install the KalaReach application for iOS or Android on your phone. The tester page has the links:
`https://reach.kala.to/tester`. Setup prints the same address for this step.

To perform pairing from a terminal, run `kr pair` outside of a KalaReach session. Pairing is automatically performed as the last step of the setup process if there is not already a paired device. Where setup cannot read which devices are paired, it starts no pairing. A paired phone whose access has ended does not count as paired: setup starts no pairing and says to run `kr pair`. Where no running host is known, setup says `it needs a running host` and starts no pairing. The setup process will start pairing after the sign-in process is no longer open. The sign-in process counts as no longer open in three cases: you are signed in, it was closed without signing in, or setup could not tell where it stands. In the last case setup stops waiting, and the sign-in itself stays as it is. If the sign-in is still open after ten minutes, or is open with no address that setup can give, setup stops waiting and starts the pairing. One run does the whole pairing:

1. It issues an invitation for an owner device and shows a code and a QR code. An invitation lasts
   five minutes. On a computer with no owner yet, the line above the code says that the device you
   approve becomes its owner, with full control until you revoke it.
2. It waits for your phone. The first launch of the application is pairing: enter the code or read
   the QR code.
3. It will indicate the name of the device that responded. On a computer with no owner yet, it will ask you for the verification value. Type the value that your phone shows, at the terminal. The value will expire after two minutes. If you make a mistake, it will ask again. If you get it wrong too many times, it will end the invitation and deny the device.

On a computer that already has an owner, the run waits while an owner's device approves each step,
and that device approves only where the new device shows the same value (the phone application says
so at that step).

After pairing, the application asks to turn on notifications.

To pair a device on the same network, run `kr pair --direct`. It shows only a QR code, which that
device scans.

If you stop a run from the keyboard, its invitation stays open until its five minutes pass, and the
next `kr pair` finds it. `kr pair cancel <invitation>` withdraws an invitation at once.

## Your first session

### On your phone

In this version of the phone app, select “Sessions” and then “New session”. You can only select
“New session” if your phone is connected to a paired host that supports this feature and your
phone is allowed to create new sessions.

Make sure the correct computer is listed in the app. Select “Change”, if available, to select a
different, paired computer. If you switch computers, select “Sessions” then “New session” again.

Keep the folder selected under “Start in”, or select a different folder or “Default folder” from
the list. Turn on “Window on the computer”, if you want to request a terminal window on the
computer. Select “Start”. The new session opens in “Chat” if the computer
confirms the start while “New session” is still open.

[Chat and Output on the phone](docs/companion/README.md#chat-and-output-on-the-phone)

### In a terminal

Type `kr` in a terminal. It makes a session and attaches the terminal to it. (`kr new` does the same thing and takes the options.) The session will appear under the computer running it in Sessions on your phone. `kr list` lists your sessions. You can leave the session in that terminal with `kr detach` and come back with `kr attach`. To end a session and all its processes, run `kr close`.

If you added a terminal profile with `kr host terminal-profile install`, or `kr setup` did, a window
that you open through the profile makes a session in the same way, and where the profile is the
application's default every new window does. `kr host terminal-profile remove` puts the earlier
default back. Where no session can be made, the window is your own shell, after one line that says
why. For a window with no session, open one of another profile of the same application, or log in
over SSH.

## Agents

When you run `kr setup` for the first time, it will try to detect whether `claude` and `codex` are
on your path. If a host is running, it will also try to connect them for your user. You can use
`--yes` to do the same thing without prompting. You can also skip this step entirely when you run
`kr setup --skip agents`.

If the setup command finds their connections intact, it will leave them alone. You can always run
the command again if you later install an agent.

Setup leaves a recorded user removal alone. Hooks can still be active. If setup reports an
interrupted change or cannot confirm the installation state, follow the [recovery
instructions](docs/host/setup.md#agent-connections) for that agent.

To reconnect, run `kr skill install --agent codex --scope user` or
`kr skill install --agent claude-code --scope user`. If installation of an agent connection stops
part way through, look for the problem it reports before trying again.

A complete installation adds the contact skill and the tool server, and will insert a hook in the agent's user settings (`~/.claude/settings.json` for Claude Code and `~/.codex/hooks.json` for Codex) that will run `kr agent hook` on events. The hook notifies KalaReach when the agent is working, waiting, or has finished a turn. It sends no tool name, command, message or folder. The hook will do nothing if you are not in a KalaReach session.

- **Claude Code.** In its default mode Claude Code asks for no permission, so there is no notification for one. KalaReach will, however, notify you when a turn ends. If you set Claude Code to ask for permission, KalaReach will also notify you when it asks for permission.
- **Codex.** Codex runs a new hook only after you trust it. When Codex starts and there are hooks it hasn't asked you to trust yet, it will say "Hooks need review". Review them there, and then choose "Trust all and continue". A later change of the hook line asks for that trust again. Until you trust them, no Codex hook runs and you won't receive notifications from Codex. After that, KalaReach will notify you when Codex asks for an approval.

If a terminal is attached to the session, KalaReach will wait 20 seconds before sending the first "needs you" notification to your phone, to give you time to respond in the terminal. If you typed anything at an attached terminal in the last 120 seconds, a finished turn sends no notification. If no terminal is attached, these notifications happen immediately.

Waiting agents are listed under "Needs you" on your phone, with KalaReach's description of why it needs you (eg "Claude Code needs you") and "Open terminal". The notification on a locked screen is one of six fixed sentences, and its preview is sealed to your phone. For a permission prompt, the phone opens the session's terminal, and you answer the agent's own prompt there. Allow and Deny buttons on the phone are not in this build. An agent in a KalaReach session can also ask you a question, and you answer it on your phone or in the terminal.

A laptop sleeps while an agent works unless you choose otherwise. Setup keeps it awake on mains
power only, where you have chosen nothing. `kr host power`
shows the choice and `kr host power --set mains_only` or `--set battery_too` changes it.

## Update

If you need `kr host rollback` to work with `0.1.0+623d3877c9c6` or earlier, wait and pause any scheduled updates. Those releases cannot read plugin catalogue formats 3 or 4.

To update KalaReach, run `kr host update`. A tester build will read one small file from the site you downloaded your install script from (the "pointer file"), then it will download an archive for your system. It will verify that the archive matches the pointer file and a signed manifest. If KalaReach is already up to date, it will say so and not make any changes. If you want to check without installing, you can run `kr host update --check`. If you have sessions running, they will continue to run with the release they started with.

After a command that you ran at a terminal, a tester build reads the pointer file at most once a day and
prints one line when a newer release is out:

```text
A newer KalaReach host is out (0.2.0+0123456789ab). Run: kr host update
```

When KalaReach reads the pointer file, the site can see your network address and the time of the request. The request carries no version and no other identifier. Setup tells you this before its first step, and KalaReach reads the file only after that. If you want to disable this, you can either set `updates.check` to `off` in the configuration document or set the environment variable `KR_NO_UPDATE_CHECK` to `1`.

To see what releases you have available, run `kr host versions`. Make sure to update your phone application when you update your computer. [Updating a
host](docs/host/updates.md) says what an update does to a running session, [The tester
update](docs/host/tester-update.md) says what the update reads and checks, and
[docs/releases/macos-signing.md](docs/releases/macos-signing.md) says how the releases are signed.

## Remove

The [removal page](docs/host/remove.md) lists the steps that remove KalaReach and what stays on your
computer.

## When something is wrong

To check for problems with KalaReach, run `kr doctor`. This is a read-only command and will not attempt to repair any problems it finds. Use `kr doctor --verbose` to see all the data collected for each check. To get a support bundle to send with a bug report, run `kr doctor --bundle <path>`; the bundle contains software versions, capabilities, the results of the diagnostics, and redacted copies of any errors KalaReach has seen. To see where KalaReach is storing runtime and state information, run `kr host paths`. The tester page, `https://reach.kala.to/tester`, names where to send a report of a fault.

- **Git.** You need Git for project work. On a Mac, if `/usr/bin/git` exits with status 1, run `xcode-select --install` and wait for it to finish. On Linux, use your package manager to install it. KalaReach will run without it, but if you try to create, clone, or adopt a project; create or remove a workspace; or capture or apply a change set, the command will refuse.
- **The network step did not finish.** If setup prints a `kr host network --join` command for you to run later, and you need to run it through a proxy, you need to set the `network.proxy_url` field of the configuration document before you run it. See [the network and the voice broker](docs/host/README.md#the-network-and-the-voice-broker).
- **The control daemon did not respond.** If `kr new` says so, read the last lines of `controller.log` in the state directory below. A line with `the secret store failed` ends with the error. `Couldn't access platform storage` on a Linux login that uses a desktop keyring usually means that the keyring answers but cannot be opened. Open it (e.g. by signing into that desktop session on that machine), and try `kr new` again. If it ends with anything else, something else is wrong with the secret store; whatever it says is what’s wrong.
- **A Mac over SSH.** `kr new` over SSH can stop with `User interaction is not allowed` in
  `controller.log`, because that login could not reach the login Keychain. Run it in a terminal on
  the Mac's own desktop.
- **Pairing refuses.** If you try to pair for the first time while you’re already in a KalaReach session, it will refuse to pair. On macOS, it will also refuse to pair if you open a new window after you started a KalaReach session, because the worker can’t always tell that a new window isn’t in the session. Open a new terminal window, and try `kr pair` again.
- **macOS refuses `kr` from a downloaded archive.** If you download the `.tar` file with Safari on macOS, it will set a quarantine flag on the file, and if you extract it with `tar -xf`, it will set the flag on every file in the archive. (Other browsers or the Archive Utility weren’t tested; Safari was tested with macOS 26.6.2.) The first time you run `kr` with the flag set, it will try to contact Apple’s quarantine service to see if it’s safe; if you don’t have network access, macOS will refuse to run it, presenting you with a window titled "“kr” Not Opened", and `kr` won’t return until you dismiss the window. Once macOS has refused to run a copy of `kr` because it was quarantined, that copy keeps refusing when the network comes back. Run the first `kr` command with the network on. If it is refused, extract the archive into a new directory; the copies of `kr` in the store that `kr host install` installs don’t have the flag set.

KalaReach keeps what it knows in two owner-only directories for each operating-system user, with one
directory per environment beneath each. `KR_RUNTIME_DIR` and `KR_STATE_DIR` override them.

| Directory | macOS | Linux |
| --- | --- | --- |
| Runtime: the local endpoints and each worker's published descriptor | `$TMPDIR/kalareach`, else `/tmp/kalareach-<uid>` | `$XDG_RUNTIME_DIR/kalareach`, else `~/.cache/kalareach/run` |
| State: the registry, the worker journals, the output spools, the secret-store fallback, the transfer and backup stores, and the daemon's log | `~/Library/Application Support/KalaReach` | `$XDG_STATE_HOME/kalareach`, else `~/.local/state/kalareach` |

[Directories](docs/host/README.md#directories) says what each directory holds and how it is
protected.

- **The control daemon restarts, is upgraded or crashes.** No session ends. The new daemon will reconstruct its view of the sessions from the registry and published descriptors, and re-challenge every worker. If a descriptor doesn’t pass verification, the daemon will quarantine it, and no worker is stopped because the daemon changed. `kr attach` reaches a worker without the daemon, so attaching works while the daemon restarts. See [Recovery](docs/host/README.md#recovery).
- **A worker crashes.** Its session has ended. The daemon records the closure as abnormal once the
  operating system agrees that the worker has gone. A daemon that only cannot reach a worker records
  nothing. See [Closure](docs/host/README.md#closure).
- **The machine reboots.** Every session ends: a desktop-bound session with its login, a headless one with the machine. As the daemon starts, it closes every session recorded in an earlier boot, and the record says that KalaReach restarted. A logout ends the desktop-bound sessions of that login, and whether a headless session outlives it depends on the platform. See [What a reboot does](docs/host/platforms.md#what-a-reboot-does) and [What logout does](docs/host/platforms.md#what-logout-does).

## How it works

- Your computer runs one control daemon for each operating-system user and environment, and one
  worker for each terminal session. A worker owns a shell, and nothing the daemon does (restarting,
  being upgraded, crashing) may end it. See [The KalaReach host](docs/host/README.md).
- Your phone reaches the daemon through iroh, and the daemon authenticates the device. iroh
  authenticates both transport keys, then a handshake proves both authorisation keys. See
  [Transport reference](docs/transport/README.md).
- A pairing code has ten characters. Six of them are the password of a password-authenticated key
  exchange, and they never enter a service request, a URL, a log or an analytics event. See
  [Pairing reference](docs/pairing/README.md).
- A notification carries an opaque identifier, a sealed preview, an expiry and a collapse
  identifier. The alert that a locked screen shows is one of six fixed sentences. See [Notification
  delivery](docs/delivery/README.md).
- An agent's hook carries no tool name, command, message or folder. See [`kr agent
  hook`](docs/host/agent-hook.md).

## Licence

KalaReach is licensed under the BSD 3-Clause License, in [LICENSE](LICENSE). Every crate of the
Cargo workspace and every package of the pnpm workspace declares it with the SPDX identifier
`BSD-3-Clause`. The website and catalogue repositories carry the same licence in the same way.

The managed shell packages under `shells/` are the exception, because they are built from other
people's shells. `shells/zsh/` carries the Zsh licence, `shells/bash/` the GNU General Public
Licence, version 3 or later, and `shells/fish/` version 2 of that licence, each with its own
`LICENSE` file that keeps the upstream licence text. `shells/psreadline/` copies nothing from
upstream and stays BSD 3-Clause. Every crate, script and document written for KalaReach stays BSD
3-Clause, and no code under any of those licences is compiled into a crate. The Gradle wrapper
under `apps/companion/src-tauri/gen/android/`, its scripts and `gradle-wrapper.jar`, is Gradle's own
code under the Apache License 2.0, and the scripts keep their headers. `fixtures/crypto/wycheproof/`
holds three test-vector files of the Wycheproof project, unchanged and under the Apache License 2.0,
with that licence's text beside them.

The Kala typeface, in `apps/companion/src/assets/Kala.woff` and `Kala.woff2`, is an original work
of KalaReach contributors and is licensed under this repository's BSD 3-Clause License.

The phone app's user interface uses the Lexend typeface from `apps/companion/src/assets/fonts/`,
which is copyright 2018 by The Lexend Project Authors and licensed under the SIL Open Font License,
Version 1.1. Its licence can be found in the `OFL.txt` file in the same directory, and also in the
phone app's third-party notices.

## Repository layout

This repository holds the KalaReach host, controller, workers, CLI, shared protocol and transport,
Tauri desktop and mobile apps, plugin runtime and SDK, contact skill and conformance fixtures.

This is both a Cargo and a pnpm workspace.

| Path | What it holds |
| --- | --- |
| `crates/kr-cbor` | The KR-CBOR-1 codec: canonical encoding, strict decoding, digests and signing input |
| `crates/kr-protocol` | Wire types, the attention rule set, the method authority table, error codes and the JSON Schema generator |
| `crates/kr-ipc` | Local typed-frame inter-process communication: directories, peer credentials, descriptors and identity proofs |
| `crates/kr-worker` | The session worker: pseudo-terminal, canonical grid, lifecycle, attachments, input lease and receipt journal |
| `crates/kr-controller` | The control daemon: registry, create admission, worker supervision, the local service and the network |
| `crates/kr-cli` | The `kr` command line and its terminal restoration guard |
| `crates/kr-hook` | The forwarder: the native bridge an application starts beside its unchanged terminal |
| `crates/kr-crypto` | Cryptography: a narrow libsodium wrapper, purpose-separated device keys, encrypted objects and secret storage |
| `crates/kr-pairing` | Pairing: the short-code SPAKE2 and direct QR state machines, their budgets and their transcripts |
| `crates/kr-transport` | Transport: iroh endpoints, the connection handshake, stream kinds, actor envelopes, action windows and dispatch leases |
| `crates/kr-client` | The native client library: network and local connections, typed calls, cursors, receipts and replaceable service clients |
| `crates/kr-plugin-sdk` | The plugin package contract: manifests, the WIT package, effect classes, the catalogue index and the package validator |
| `crates/kr-plugin-catalogue` | The plugin catalogue client: repository enrolment and budgets, the signed metadata snapshot and its verification, offline search, package activation and what an installed package may do |
| `crates/kr-plugin-runtime` | Component hosting: the engine, the per-instance limits, the compiled-code cache and the binding lifecycle |
| `crates/kr-plugin-service` | Reaching the plugin host without the engine: its protocol, the worker's client and the launcher |
| `crates/kr-plugin-host` | The plugin-runtime service: one lazily started per-environment process that owns component instances |
| `crates/kr-term` | The terminal engine: the kr-vt/1 profile, sequence classes, canonical grid, query broker and snapshots |
| `crates/kr-shell-integration` | The root-editor bridge contract: the handshake, the reader events, the fence and detach state machine and the cross-shell scenarios |
| `shells/` | The managed shell packages: the reader patch sets, the bridge sources, the guarded startup entries and the build manifests |
| `crates/kr-transfer` | The transfer service: uploads, verified downloads, handle-based filesystem authority and bounded previews |
| `crates/kr-project` | The project service: repositories, workspaces, the restricted Git execution profile and staged publish |
| `crates/kr-changeset` | The change-set service: immutable captured versions, their content store, independent materialisations and the apply outcome classes |
| `crates/kr-attention` | The attention engine: quiet hours and escalation, review and visit acknowledgements, and the feature store they are rebuilt from |
| `crates/kr-automation` | The automation engine: workflow definitions, runs, causal budgets and admission |
| `crates/kr-delivery` | The delivery producer: the delivery journal, notification previews, the push outbox and external notification destinations |
| `crates/kr-describe` | The description service: deterministic session titles, the scheduler and resource policy for one shared CPU-only inference process per environment, its signed model profiles and inference seam, and the names, pins and provenance store, with no model runtime |
| `crates/kr-describe-model` | The description model: the CPU-only llama.cpp runtime behind that seam, the check that a downloaded model file is the one its profile records, the `kr-describe-inference` process and the `kr-describe-bench` benchmark |
| `crates/kr-voice` | The voice coordinator: context selection, delegation, the voice grant and the unlocked-screen confirmation |
| `skills/kalareach-contact` | The installable contact skill: what an agent reads, its tool reference and its installation manifest |
| `apps/companion` | The Tauri companion application for desktops and phones: the React interface, its native backend in `src-tauri`, the native platform services in `native/platform`, and the iOS and Android sources beside them |
| `packages/protocol` | The generated TypeScript package: types, a byte-compatible codec and the JSON adapter |
| `packages/plugin-sdk` | The generated plugin SDK package: types, the package contract as data and the published WIT file |
| `bundled-plugins/` | The signed catalogue generation that ships with the host, with its packages, and the lock that names every byte of it |
| `fixtures/` | Cross-language conformance vectors and fixture packages that both languages test against |
| `tests/` | Suites that span crates: the cross-boundary checkpoint in `tests/e2e/m1b`, the legs against a deployment in `tests/integration`, and the shell qualification corpus in `tests/shells` |
| `scripts/` | Builds and checks that span crates: the test components, the shell packages, the bundled generation, the end-to-end, performance and device runs, the package release and the clean-checkout check |
| `docs/` | The documentation; [docs/README.md](docs/README.md) lists every document |

Rust is canonical. The JSON Schema in `packages/protocol/schema/` and `packages/plugin-sdk/schema/`
comes from the Rust types, and the TypeScript types come from those schemas. Every step has a check
mode that CI runs, so a change on one side that is not carried to the other fails the build.

The generated schema carries the shape of each document, not every rule. Rules a schema cannot
express, such as Windows device names, case-folded path collisions, predicate depth and whether a
control names a registered action, are checked by the host and by `kr-plugin-sandbox`.
[docs/plugins/README.md](docs/plugins/README.md) lists them as finding codes.

## Build and test

Requirements for building the project:

- the toolchain `rust-toolchain.toml` pins, which rustup installs on first use, with the
  `wasm32-wasip2` target for the plugin runtime's test components and the `x86_64-pc-windows-gnu`
  target for the retained surface test's Windows build;
- Node 22.2.0 or newer and the version of pnpm specified in `package.json`
- a C and a C++ compiler, CMake and libclang, which the description service's model runtime is
  built with, and Git and Python 3;
- on Linux, the headers of the system WebView the companion application's backend links: WebKitGTK
  4.1, GTK 3, libayatana-appindicator, librsvg and libsoup 3;
- On macOS, fish, which the Fish test in `crates/kr-worker/tests/shells.rs` starts as a session's
  root shell (macOS ships the Bash and Zsh that the file's other two tests start)
- curl, make, patch, and tar, as well as the headers for ncurses, and gettext (for the managed shell
  packages), and PowerShell >= 7.4 with PSReadLine >= 2.3.4 < 3.0.0, at or above the fixed release of each advisory in
  `docs/shell-integration/upstream.md` (for the PSReadLine package)

The lists below hold every step, in order.
[`scripts/check-clean-checkout.sh`](scripts/check-clean-checkout.sh) runs them in a fresh clone of
one commit, with a home directory, a Cargo home, a pnpm store and a temporary directory of its own,
and with a PATH reduced to the system directories and those of the programs the list uses, whose
paths and digests it prints first; on macOS the fresh home directory has a keychain of its own.
`--help` says how to choose groups. Before it runs a step it refuses a tree that names a working
record kept outside the repository, a commit message longer than one line, and a link in a Markdown
file, read as text, that names a relative path the tree does not have or that it cannot read;
`--self-test` shows each refusal on a fixture with its defect planted. Each step is one line of the
lists below.

Setup prepares the targets, the JavaScript dependencies, the test components the plugin runtime's
tests load, and the managed shell packages with the PSReadLine qualification. The packages build
from upstream sources that `scripts/place-shell-sources.sh` puts in place first: the archives, from the
URL each manifest names or from a listed mirror, and, for fish, the crates and git repositories its
build would otherwise download. `--no-upstream-tests` leaves out the shells' own test
suites, which continuous integration runs for Bash and Zsh.

<!-- clean-checkout: setup -->

```bash
rustup target add wasm32-wasip2 x86_64-pc-windows-gnu
pnpm install --frozen-lockfile
bash scripts/build-plugin-fixtures.sh
bash scripts/place-shell-sources.sh --zsh --bash --fish
bash scripts/build-shells.sh --zsh --bash --fish --no-upstream-tests
pwsh -NoProfile -Command 'Import-Module ./shells/psreadline/module/KalaReach.ShellBridge.psd1; Publish-KalaReachQualification | Out-Null'
```

In the checks, `KR_REQUIRE_PLUGIN_FIXTURES=1` makes a missing test component fail the plugin
runtime's tests rather than skip them.

<!-- clean-checkout: check -->

```bash
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
KR_REQUIRE_PLUGIN_FIXTURES=1 cargo test --locked --workspace
bash scripts/sync-bundled-plugins.sh --verify
cargo run --locked -p kr-protocol-gen -- --check
cargo run --locked -p kr-crypto --bin kr-crypto-vectors -- --check
cargo run --locked -p kr-pairing --bin kr-pairing-vectors -- --check
cargo run --locked -p kr-plugin-sdk --bin kr-plugin-sdk-gen -- --check
for package in fixtures/plugins/valid/*/; do cargo run --locked -p kr-plugin-sdk --bin kr-plugin-sandbox -- "$package" || exit 1; done
cargo run --locked -p kr-term --bin kr-term-fixtures -- --check
cargo run --locked -p kr-shell-integration --bin kr-shell-fixtures -- --check
pnpm -r generate:check
pnpm -r test
```

The check builds in its temporary directory, which is under `/tmp` unless `TMPDIR` names another
place, so on Linux it usually builds there. When the build folder is under `/tmp`, the cases of
the performance suite that run `scripts/performance.sh` as a caller does need a `/var/tmp` that
exists, that the account can write, where programs can run, and that is not itself inside `/tmp`.
They use no other folder and never skip.

The change set suite (`kr-changeset`) and the controller's `automation` suite make their copies of
a project under `TMPDIR`, and the host attests no version for a copy on tmpfs, which keeps no change
time for a store through a shared mapping whose page was first read through the mapping. It attests
none on any filesystem outside its list either (ext2 to ext4, XFS, Btrfs, overlayfs, F2FS and ZFS on
Linux; APFS on macOS). The check above gives each of its steps a short folder under `/tmp`, whatever
`TMPDIR` names, so on a Linux host where `/tmp` is a tmpfs its `cargo test` step fails the cases
that expect an attestation. Outside the check, set `TMPDIR` for these suites to a short, writable
folder on a filesystem in that list. The tests make Unix sockets under it, and a socket address is
at most 104 bytes on macOS and 108 on Linux.

The cases that drive a managed shell package are left out of an ordinary test run, because they
need the packages the setup built. This group runs them, then qualifies the packages against the
startup customisations people run: `fetch-shell-stacks.sh` fetches the pinned customisations, a
second Zsh build made with the qualification define stands for an installation that holds two
builds, and the pinned build is put back before the qualification cases run.

<!-- clean-checkout: shells -->

```bash
cargo test --locked -p kr-shell-integration --test zsh --test bash --test fish --test pwsh -- --test-threads=1 --include-ignored
bash scripts/fetch-shell-stacks.sh
CPPFLAGS=-DKR_QUALIFICATION_BUILD=1 bash scripts/build-shells.sh --zsh --no-upstream-tests
bash scripts/build-shells.sh --zsh --no-upstream-tests
cargo test --locked -p kr-shell-integration --test qualification -- --test-threads=1 --include-ignored
```

The last group is separate because of what it costs. `scripts/end-to-end.sh` runs the host's
end-to-end demonstrations one at a time, with real daemons, workers, shells and terminals, and takes
about a minute. `scripts/performance.sh` builds a release profile and takes four measurements, each
against its requirement's bound: the latency forwarding ordinary input adds (KR-PERF-001), the paste
recogniser's deadline for every prefix length and for a delimiter split across frames (KR-PERF-002),
the processor time twenty idle sessions with thirty-two views use, averaged over five minutes, and
the memory they hold, read once at the end of those five minutes (KR-PERF-003), and the time from
attaching to a usable screen (KR-PERF-004). The five-minute window makes it take more than five
minutes. Both take an optional log path, and both exit non-zero when anything they were meant to
demonstrate did not happen. The terminal engine's output handling (KR-PERF-007) and the transport's
scheduling and reconnection (KR-PERF-005 and KR-PERF-006) are measured by their own suites in an
optimised build, one test at a time.

<!-- clean-checkout: demonstrations -->

```bash
bash scripts/end-to-end.sh
bash scripts/performance.sh
cargo test --locked --release -p kr-term --test perf -- --nocapture --test-threads=1
cargo test --locked --release -p kr-transport --test perf -- --nocapture --test-threads=1
```

After changing a wire type or a method, regenerate what the Rust types generate, which is the
schema, the method table and index and the service and push vectors, and the TypeScript types, and
commit them with the change:

```bash
cargo run -p kr-protocol-gen
pnpm -C packages/protocol generate
```

After changing anything the cryptography vectors cover, regenerate them and commit them too:

```bash
cargo run -p kr-crypto --bin kr-crypto-vectors
cargo run -p kr-pairing --bin kr-pairing-vectors
```

After changing a manifest type, do the same for the plugin SDK, and after changing terminal
behaviour, for the terminal fixtures:

```bash
cargo run -p kr-plugin-sdk --bin kr-plugin-sdk-gen
pnpm -C packages/plugin-sdk generate
cargo run -p kr-term --bin kr-term-fixtures
```

After changing the shell-bridge contract, rewrite its scenarios and commit them with the change:

```bash
cargo run -p kr-shell-integration --bin kr-shell-fixtures
```

## Releases

There are two kinds of release. A package release is initiated by creating a tag, and a host release by running a workflow.

- A tag `packages/v<version>+<commit>` releases the generated `@kalareach/protocol` and
  `@kalareach/plugin-sdk` packages as immutable archives on a GitHub release, through
  `.github/workflows/package-release.yml`. [docs/releases/packages.md](docs/releases/packages.md)
  says what a release carries, how a consumer pins one and how to reproduce it, and sets the
  managed shell packages' update target.
- A macOS and Linux host release is built by `.github/workflows/release-tree.yml`, signed and
  notarised on the machine that holds the Developer ID, and sealed and published as a pre-release
  `host/v<version>+<commit>` by `.github/workflows/release-host.yml`.
  [docs/releases/macos-signing.md](docs/releases/macos-signing.md) says what each step does and checks.
- A tag that starts with `host/v`, pushed to the repository, builds the Windows host executables and
  PowerShell packages through `.github/workflows/release-windows.yml`, whose `release` job signs the
  files that carry a signature and runs only when the repository variable `WINDOWS_HOST_RELEASE` is
  `true`. That job ends with an error at its manifest step, so the workflow publishes no release.
  [docs/releases/windows-signing.md](docs/releases/windows-signing.md) says what signs, what the
  release carries and how the signing identity is kept.

To see what a package release will include, without creating a tag:

```bash
bash scripts/release-packages.sh --output /tmp/kalareach-packages
```

[docs/README.md](docs/README.md) indexes the documentation: the protocol reference and its method
index, and one reference for each part of the host, the clients and the plugins.
