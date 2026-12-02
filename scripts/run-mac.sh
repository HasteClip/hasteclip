#!/bin/bash
# macOS: run a build from source as an app of its own, "HasteClip Dev", so
# macOS asks about it (not about the terminal it was started from) for
# Screen Recording, Input Monitoring, the microphone and the camera, and
# keeps what it's allowed from one build to the next.
#
# macOS ties those permissions to an app: its bundle id and the certificate
# it's signed with. A plain `cargo run` isn't an app, so it gets the
# permissions of the app it was started from (your terminal, your editor).
# And a build signed ad hoc is a new app every time it's built. So the build
# goes in `target/<profile>/HasteClip Dev.app`, with a bundle id of its own
# (apart from the installed HasteClip's), signed with a certificate that
# stays the same:
#
#   1. HASTECLIP_SIGN_IDENTITY, if set (any name `security find-identity -v
#      -p codesigning` lists),
#   2. else a "HasteClip" certificate, if it's in your keychain,
#   3. else your "Apple Development" one (Xcode makes it, free),
#   4. else ad hoc: it runs, but has to be allowed again after every build.
#
# It's started through macOS (`open`), which makes it an app of its own. What
# it prints comes here, and this waits until it quits (quit it as you would
# the app; Ctrl-C here leaves it running).
#
#   scripts/run-mac.sh [--release] [-- arguments for the app]
#
# HASTECLIP_* and RUST_* variables are passed on to it, and PATH (for ffmpeg).
set -euo pipefail
cd "$(dirname "$0")/.."

profile=debug
build=(cargo build -p hasteclip)
args=()
while [ $# -gt 0 ]; do
    case "$1" in
        --release) profile=release; build+=(--release) ;;
        --) shift; args=("$@"); break ;;
        *) echo "usage: scripts/run-mac.sh [--release] [-- arguments for the app]" >&2; exit 2 ;;
    esac
    shift
done

"${build[@]}"

app="target/$profile/HasteClip Dev.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
# A clone, not a copy, where the disk can (APFS): instant, and no more room.
rm -f "$app/Contents/MacOS/hasteclip"
cp -c "target/$profile/hasteclip" "$app/Contents/MacOS/hasteclip" 2>/dev/null || cp "target/$profile/hasteclip" "$app/Contents/MacOS/hasteclip"
cp crates/app/assets/hasteclip.icns "$app/Contents/Resources/"
cat > "$app/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>HasteClip Dev</string>
    <key>CFBundleDisplayName</key><string>HasteClip Dev</string>
    <key>CFBundleIdentifier</key><string>io.github.kaillr.HasteClip.dev</string>
    <key>CFBundleExecutable</key><string>hasteclip</string>
    <key>CFBundleIconFile</key><string>hasteclip</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>0.0.0</string>
    <key>CFBundleVersion</key><string>0.0.0</string>
    <key>LSMinimumSystemVersion</key><string>13.0</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSMicrophoneUsageDescription</key><string>HasteClip records your microphone into your clips when you add it as a source.</string>
    <key>NSCameraUsageDescription</key><string>HasteClip puts your webcam into your clips when you turn it on.</string>
</dict>
</plist>
PLIST

identities="$(security find-identity -v -p codesigning 2>/dev/null || true)"
sign="${HASTECLIP_SIGN_IDENTITY:-}"
[ -n "$sign" ] || sign="$(awk -F'"' '$2 == "HasteClip" {print $2; exit}' <<<"$identities")"
[ -n "$sign" ] || sign="$(awk -F'"' '$2 ~ /^Apple Development/ {print $2; exit}' <<<"$identities")"
if [ -z "$sign" ]; then
    sign=-
    echo "run-mac: no certificate to sign with, so ad hoc: macOS asks again after every build (see the top of this script)" >&2
fi
codesign --force --sign "$sign" "$app" 2>&1 | grep -v "replacing existing signature" >&2 || true
codesign --verify --strict "$app"
if [ "$sign" = - ]; then echo "run-mac: $app, signed ad hoc" >&2; else echo "run-mac: $app, signed by $sign" >&2; fi

env=(--env "PATH=$PATH")
while IFS='=' read -r name _; do
    case "$name" in HASTECLIP_*|RUST_*) env+=(--env "$name=${!name}") ;; esac
done < <(env)
out="$(tty 2>/dev/null || true)"
[ -n "$out" ] && [ "$out" != "not a tty" ] || out=/dev/null
open -W -n "${env[@]}" --stdout "$out" --stderr "$out" "$app" ${args[@]+--args "${args[@]}"}
