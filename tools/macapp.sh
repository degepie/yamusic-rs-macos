#!/bin/sh
# Сборка «Яндекс Музыка RS.app» для macOS, значок icons/macos/AppIcon.icns. Результат — target/macos/Яндекс Музыка RS.app.
# По умолчанию профиль fast (без LTO, пересборка за минуту) — для своих проверок.
# Релизная сборка (LTO, codegen-units=1, минуты на каждую правку) — PROFILE=release, так собирает CI.
set -eu
cd "$(dirname "$0")/.."
PROFILE=${PROFILE:-fast}
# FEATURES=ui-test — сборка для стенда: снимки и клики через tools/ui.py (SLINT_MCP_PORT).
cargo build --profile "$PROFILE" ${FEATURES:+--features "$FEATURES"}
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
NAME="Яндекс Музыка RS"
OUT=target/macos
APP="$OUT/$NAME.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
# CARGO_BUILD_TARGET (например aarch64-apple-darwin в CI на Intel-раннере) — бинарник в target/<цель>/<профиль>.
cp "target/${CARGO_BUILD_TARGET:+$CARGO_BUILD_TARGET/}$PROFILE/yamusic-rs" "$APP/Contents/MacOS/yamusic-rs"

# Значок: готовый icons/macos/AppIcon.icns (исходники и слои для Icon Composer — рядом).
cp icons/macos/AppIcon.icns "$APP/Contents/Resources/app.icns"
# Значок строки меню (шаблон: система сама перекрашивает): контур — пауза, сплошной — играет.
cp icons/macos/tray/outline/trayTemplate.png "$APP/Contents/Resources/trayTemplate.png"
cp icons/macos/tray/outline/trayTemplate@2x.png "$APP/Contents/Resources/trayTemplate@2x.png"
cp icons/macos/tray/filled/trayTemplate.png "$APP/Contents/Resources/trayPlayingTemplate.png"
cp icons/macos/tray/filled/trayTemplate@2x.png "$APP/Contents/Resources/trayPlayingTemplate@2x.png"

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
elif codesign -d "$APP/Contents/MacOS/yamusic-rs" 2>/dev/null; then
  echo "сертификата Apple Development нет — ad-hoc-подпись компоновщика"
else
  # Компоновщик подписывает сам только arm64; x86_64 подписываем так же, ad-hoc и один бинарник.
  codesign --sign - "$APP/Contents/MacOS/yamusic-rs"
  echo "сертификата Apple Development нет — ad-hoc-подпись бинарника"
fi
echo "$APP"
