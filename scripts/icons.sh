#!/bin/sh
# Renders every icon from assets/icon.svg: the settings app's icons (window, taskbar, installer, packages) and the
# tray icon both overlays embed (raw 32x32 RGBA, assets/tray-32.rgba). Needs resvg and ImageMagick; run from anywhere.
set -e
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
resvg -w 1024 -h 1024 assets/icon.svg "$tmp/icon.png"
(cd settings && npx tauri icon "$tmp/icon.png" -o src-tauri/icons >/dev/null)
rm -rf settings/src-tauri/icons/android settings/src-tauri/icons/ios settings/src-tauri/icons/64x64.png # unused
resvg -w 32 -h 32 assets/icon.svg "$tmp/tray.png"
magick "$tmp/tray.png" -depth 8 rgba:assets/tray-32.rgba
echo "icons written"
