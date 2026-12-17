#!/bin/sh
# Сборка «Яндекс Музыка RS.app» для macOS: cargo build --release, значок icons/macos.png. Результат — target/macos/Яндекс Музыка RS.app.
set -eu
cd "$(dirname "$0")/.."
cargo build --release
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
NAME="Яндекс Музыка RS"
OUT=target/macos
APP="$OUT/$NAME.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp target/release/yamusic-rs "$APP/Contents/MacOS/yamusic-rs"

# Значок: icons/macos.png (1024, по сетке macOS; пересобирается из icons/macos.svg
# через tools/svg2png.swift), иначе app.svg через Quick Look; затем размеры и iconutil.
TMP=$(mktemp -d)
if [ -f icons/macos.svg ] && [ icons/macos.svg -nt icons/macos.png ]; then
  swift tools/svg2png.swift icons/macos.svg icons/macos.png
fi
if [ -f icons/macos.png ]; then
  SRC=icons/macos.png
else
  qlmanage -t -s 1024 -o "$TMP" icons/app.svg >/dev/null 2>&1 || true
  SRC="$TMP/app.svg.png"
  [ -f "$SRC" ] || SRC=packaging/icons/256.png
fi
ICONSET="$TMP/app.iconset"
mkdir "$ICONSET"
for s in 16 32 128 256 512; do
  sips -z $s $s "$SRC" --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
  sips -z $((s*2)) $((s*2)) "$SRC" --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/app.icns"
rm -rf "$TMP"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>$NAME</string>
  <key>CFBundleDisplayName</key><string>$NAME</string>
  <key>CFBundleIdentifier</key><string>io.github.yamusic-rs</string>
  <key>CFBundleExecutable</key><string>yamusic-rs</string>
  <key>CFBundleIconFile</key><string>app</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.music</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
</dict></plist>
PLIST

# Подпись. Keychain узнаёт приложение по подписи: с сертификатом Apple Development — по
# идентификатору и команде, и «Всегда разрешать» действует и на следующие сборки. Без
# сертификата остаётся ad-hoc-подпись компоновщика: она меняется с кодом, и после каждой
# сборки с новым кодом Keychain дважды спрашивает пароль. Бандл в этом случае не
# переподписываем, чтобы смена значка или Info.plist подпись не меняла.
# Сертификат можно задать явно: MACOS_SIGN_IDENTITY="Apple Development: …".
IDENTITY=${MACOS_SIGN_IDENTITY:-$(security find-identity -v -p codesigning 2>/dev/null \
  | sed -n 's/.*"\(Apple Development: .*\)"$/\1/p' | head -1)}
if [ -n "$IDENTITY" ]; then
  codesign --force --sign "$IDENTITY" --identifier io.github.yamusic-rs --timestamp=none "$APP"
  echo "подписано: $IDENTITY"
else
  echo "сертификата Apple Development нет — ad-hoc-подпись компоновщика"
fi
echo "$APP"
