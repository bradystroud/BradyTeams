#!/usr/bin/env bash
# Build a macOS binary from a crate, Apple Silicon (arm64) by default. Needs Xcode CLT and rustup.
# MACOS_TARGET=x86_64-apple-darwin builds for Intel Macs instead.
# Wraps it in a .app bundle (icon, Info.plist) and zips that for distribution.
# The published artifact is the `.app` zip. A Developer ID signed app replaces its whole
# bundle from that zip (crates/app-base/src/mac_update.rs), never a Mach-O inside it.
#
# Optional signing / notarization when Apple credentials are present:
#   MACOS_CODESIGN_IDENTITY   e.g. "Developer ID Application: …"
#   MACOS_NOTARY_PROFILE      notarytool keychain profile (from `xcrun notarytool store-credentials`)
#   NOTARY_API_KEY_PATH, NOTARY_API_KEY_ID, NOTARY_API_ISSUER
#                             an App Store Connect API key instead of the profile (CI uses this)
#   BRADYTEAMS_VERSION        the version Info.plist carries, instead of Cargo.toml's
# Without those env vars the .app is ad-hoc signed (fine for local / internal RC).
#
# Usage: scripts/build-macos.sh [crate-dir, default crates/app] [binary-or-example-name, default: the crate's only binary]
set -euo pipefail
repoRoot="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
crateDir="$(realpath "${1:-$repoRoot/crates/app}")"
binaryName="${2:-}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$repoRoot/target}"
# Keep in sync with .cargo/config.toml. macOS 14 is the minimum: screen and
# window sharing use SCContentSharingPicker. Info.plist's LSMinimumSystemVersion uses it.
deploymentTarget="${MACOSX_DEPLOYMENT_TARGET:-14.0}"
case "$deploymentTarget" in
  *.*.*) deploymentTarget="${deploymentTarget%.0}" ;;
  *.*) ;;
  *) deploymentTarget="$deploymentTarget.0" ;;
esac
deploymentMajor="${deploymentTarget%%.*}"
if ! [[ "$deploymentMajor" =~ ^[0-9]+$ ]] || [ "$deploymentMajor" -lt 14 ]; then
  echo "error: MACOSX_DEPLOYMENT_TARGET=$deploymentTarget, the app needs macOS 14.0 or later" >&2
  exit 1
fi
export MACOSX_DEPLOYMENT_TARGET="$deploymentTarget"
export PATH="$HOME/.cargo/bin:$PATH"
entitlements="$repoRoot/scripts/macos/RustyTeams.entitlements"
target="${MACOS_TARGET:-aarch64-apple-darwin}"
case "$target" in
  aarch64-apple-darwin) machoArch="arm64" ;;
  x86_64-apple-darwin) machoArch="x86_64" ;;
  *) echo "error: MACOS_TARGET=$target, expected aarch64-apple-darwin or x86_64-apple-darwin" >&2; exit 1 ;;
esac

if ! command -v rustup >/dev/null 2>&1; then
  echo "error: rustup is required to add the Rust target for $target. Install it from https://rustup.rs/ and retry." >&2
  exit 1
fi
rustup target add "$target" >/dev/null

buildArguments=(build --release --locked)
slicePathInTarget="release"
if [ -n "$binaryName" ] && [ -f "$crateDir/examples/$binaryName.rs" ]; then
  buildArguments+=(--example "$binaryName")
  slicePathInTarget="release/examples"
elif [ -n "$binaryName" ]; then
  buildArguments+=(--bin "$binaryName")
fi

(cd "$crateDir" && cargo "${buildArguments[@]}" --target "$target")

sliceDirectory="$CARGO_TARGET_DIR/$target/$slicePathInTarget"
if [ -n "$binaryName" ]; then
  output="$sliceDirectory/$binaryName"
else
  candidates=("$sliceDirectory"/*)
  [ "${#candidates[@]}" -eq 1 ] && [ -f "${candidates[0]}" ] ||
    { echo "more than one binary in $sliceDirectory, pass the name" >&2; exit 1; }
  output="${candidates[0]}"
fi

minos="$(vtool -arch "$machoArch" -show-build "$output" | awk '$1 == "minos" { print $2 }')"
if [ "$minos" != "$MACOSX_DEPLOYMENT_TARGET" ]; then
  echo "error: $machoArch binary targets macOS ${minos:-unknown}, expected $MACOSX_DEPLOYMENT_TARGET" >&2
  exit 1
fi

outputDirectory="$CARGO_TARGET_DIR/$target/release"
mkdir -p "$outputDirectory"

# Wrap the binary in a .app so Finder and the Dock treat it as an application:
# double-clickable, with the icon, and with the camera / microphone / screen
# permission prompts (macOS keys those off the bundle, not a bare binary).
# The Bluetooth key is for the sign-in browser: it runs as our child process
# (detach() only sets a process group, which does not change that), so macOS
# charges its privacy requests to this bundle. Without the key, a passkey
# sign-in (phone over Bluetooth) makes TCC abort the browser.
app="$outputDirectory/BradyTeams.app"
binary="$(basename "$output")"
version="${BRADYTEAMS_VERSION:-$(sed -n 's/^version = "\(.*\)"/\1/p' "$repoRoot/Cargo.toml" | head -1)}"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$output" "$app/Contents/MacOS/$binary"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>BradyTeams</string>
    <key>CFBundleDisplayName</key>
    <string>BradyTeams</string>
    <key>CFBundleIdentifier</key>
    <string>dev.stroud.bradyteams</string>
    <key>CFBundleExecutable</key>
    <string>$binary</string>
    <key>CFBundleIconFile</key>
    <string>icon</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>$version</string>
    <key>CFBundleVersion</key>
    <string>$version</string>
    <key>LSMinimumSystemVersion</key>
    <string>$MACOSX_DEPLOYMENT_TARGET</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSMicrophoneUsageDescription</key>
    <string>BradyTeams uses your microphone for calls.</string>
    <key>NSCameraUsageDescription</key>
    <string>BradyTeams uses your camera for video calls.</string>
    <key>NSScreenCaptureUsageDescription</key>
    <string>BradyTeams shares your screen in meetings.</string>
    <key>NSBluetoothAlwaysUsageDescription</key>
    <string>BradyTeams' sign-in browser uses Bluetooth to reach your phone when you sign in with a passkey.</string>
</dict>
</plist>
PLIST

# The same icon the Windows exe embeds (assets/icon/app.rc); iconutil compiles
# whatever sizes the set has, all downscaled from the 1024px original with the
# margin Apple's icon grid expects (the other platforms get it edge to edge).
iconset="$(mktemp -d)/teams.iconset"
mkdir -p "$iconset"
png="$repoRoot/crates/app/assets/icon/bradyteams-macos-1024.png"
for size in 16 32 64 128 256 512 1024; do
  sips -z "$size" "$size" "$png" --out "$iconset/icon_${size}x${size}.png" >/dev/null
done
cp "$iconset/icon_32x32.png" "$iconset/icon_16x16@2x.png"
cp "$iconset/icon_64x64.png" "$iconset/icon_32x32@2x.png"
cp "$iconset/icon_256x256.png" "$iconset/icon_128x128@2x.png"
cp "$iconset/icon_512x512.png" "$iconset/icon_256x256@2x.png"
mv "$iconset/icon_1024x1024.png" "$iconset/icon_512x512@2x.png"
iconutil -c icns "$iconset" -o "$app/Contents/Resources/icon.icns"

# Developer ID signing when a certificate is configured in the build environment;
# otherwise ad-hoc sign the bundle so the CodeDirectory is bound to Info.plist
# (CFBundleIdentifier) instead of leaving the arm64 binary linker-signed (which
# breaks TCC matching on Apple Silicon).
if [ -n "${MACOS_CODESIGN_IDENTITY:-}" ]; then
  echo "codesign with $MACOS_CODESIGN_IDENTITY"
  codesign --force --options runtime --timestamp \
    --entitlements "$entitlements" \
    --sign "$MACOS_CODESIGN_IDENTITY" \
    "$app/Contents/MacOS/$binary"
  codesign --force --options runtime --timestamp \
    --entitlements "$entitlements" \
    --sign "$MACOS_CODESIGN_IDENTITY" \
    "$app"
  codesign --verify --deep --strict --verbose=2 "$app"
else
  echo "codesign ad-hoc (-)"
  codesign --force --sign - "$app"
  codesign --verify --deep --strict --verbose=2 "$app"
fi

# ditto keeps the bundle intact (plain zip would not); the result is the .app release asset.
ditto -c -k --keepParent "$app" "$outputDirectory/teams-macos.zip"

notaryAuth=()
if [ -n "${NOTARY_API_KEY_PATH:-}" ] && [ -n "${NOTARY_API_KEY_ID:-}" ] && [ -n "${NOTARY_API_ISSUER:-}" ]; then
  notaryAuth=(--key "$NOTARY_API_KEY_PATH" --key-id "$NOTARY_API_KEY_ID" --issuer "$NOTARY_API_ISSUER")
elif [ -n "${MACOS_NOTARY_PROFILE:-}" ]; then
  notaryAuth=(--keychain-profile "$MACOS_NOTARY_PROFILE")
fi

if [ -n "${MACOS_CODESIGN_IDENTITY:-}" ] && [ "${#notaryAuth[@]}" -gt 0 ]; then
  echo "notarize"
  # `notarytool submit --wait` can exit 0 when Apple rejects the submission, so the status is read.
  notaryLog="$(mktemp)"
  xcrun notarytool submit "$outputDirectory/teams-macos.zip" "${notaryAuth[@]}" --wait | tee "$notaryLog"
  submission="$(awk '$1 == "id:" { print $2; exit }' "$notaryLog")"
  status="$(awk '$1 == "status:" { value = $2 } END { print value }' "$notaryLog")"
  rm -f "$notaryLog"
  if [ "$status" != "Accepted" ]; then
    echo "error: notarization status ${status:-unknown}" >&2
    [ -n "$submission" ] && xcrun notarytool log "$submission" "${notaryAuth[@]}" >&2 || true
    exit 1
  fi
  xcrun stapler staple "$app"
  spctl --assess --type execute -vv "$app"
  # Re-zip after staple so the published .app zip carries the ticket.
  ditto -c -k --keepParent "$app" "$outputDirectory/teams-macos.zip"
fi

file "$output"
ls -la "$output" "$app/Contents/MacOS/$binary" \
  "$outputDirectory/teams-macos.zip"
