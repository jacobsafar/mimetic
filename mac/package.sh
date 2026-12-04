#!/bin/bash
# Builds Mimetic.app (the menu-bar app with the watcher inside it) and Mimetic-<version>.dmg.
#
#   mac/package.sh            build the app and the .dmg into mac/build
#   mac/package.sh --open     ...and open the app
#
# Needs Xcode (or its command line tools) and Rust. Apple silicon only for now.
# Signing: with DEVELOPER_ID="Developer ID Application: Your Name (TEAMID)" the app and .dmg are
# signed with the hardened runtime; add NOTARY_PROFILE=<name> (made once with
# `xcrun notarytool store-credentials <name>`) to notarize and staple too. Without them the app is
# ad-hoc signed, and people open it the first time from System Settings > Privacy & Security.
set -euo pipefail
cd "$(dirname "$0")/.."
VERSION=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
BUILD=$(git rev-list --count HEAD 2>/dev/null || echo 1)
OUT=mac/build
APP="$OUT/Mimetic.app"

echo "• watcher (Rust)"
cargo build --release --quiet

echo "• app (Swift)"
rm -rf "$OUT"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
sed -e "s/__VERSION__/$VERSION/" -e "s/__BUILD__/$BUILD/" mac/MimeticDrops/Info.plist > "$APP/Contents/Info.plist"
swiftc -O -swift-version 5 -target arm64-apple-macos13.0 mac/MimeticDrops/main.swift -o "$APP/Contents/MacOS/MimeticApp"
cp target/release/mimetic "$APP/Contents/MacOS/mimetic"
strip -x "$APP/Contents/MacOS/mimetic" 2>/dev/null || true   # Apple strip; rustup's can fail without libLLVM

echo "• icon"
swift mac/make-icon.swift "$OUT/AppIcon.iconset"
iconutil -c icns -o "$APP/Contents/Resources/AppIcon.icns" "$OUT/AppIcon.iconset"

echo "• sign"
if [[ -n "${DEVELOPER_ID:-}" ]]; then
  codesign --force --options runtime --timestamp --sign "$DEVELOPER_ID" "$APP/Contents/MacOS/mimetic"
  codesign --force --options runtime --timestamp --sign "$DEVELOPER_ID" "$APP"
else
  # Sign with a local Apple Development cert when there is one: a stable identity means
  # macOS keeps the Accessibility permission across rebuilds. Ad-hoc otherwise.
  IDENT="$(security find-identity -v -p codesigning 2>/dev/null | awk -F'"' '/Apple Development/ {print $2; exit}')"
  IDENT="${IDENT:--}"
  echo "  identity: $IDENT"
  codesign --force --sign "$IDENT" "$APP/Contents/MacOS/mimetic"
  codesign --force --sign "$IDENT" "$APP"
fi
codesign --verify --strict "$APP"

echo "• dmg"
STAGE="$OUT/dmg"
mkdir -p "$STAGE"
cp -R "$APP" "$STAGE/"
ln -s /Applications "$STAGE/Applications"
DMG="$OUT/Mimetic-$VERSION.dmg"
hdiutil create -quiet -volname "Mimetic" -srcfolder "$STAGE" -ov -format UDZO "$DMG"
rm -rf "$STAGE"
if [[ -n "${DEVELOPER_ID:-}" ]]; then
  codesign --force --timestamp --sign "$DEVELOPER_ID" "$DMG"
  if [[ -n "${NOTARY_PROFILE:-}" ]]; then
    xcrun notarytool submit "$DMG" --keychain-profile "$NOTARY_PROFILE" --wait
    xcrun stapler staple "$DMG"
  fi
fi

echo "Built $PWD/$APP"
echo "Built $PWD/$DMG ($(du -h "$DMG" | cut -f1))"
if [[ "${1:-}" == "--open" ]]; then
  pkill -x MimeticApp 2>/dev/null || true
  open "$APP"
fi
