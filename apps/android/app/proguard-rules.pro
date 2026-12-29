# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# ZXing is called by name in places; the reader is small, so keep it whole.
-keep class com.google.zxing.qrcode.** { *; }
# termlib calls into Kotlin from its native library.
-keep class org.connectbot.terminal.** { *; }
# The app holds some of the core's objects only so that they live. R8 removes a field that nothing
# reads, the garbage collector then frees the object, and the core stops telling the app anything.
-keepclassmembers class to.kala.reach.** {
    uniffi.kr_core.** *;
}
