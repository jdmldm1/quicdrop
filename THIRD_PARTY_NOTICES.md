# Third-Party Notices

QuicDrop's own source code is licensed under the [MIT License](LICENSE). The binaries it builds link
the third-party libraries below, each under its own license. This file does not change the license of
QuicDrop's own code; follow the links for the exact terms.

## Rust crates

The main direct dependencies:

| Crate | License | Used for |
|---|---|---|
| [quinn](https://github.com/quinn-rs/quinn) | MIT OR Apache-2.0 | QUIC transport |
| [rustls](https://github.com/rustls/rustls) | Apache-2.0 OR ISC OR MIT | TLS |
| [ring](https://github.com/briansmith/ring) | Apache-2.0 AND ISC | Cryptography used by rustls |
| [rcgen](https://github.com/rustls/rcgen) | MIT OR Apache-2.0 | Device certificates |
| [tokio](https://github.com/tokio-rs/tokio) | MIT | Async runtime |
| [axum](https://github.com/tokio-rs/axum) | MIT | Upload page |
| [mdns-sd](https://github.com/keepsimple1/mdns-sd) | Apache-2.0 OR MIT | Local discovery |
| [blake3](https://github.com/BLAKE3-team/BLAKE3) | CC0-1.0 OR Apache-2.0 OR Apache-2.0 WITH LLVM-exception | Hashing |
| [clap](https://github.com/clap-rs/clap) | MIT OR Apache-2.0 | Command line |
| [arboard](https://github.com/1Password/arboard) | MIT OR Apache-2.0 | Clipboard |
| [qrcode](https://github.com/kennytm/qrcode-rust) | MIT OR Apache-2.0 | Pairing QR codes |
| [jni](https://github.com/jni-rs/jni-rs) | MIT/Apache-2.0 | Android bindings |
| [windows](https://github.com/microsoft/windows-rs) | MIT OR Apache-2.0 | Windows 11 right-click menu |

All 219 crates in `Cargo.lock` are under permissive licenses: MIT, Apache-2.0, ISC, BSD-3-Clause,
Zlib, BSL-1.0, Unicode-3.0, CC0-1.0 or Unlicense, mostly offered as a choice. The exceptions to plain
MIT/Apache-2.0 worth knowing:

- `option-ext` is MPL-2.0 (file-level copyleft; used unmodified).
- `clipboard-win` and `error-code` are BSL-1.0.
- `r-efi` offers LGPL-2.1-or-later as one of three choices; QuicDrop uses it under MIT or Apache-2.0.

Regenerate the full list with `cargo metadata --format-version 1` or
[cargo-about](https://github.com/EmbarkStudios/cargo-about).

## Android app

| Library | License | Used for |
|---|---|---|
| [ZXing Android Embedded](https://github.com/journeyapps/zxing-android-embedded) | Apache-2.0 | QR code scanner |
| [ZXing core](https://github.com/zxing/zxing) | Apache-2.0 | QR code drawing |
| [AndroidX AppCompat, DocumentFile](https://developer.android.com/jetpack/androidx) | Apache-2.0 | Android support libraries |
| [Gradle wrapper](https://github.com/gradle/gradle) | Apache-2.0 | Build only |
