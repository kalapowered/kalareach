# KalaReach

KalaReach lets you access your computer's terminals from your phone. Launch Claude Code or Codex, watch its progress, chat with it and allow or deny its requests, all from your phone including the lock screen.

![Three KalaReach screens on a phone: the machines list, a Claude Code conversation asking to run a command, and a terminal.](docs/screens.webp)

## Install

On macOS and Linux:

```sh
curl -fsSL https://reach.kala.to/install | sh
```

On Windows, in PowerShell:

```powershell
irm https://reach.kala.to/install.ps1 | iex
```

Install the command-line program on your computer, download the app from [https://reach.kala.to](https://reach.kala.to) and scan the code it shows. Finally, tap Start Claude Code.

## What works where

Supports macOS 13 and above, x86-64 and ARM Linux, and Windows on the computer side. Requires iOS 26 and above on iPhone or Android 12 and above on Android for the phone side. Claude Code and Codex are presented in a chat interface, with permission requests sent to your phone. Other programs and shells are presented as a terminal.

## How safe it is

Your phone and computer communicate via QUIC and TLS 1.3 with end-to-end encryption, direct where possible. Only paired phones may connect to your computer, requiring the code shown on your computer. A relay is used when a direct connection is not possible, which only passes the encrypted data on and can't read it. No account is required, and there is no tracking. [How it works](docs/architecture.md).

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

The program and apps and branding code are licensed [GPL version 3 or later](LICENSE) with the [plugin exception](PLUGIN-EXCEPTION). Wire types under `crates/kr-wire` are licensed [Apache 2.0](LICENSES/Apache-2.0.txt). The name and logo are [trademarks](brand/TRADEMARKS.md) not covered by the licences.

## Bugs and contributing

Please file bugs on [GitHub issues](https://github.com/kalapowered/kalareach/issues). Please report security issues to support@reach.kala.to before disclosing them publicly. Contributions are accepted via pull request with a [contributor licence agreement](CLA.md), accepted by commenting its line.
