#!/usr/bin/env bash
# Render the app icons from the SVG sources in crates/app/assets/icon with headless
# Chrome (SVG filters and gradients) and ImageMagick (resizing, .ico).
#   bradyteams.svg        edge to edge: in-app, Linux, Windows
#   bradyteams-macos.svg  Apple's icon grid with margin and shadow: the macOS bundle
set -euo pipefail
repoRoot="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
icons="$repoRoot/crates/app/assets/icon"
chrome="${CHROME:-/Applications/Google Chrome.app/Contents/MacOS/Google Chrome}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

render() {
  "$chrome" --headless=new --disable-gpu --hide-scrollbars \
    --default-background-color=00000000 --window-size=1024,1024 \
    --screenshot="$2" "file://$1" >/dev/null 2>&1
}

render "$icons/bradyteams.svg" "$work/flat.png"
render "$icons/bradyteams-macos.svg" "$icons/bradyteams-macos-1024.png"
magick "$work/flat.png" -strip "$icons/bradyteams-1024.png"
magick "$work/flat.png" -resize 256x256 -strip "$icons/bradyteams-256.png"
magick "$work/flat.png" -strip -define icon:auto-resize=256,128,64,48,32,24,16 "$icons/bradyteams.ico"
