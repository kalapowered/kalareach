# KalaReach

[![checks](https://github.com/kalapowered/kalareach/actions/workflows/badge.yml/badge.svg)](https://github.com/kalapowered/kalareach/actions?query=branch%3Amain)

**Reach your terminals from anywhere.**\
Open source. End-to-end encrypted. No SSH, no VPN, no account.

Claude Code and Codex run for hours at a time and may interrupt you with questions. With KalaReach, you receive notifications on your phone, even when it's locked, and you can allow or deny them to let the agent continue. You can also launch agents from your phone, chat with them, and view their outputs.

![Three KalaReach screens on a phone: the machines list, a Claude Code conversation asking to run a command, and a terminal.](docs/screens.webp)

## Install

To use it, run the following in a terminal on your computer. This will set it up with minimal prompts. Then install the app from https://reach.kala.to and scan the code in your terminal. Press Start Claude Code to start Claude Code. The button is there if [Claude Code](https://code.claude.com/docs/en/quickstart) is on your computer; [Codex](https://learn.chatgpt.com/docs/codex/cli) and [OpenCode](https://opencode.ai/docs/) get one too. New windows of your terminal app will also be visible on your phone, and can be interacted with from either your phone or your computer.

On macOS and Linux:

```sh
curl -fsSL https://reach.kala.to/install | sh
```

No curl? Use this one:

```sh
wget -qO- https://reach.kala.to/install | sh
```

On Windows, in PowerShell:

```powershell
irm https://reach.kala.to/install.ps1 | iex
```

## What works where

You will need a computer with macOS 13 or above, Linux on x86-64 or ARM, or 64-bit Windows 10 (22H2) or 11, and an iPhone with iOS 26 or above. The app for Android 12 or above is coming, and you can [build it](#build-it) already. Every session has a Conversation view and a Terminal view. Claude Code, Codex and OpenCode 2 can also ask for permission on your phone.

What KalaReach knows about a program, such as its buttons, is in a [plugin](https://github.com/kalapowered/kalareach-plugins), and you can write your own.

## How safe it is

Your phone and computer communicate with end-to-end encryption. They find each other through one of our relays, and if they cannot connect directly, it passes their communication on without decrypting it. Only phones you have added can get in. You add a phone using a single-use, quickly expiring code, or, if you are signed in, by comparing numbers displayed on two of your own devices. If you lose an added phone, you can remove it. You do not need to open ports, run an SSH server or a VPN. [How it works](docs/architecture.md).

## Build it

The program, with the Rust version that `rust-toolchain.toml` names:

```sh
cargo build --release -p kr
```

The iPhone app, with Xcode 26 and XcodeGen:

```sh
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
sh scripts/core-ios.sh
cd apps/ios && xcodegen generate
```

The Android app, with the Android SDK and `ANDROID_NDK_HOME` set to NDK 29:

```sh
rustup target add aarch64-linux-android x86_64-linux-android
sh scripts/core-android.sh
cd apps/android && ./gradlew assembleDebug
```

## Licences

The software is licensed under the [GNU General Public License, version 3 or later](LICENSE), with the [plugin exception](PLUGIN-EXCEPTION), except for the wire types in `crates/kr-wire`, which are licensed under [Apache 2.0](LICENSES/Apache-2.0.txt). The name and logo are [trademarks](brand/TRADEMARKS.md) that are not covered by the licences.

`kr licences` prints the licence of `kr`, and the notices of the work by others that is in it.

## Bugs and contributing

To report a bug, [create an issue on GitHub](https://github.com/kalapowered/kalareach/issues). To report a security vulnerability, please contact support@reach.kala.to first. To contribute code, create a pull request and agree to the [contributor licence agreement](CLA.md) by leaving a comment with its signing line.
