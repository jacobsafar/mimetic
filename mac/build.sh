#!/bin/bash
# Builds "Mimetic Drops.app" into mac/build and opens it. Needs the Xcode command line tools
# (xcode-select --install). The first launch asks for Accessibility so a drop can read which
# chat it landed on; without it you pick the thread from a list instead.
set -euo pipefail
cd "$(dirname "$0")"
APP="build/Mimetic Drops.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS"
cp MimeticDrops/Info.plist "$APP/Contents/Info.plist"
swiftc -O -swift-version 5 -target "$(uname -m)-apple-macos13.0" \
  MimeticDrops/main.swift -o "$APP/Contents/MacOS/MimeticDrops"
codesign --force --sign - "$APP" >/dev/null
echo "Built $PWD/$APP"
if [[ "${1:-}" != "--no-open" ]]; then
  pkill -x MimeticDrops 2>/dev/null || true
  open "$APP"
fi
