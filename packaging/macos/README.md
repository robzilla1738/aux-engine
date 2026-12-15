# Aux Engine Preview — macOS Packaging

Standalone macOS application bundle and compressed `.dmg` builder for **Aux Engine Preview** (`dev.auxengine.preview`).

- **App bundle builder**: `./packaging/macos/build-app.sh` builds release `ae-shell` and `ae-renderer`, generates `AuxEnginePreview.icns` + `Info.plist` + `Credits.html`, and produces `Aux Engine Preview.app` with an ad-hoc local signature.
- **DMG builder**: `./packaging/macos/build-dmg.sh` creates `out/Aux-Engine-Preview.dmg` (gitignored) containing `Aux Engine Preview.app`, `/Applications` symlink, and `README.txt`.
- **Standalone verification**: `./packaging/macos/verify-standalone.sh` mounts the `.dmg`, copies `Aux Engine Preview.app` into a clean temp directory outside the git checkout, verifies `Info.plist`, code signature, and bundled `ae-renderer`, and launches the app natively.
- **Native journeys smoke harness**: `./packaging/macos/native-journeys.py --binary <ae-shell> --shot-dir <dir> [--json-out <path>]` drives the First Five live web journeys (`withaux.com`, Wikipedia, Hacker News, `github.com/rust-lang/rust`, MDN) plus stuck-load Stop, failed-resource error page, and back-navigation checks using real native `RichEvent` input and live `WindowServer` screenshots.
