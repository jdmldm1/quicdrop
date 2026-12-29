#!/bin/sh
# Builds the Android app on Linux/macOS: the Rust core for arm64 + x86_64 (cargo-ndk), then the APK (Gradle).
# Needs the Android SDK + NDK r27 (see setup-sdk.sh), JDK 17, the two rustup android targets and cargo-ndk.
# Output: android/app/build/outputs/apk/debug/app-debug.apk
set -eu
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
export ANDROID_HOME="${ANDROID_HOME:-$HOME/Android/Sdk}"
export ANDROID_NDK_HOME="${ANDROID_NDK_HOME:-$(find "$ANDROID_HOME/ndk" -mindepth 1 -maxdepth 1 -type d | sort -V | tail -n1)}"
cd "$ROOT"
cargo ndk -t arm64-v8a -t x86_64 -P 29 -o android/app/src/main/jniLibs build --release -p quicdrop-android
cd android
sh ./gradlew --no-daemon assembleDebug
echo "APK: $ROOT/android/app/build/outputs/apk/debug/app-debug.apk"
