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
        versionCode = 1
        versionName = "0.1.0"
        ndk { abiFilters += listOf("arm64-v8a", "x86_64") }
    }
    buildTypes {
        release { isMinifyEnabled = false }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions { jvmTarget = "17" }
}

dependencies {
    implementation("com.journeyapps:zxing-android-embedded:4.3.0") // camera scanner for pairing codes
    implementation("com.google.zxing:core:3.5.3")                  // draws the QR codes
    implementation("androidx.appcompat:appcompat:1.7.0")           // the scanner's theme
    implementation("androidx.documentfile:documentfile:1.0.1")      // reading a chosen folder
}
