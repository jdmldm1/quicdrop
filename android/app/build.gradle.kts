plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "app.quicdrop"
    compileSdk = 35

    defaultConfig {
        applicationId = "app.quicdrop"
        minSdk = 29 // received files go to Downloads through MediaStore
        targetSdk = 35
        // The deploy workflow numbers each build (QD_VERSION_CODE, always growing); a local build is 1.
        val build = System.getenv("QD_VERSION_CODE")?.toIntOrNull() ?: 1
        versionCode = build
        versionName = "0.1.$build"
        ndk { abiFilters += listOf("arm64-v8a", "x86_64") }
    }
    buildTypes {
        release { isMinifyEnabled = false }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

kotlin {
    compilerOptions { jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17) }
}

dependencies {
    implementation("com.journeyapps:zxing-android-embedded:4.3.0") // camera scanner for pairing codes
    implementation("com.google.zxing:core:3.6.0")                  // draws the QR codes
    implementation("androidx.appcompat:appcompat:1.8.0")           // the scanner's theme
    implementation("androidx.documentfile:documentfile:1.1.0")      // reading a chosen folder
    testImplementation("junit:junit:4.13.2")
}
