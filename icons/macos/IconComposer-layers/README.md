# Слои для Icon Composer (macOS 26+)

Плоские слои на холсте 1024 без полей: форму и маску задаёт Icon Composer.

1. Откройте Icon Composer и создайте новую иконку.
2. Background → Gradient: сверху `#46464E`, снизу `#141417`.
   Тёмный режим можно оставить тем же.
3. Перетащите `1-gear.svg`, затем `2-star.svg`; звезда должна быть сверху.
   Каждый слой лучше положить в свою группу, тогда у стекла будет глубина.
4. Liquid Glass: включено у обеих групп. Specular включён.
   Shadow: Chromatic. Translucency у шестерёнки около 10–20%.
5. Сохраните `AppIcon.icon`, добавьте его в Xcode-проект
   и укажите в Target → General → App Icon.

Шестерёнка — логотип Rust (Rust Foundation, CC-BY 4.0).
`AppIcon.icns` в корне архива — готовая отрисовка для сборок без Xcode
(cargo-bundle и т. п.) и для старых версий macOS.
