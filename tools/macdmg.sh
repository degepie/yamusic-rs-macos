#!/bin/sh
# Образ .dmg для установки перетаскиванием: «Яндекс Музыка RS.app» и ярлык «Программы».
# Сначала собрать бандл: sh tools/macapp.sh. Результат: target/macos/yamusic-rs-macos-<арх>.dmg.
set -eu
cd "$(dirname "$0")/.."

NAME="Яндекс Музыка RS"
APP="target/macos/$NAME.app"
[ -d "$APP" ] || { echo "нет $APP — сначала sh tools/macapp.sh" >&2; exit 1; }
ARCH=$(lipo -archs "$APP/Contents/MacOS/yamusic-rs" | tr ' ' '-')
DMG="target/macos/yamusic-rs-macos-$ARCH.dmg"

STAGE=$(mktemp -d)
trap 'rm -rf "$STAGE"' EXIT
# ditto сохраняет подпись, права и симлинки бандла.
ditto "$APP" "$STAGE/$NAME.app"
ln -s /Applications "$STAGE/Программы"
rm -f "$DMG"
hdiutil create -quiet -volname "$NAME" -srcfolder "$STAGE" -fs HFS+ -format UDZO -imagekey zlib-level=9 "$DMG"
echo "$DMG"
