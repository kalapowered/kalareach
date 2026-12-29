# JNA reaches these by name, and UniFFI's generated files depend on it.
-dontwarn java.awt.*
-keep class com.sun.jna.** { *; }
-keep class * implements com.sun.jna.** { *; }
-keepclassmembers class * extends com.sun.jna.** { public *; }
-keep class uniffi.** { *; }
-keep class to.kala.reach.core.** { *; }
