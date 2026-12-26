#!/usr/bin/env bash
# Build "Open Skydive.app": a proper macOS app with its own Dock icon and its
# own entries under Privacy & Security (Screen Recording, Accessibility,
# Microphone), instead of borrowing your terminal's permissions.
set -euo pipefail
cd "$(dirname "$0")/.."

# OPEN_SKYDIVE_TEST=1: the app for scripts/screen-round.mjs. A script can say yes to it, so it has a name, an id and
# permissions of its own, and it is never installed.
# OPEN_SKYDIVE_TEST=mini: the same for another Mac that is only for tests, with another id and a certificate that asks
# nothing (make-signing-cert.sh "Open Skydive Test Signing"). Allow it nothing on the Mac that it is built on. It is in
# target/mini. OPEN_SKYDIVE_OUT: another folder for the app, to keep an older build beside it.
OUT="${OPEN_SKYDIVE_OUT:-target}"
if [ -n "${OPEN_SKYDIVE_TEST:-}" ]; then
  NAME="Open Skydive Test" ID="dev.openskydive.test"
  if [ "$OPEN_SKYDIVE_TEST" = mini ]; then
    ID="dev.openskydive.minitest" OPEN_SKYDIVE_SIGN="Open Skydive Test Signing" OUT=target/mini
  fi
  export CARGO_TARGET_DIR=target/test-app
  cargo build --release --features bench
else
  NAME="Open Skydive" ID="dev.openskydive.app"
  cargo build --release
fi
APP="$OUT/$NAME.app"
BIN="${CARGO_TARGET_DIR:-target}/release/open-skydive"
VERSION="$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)"

# Start from a clean bundle (only paths inside target/ are removed).
rm -rf -- "$APP" "target/OpenSkydive.iconset"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/open-skydive"

# Icon: render the 1024px PNG, then build an .icns with sips + iconutil.
ICONSET="target/OpenSkydive.iconset"
mkdir -p "$ICONSET"
"$BIN" --export-icon target/icon-1024.png >/dev/null
for s in 16 32 128 256 512; do
  sips -z "$s" "$s" target/icon-1024.png --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
  d=$((s * 2))
  sips -z "$d" "$d" target/icon-1024.png --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/AppIcon.icns"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>${NAME}</string>
  <key>CFBundleDisplayName</key><string>${NAME}</string>
  <key>CFBundleIdentifier</key><string>${ID}</string>
  <key>CFBundleExecutable</key><string>open-skydive</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundleVersion</key><string>${VERSION}</string>
  <key>LSMinimumSystemVersion</key><string>12.3</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSMicrophoneUsageDescription</key>
  <string>Open Skydive listens while you talk to it so it can start working right away.</string>
  <key>NSScreenCaptureUsageDescription</key>
  <string>Open Skydive watches a live feed of your screen so it can operate your computer for you.</string>
  <key>NSSpeechRecognitionUsageDescription</key>
  <string>Open Skydive turns what you say into text on this Mac, so you can talk to it.</string>
  <key>NSAppleEventsUsageDescription</key>
  <string>Open Skydive opens apps and links for you and, if you turn it on, reads where buttons are on a web page.</string>
</dict>
</plist>
PLIST

# Sign with the stable local identity (scripts/make-signing-cert.sh) so macOS
# keeps the permissions across rebuilds; fall back to an ad-hoc signature.
# The hardened runtime: no other program can put its code in the app and use its permissions.
# OPEN_SKYDIVE_SIGN: the signer, best by the SHA-1 of its certificate, for two can have one name. It signs with that one or
# the build stops, never ad hoc.
IDENTITY="${OPEN_SKYDIVE_SIGN:-Open Skydive Local Signing}"
sign() { codesign --force --options runtime --entitlements scripts/open-skydive.entitlements --sign "$1" "$APP"; }
if [ -n "${OPEN_SKYDIVE_SIGN:-}" ]; then
  sign "$IDENTITY"  # A named signer that fails (its key asks, and no one answers) stops the build.
  echo "Signed with $IDENTITY"
elif security find-certificate -c "$IDENTITY" >/dev/null 2>&1 && sign "$IDENTITY" 2>/dev/null; then
  echo "Signed with $IDENTITY"
else
  sign - 2>/dev/null || true
  echo "Signed ad-hoc (run scripts/make-signing-cert.sh to keep permissions across rebuilds)"
fi
echo "Built $APP"
[ -n "${OPEN_SKYDIVE_TEST:-}" ] || echo "Install with: cp -R \"$APP\" /Applications/"
