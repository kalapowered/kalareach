# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# ZXing is called by name in places; the reader is small, so keep it whole.
-keep class com.google.zxing.qrcode.** { *; }
# termlib calls into Kotlin from its native library.
-keep class org.connectbot.terminal.** { *; }
