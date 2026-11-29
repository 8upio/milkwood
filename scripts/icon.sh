#!/usr/bin/env bash
# Makes the app icons from apps/milkwood/assets/icon.svg: icon.icns for the
# macOS bundle and icon.png for the window. Run it after changing the SVG and
# commit the results. Needs rsvg-convert (librsvg) and, for the .icns, macOS.
set -euo pipefail

cd "$(dirname "$0")/../apps/milkwood/assets"
rsvg-convert -w 512 -h 512 icon.svg -o icon.png

set=$(mktemp -d)/icon.iconset
mkdir "$set"
for size in 16 32 128 256 512; do
    rsvg-convert -w $size -h $size icon.svg -o "$set/icon_${size}x${size}.png"
    rsvg-convert -w $((size * 2)) -h $((size * 2)) icon.svg -o "$set/icon_${size}x${size}@2x.png"
done
iconutil -c icns "$set" -o icon.icns
rm -r "$(dirname "$set")"
ls -l icon.icns icon.png
