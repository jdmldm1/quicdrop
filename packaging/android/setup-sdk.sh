#!/bin/sh
# One-time setup of what packaging/android/build.sh needs, as the user that will build (not root):
# the Android command-line tools, platform 35, NDK r27, the rustup android targets and cargo-ndk.
# Needs JDK 17 (apt install openjdk-17-jdk-headless), curl and unzip. About 4 GB of disk.
set -eu
export ANDROID_HOME="${ANDROID_HOME:-$HOME/Android/Sdk}"
TOOLS="https://dl.google.com/android/repository/commandlinetools-linux-11076708_latest.zip"
if [ ! -x "$ANDROID_HOME/cmdline-tools/latest/bin/sdkmanager" ]; then
    mkdir -p "$ANDROID_HOME/cmdline-tools" && tmp="$(mktemp -d)"
    curl -fsSL "$TOOLS" -o "$tmp/tools.zip" && unzip -q "$tmp/tools.zip" -d "$tmp"
    rm -rf "$ANDROID_HOME/cmdline-tools/latest" && mv "$tmp/cmdline-tools" "$ANDROID_HOME/cmdline-tools/latest" && rm -rf "$tmp"
fi
SDKM="$ANDROID_HOME/cmdline-tools/latest/bin/sdkmanager"
yes | "$SDKM" --licenses >/dev/null 2>&1 || true
"$SDKM" "platform-tools" "platforms;android-35" "build-tools;35.0.0" "ndk;27.2.12479018"
# shellcheck source=/dev/null
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
rustup target add aarch64-linux-android x86_64-linux-android
command -v cargo-ndk >/dev/null || cargo install cargo-ndk --locked
echo "Android SDK ready in $ANDROID_HOME"
