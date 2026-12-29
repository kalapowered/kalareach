// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
// What scripts/core-android.sh writes: the Rust core's libraries and its Kotlin files.
plugins {
    alias(libs.plugins.android.library)
}

android {
    namespace = "to.kala.reach.core"
    compileSdk {
        version = release(37) { minorApiLevel = 1 }
    }
    ndkVersion = "29.0.14206865"
    defaultConfig {
        minSdk = 31
        consumerProguardFiles("consumer-rules.pro")
    }
}

dependencies {
    api(variantOf(libs.jna) { artifactType("aar") })
    api(libs.coroutines.android)
}
