#!/bin/sh
# Build Bya Mail.app (macOS bundle with the application icon) into
# target/release/Bya Mail.app.
#
# Target:
#   BYA_TARGET=TRIPLE       cross-build for that Rust target (e.g.
#                                x86_64-apple-darwin); the app then goes to
#                                target/TRIPLE/release/Bya Mail.app
#
# Signing:
#   default                      ad-hoc signature, for local use
#   BYA_SIGN_IDENTITY=ID    sign with that identity (e.g. "Developer ID
#                                Application: Name (TEAMID)") using the
#                                hardened runtime + secure timestamp, as
#                                notarization requires
#   BYA_SIGN_IDENTITY=-     ad-hoc, but with the hardened runtime (to
#                                test that the app runs under it)
#
# The bundle version is taken from the workspace Cargo.toml, so
# packaging/macos/Info.plist never needs a manual bump.
set -eu
cd "$(dirname "$0")/.."

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
[ -n "$VERSION" ] || { echo "error: no version in Cargo.toml" >&2; exit 1; }

if [ -n "${BYA_TARGET:-}" ]; then
    cargo build --release -p bya-gui --target "$BYA_TARGET"
    OUT_DIR="target/$BYA_TARGET/release"
else
    cargo build --release -p bya-gui
    OUT_DIR="target/release"
fi

APP="$OUT_DIR/Bya Mail.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$OUT_DIR/bya-gui" "$APP/Contents/MacOS/bya-gui"
cp crates/bya-gui/assets/icon.icns "$APP/Contents/Resources/icon.icns"
cp LICENSE NOTICE "$APP/Contents/Resources/"
cp packaging/macos/Info.plist "$APP/Contents/Info.plist"
plutil -replace CFBundleShortVersionString -string "$VERSION" "$APP/Contents/Info.plist"
plutil -replace CFBundleVersion -string "$VERSION" "$APP/Contents/Info.plist"
chmod +x "$APP/Contents/MacOS/bya-gui"

if [ -n "${BYA_SIGN_IDENTITY:-}" ]; then
    # Hardened runtime; the app needs no runtime exceptions (no JIT, no
    # unsigned libraries), so there is no entitlements file.
    # Ad-hoc signatures cannot carry a secure timestamp.
    if [ "$BYA_SIGN_IDENTITY" = "-" ]; then TS="--timestamp=none"; else TS="--timestamp"; fi
    codesign --force --options runtime "$TS" --sign "$BYA_SIGN_IDENTITY" "$APP"
    codesign --verify --strict --verbose=2 "$APP"
else
    codesign --force --sign - "$APP"
fi
touch "$APP"
echo "Built $APP ($VERSION)"
