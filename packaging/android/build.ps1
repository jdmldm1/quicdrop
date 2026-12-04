# Builds the Android app: the Rust core for arm64 + x86_64 (cargo-ndk), then the APK (Gradle).
# Needs: Android Studio (for its JDK), Android SDK + NDK r27, `cargo install cargo-ndk`,
#        `rustup target add aarch64-linux-android x86_64-linux-android`.
# Output: android\app\build\outputs\apk\debug\app-debug.apk
param([string]$Toolchain = "stable-x86_64-pc-windows-gnu")  # the toolchain this repo builds with on Windows
$ErrorActionPreference = "Continue"  # cargo/gradle write progress to stderr; failures are caught via exit codes
$root = Resolve-Path "$PSScriptRoot\..\.."
$sdk = if ($env:ANDROID_HOME) { $env:ANDROID_HOME } else { "$env:LOCALAPPDATA\Android\Sdk" }
$ndk = if ($env:ANDROID_NDK_HOME) { $env:ANDROID_NDK_HOME } else { (Get-ChildItem "$sdk\ndk" | Sort-Object Name | Select-Object -Last 1).FullName }
$env:ANDROID_HOME = $sdk
$env:ANDROID_NDK_HOME = $ndk
if (-not $env:JAVA_HOME) { $env:JAVA_HOME = "C:\Program Files\Android\Android Studio\jbr" }

Push-Location $root
try {
    cargo "+$Toolchain" ndk -t arm64-v8a -t x86_64 -P 29 -o android/app/src/main/jniLibs build --release -p quicdrop-android
    if ($LASTEXITCODE) { throw "cargo ndk failed" }
    Push-Location android
    try { .\gradlew.bat assembleDebug; if ($LASTEXITCODE) { throw "gradle failed" } } finally { Pop-Location }
} finally { Pop-Location }
Write-Host "APK: $root\android\app\build\outputs\apk\debug\app-debug.apk"
