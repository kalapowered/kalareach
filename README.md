# KalaReach

[![check](https://github.com/kalapowered/kalareach/actions/workflows/check.yml/badge.svg?branch=main&event=push)](https://github.com/kalapowered/kalareach/actions/workflows/check.yml?query=branch%3Amain)

Remote control for your terminals.

Claude Code and Codex run for hours at a time and may interrupt you with questions. With KalaReach, you receive notifications on your phone, even when it's locked, and you can allow or deny them to let the agent continue. You can also launch agents from your phone, chat with them, and view their outputs.

![Three KalaReach screens on a phone: the machines list, a Claude Code conversation asking to run a command, and a terminal.](docs/screens.webp)

## Install

Run the command below in a terminal on your computer. It will install itself and ask you almost nothing. Then download the app from https://reach.kala.to and scan the code it displays. You can start Claude Code by tapping Start Claude Code. You will also see any terminals you open on your computer, which you can interact with from your phone or computer.

On macOS and Linux:

```sh
curl -fsSL https://reach.kala.to/install | sh
```

No curl? Use this one:

```sh
wget -qO- https://reach.kala.to/install | sh
```

## What works where

Your computer must run macOS 13 or newer or Linux on x86-64 or ARM, and your phone must be an iPhone running iOS 26 or newer or an Android phone running Android 12 or newer. Claude Code and Codex are displayed as chats and can request permissions on your phone. Other programs are displayed as terminals.

## How safe it is

All communication between your phone and your computer is end-to-end encrypted. If a direct connection is not possible, it is relayed through our servers without being decrypted. Only phones that you have added can connect, and doing so requires a single-use and time-limited code. Phones can be removed if they are lost. You don't have to open any ports or run an SSH server or VPN. [How it works](docs/architecture.md).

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

## Bugs and contributing

To report a bug, [create an issue on GitHub](https://github.com/kalapowered/kalareach/issues). To report a security vulnerability, please contact support@reach.kala.to first. To contribute code, create a pull request and agree to the [contributor licence agreement](CLA.md) by leaving a comment with its signing line.
