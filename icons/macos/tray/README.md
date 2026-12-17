# Иконка строки меню macOS (yamusic-rs)

Template image: только чёрный цвет и альфа. macOS сама перекрашивает её
под светлую и тёмную строку меню, под выделение и под «тонированный» режим.
Имя должно заканчиваться на `Template`, иначе система не будет её перекрашивать.

- `outline/` — основной вариант: кольцо шестерёнки и звезда.
- `filled/` — сплошная шестерёнка со звездой‑прорезью
  (можно использовать как состояние «играет»).

Размер — 22×22 pt: файлы `trayTemplate.png` (22 px) и `trayTemplate@2x.png` (44 px).
Версия 1x отрисована отдельно, под пиксельную сетку: 12 зубцов, лучи по осям.
`trayTemplate.pdf` — вектор, если нужен один файл на все масштабы
(на мониторах 1x выглядит мягче, чем PNG).

## crate `tray-icon`

```rust
let img = image::load_from_memory(include_bytes!("../icons/macos/trayTemplate@2x.png"))?.into_rgba8();
let (w, h) = img.dimensions();
let icon = tray_icon::Icon::from_rgba(img.into_raw(), w, h)?;
let tray = tray_icon::TrayIconBuilder::new()
    .with_icon(icon)
    .with_icon_as_template(true) // ключевое: перекраска под тему
    .build()?;
```

## AppKit напрямую (objc2)

`NSImage::imageNamed("trayTemplate")` из `Contents/Resources` сам подберёт @2x;
либо `image.setTemplate(true)` и `image.setSize(NSSize::new(22.0, 22.0))`.
