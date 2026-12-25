#!/bin/bash
# Render every icon PNG and the .ico from the SVG sources in assets/icons/svg.
# Needs rsvg-convert (librsvg) and ImageMagick 7 (magick).
set -euo pipefail
cd "$(dirname "$0")/../assets/icons"
r() { rsvg-convert -w "$2" -h "$2" "svg/$1.svg" -o "$3"; }
# Up to 48 px the small variant (thicker strokes, no glow) reads better.
app() { if [ "$1" -le 48 ]; then r nyxov-icon-small "$1" "$2"; else r nyxov-icon "$1" "$2"; fi; }
for s in 16 32 48 64 128 256 512; do app "$s" "hicolor/${s}x${s}.png"; done
app 1024 nyxov-1024.png
for s in 16 20 22 24 28 32 40 48 64 512; do
  r nyxov-tray "$s" "tray/nyxov-tray-$s.png"
  r nyxov-tray-rec "$s" "tray/nyxov-tray-rec-$s.png"
done
tmp=$(mktemp -d)
# Windows takes 16, 24 and 32 px times the display scale (125 % to 300 %).
sizes=(16 20 24 28 30 32 36 40 48 60 64 72 96 128 256)
for s in "${sizes[@]}"; do app "$s" "$tmp/$s.png"; done
magick $(printf "$tmp/%s.png " "${sizes[@]}") nyxov.ico
rm -r "$tmp"
# Site and README.
r nyxov-icon 128 ../../site/icon.png
r nyxov-icon-small 64 ../../site/favicon.png
# Microsoft Store: each size that Windows asks for (tools/msix.ps1 indexes them).
store=../../packaging/windows/Assets
logo() { app "$2" "$store/$1.scale-$3.png"; }
for scale in 100 200 400; do
  logo Square44x44Logo $((44 * scale / 100)) $scale
  logo Square150x150Logo $((150 * scale / 100)) $scale
  logo StoreLogo $((50 * scale / 100)) $scale
done
for s in 16 20 24 30 32 36 40 48 64 96 256; do
  app "$s" "$store/Square44x44Logo.targetsize-$s.png"
  # The taskbar and the Start list draw no plate behind this one.
  cp "$store/Square44x44Logo.targetsize-$s.png" "$store/Square44x44Logo.targetsize-${s}_altform-unplated.png"
done
