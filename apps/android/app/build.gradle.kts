// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.compose)
}

// Pushes are asked for under the sender id of the Firebase project, which its settings file names. The
// file is not in the repository; without it the app builds and runs, and gets no notifications.
val sender = file("google-services.json").takeIf { it.exists() }
    ?.let {
        val number = Regex("\"project_number\"\\s*:\\s*\"(\\d+)\"").find(it.readText())
        checkNotNull(number) { "${it.name} names no project number" }.groupValues[1]
    }
    .orEmpty()

android {
    namespace = "to.kala.reach"
    compileSdk {
        version = release(37) { minorApiLevel = 1 }
    }
    ndkVersion = "29.0.14206865"
    defaultConfig {
        applicationId = "to.kala.reach"
        minSdk = 31
        targetSdk = 37
        versionCode = System.getenv("KR_VERSION_CODE")?.toInt() ?: 130000
        versionName = System.getenv("KR_VERSION_NAME") ?: "0.1.0"
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
        buildConfigField("String", "GCM_SENDER", "\"$sender\"")
        ndk { abiFilters += listOf("arm64-v8a", "x86_64") }
    }
    buildFeatures {
        compose = true
        buildConfig = true
    }
    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    sourceSets {
        getByName("main") {
            res.srcDir("../../../brand/android/res")
            kotlin.srcDir("../../../brand/android/kotlin")
        }
    }
}

kotlin {
    compilerOptions { optIn.add("androidx.compose.material3.ExperimentalMaterial3Api") }
}

dependencies {
    implementation(project(":core"))
    implementation(platform(libs.compose.bom))
    implementation(libs.compose.material3)
    implementation(libs.compose.ui)
    implementation(libs.compose.icons)
    implementation(libs.compose.ui.tooling.preview)
    debugImplementation(libs.compose.ui.tooling)
    implementation(libs.activity.compose)
    implementation(libs.core.ktx)
    implementation(libs.lifecycle.compose)
    implementation(libs.lifecycle.process)
    implementation(libs.navigation.compose)
    implementation(libs.camera.camera2)
    implementation(libs.camera.lifecycle)
    implementation(libs.camera.compose)
    implementation(libs.webkit)
    implementation(libs.zxing)
    implementation(libs.commonmark)
    implementation(libs.commonmark.tables)
    implementation(libs.commonmark.strikethrough)
    implementation(libs.termlib)

    testImplementation(libs.junit)
    androidTestImplementation(platform(libs.compose.bom))
    androidTestImplementation(libs.compose.ui.test.junit4)
    androidTestImplementation(libs.androidx.junit)
    androidTestImplementation(libs.uiautomator)
    debugImplementation(libs.compose.ui.test.manifest)
}
