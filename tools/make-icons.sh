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
for s in 16 22 24 32 48 64 512; do
  r nyxov-tray "$s" "tray/nyxov-tray-$s.png"
  r nyxov-tray-rec "$s" "tray/nyxov-tray-rec-$s.png"
done
tmp=$(mktemp -d)
for s in 16 24 32 48 64 128 256; do app "$s" "$tmp/$s.png"; done
magick "$tmp"/{16,24,32,48,64,128,256}.png nyxov.ico
rm -r "$tmp"
# Site and README.
r nyxov-icon 128 ../../site/icon.png
r nyxov-icon-small 64 ../../site/favicon.png
