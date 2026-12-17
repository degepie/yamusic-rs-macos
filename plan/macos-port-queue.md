# Очередь переноса фич из macOS-форков в yamusic-rs-macos (ветка plus)

Составлено 17.12.2026 разведкой по GitHub (только чтение, `gh api` с b550). База сравнения: SpolzerMod/yamusic-rs main.
Код форков не копировался, ниже только описание и имена файлов. Все форки GPL-3.0, как и мы.

Состояние форков на момент разведки:

| Форк | База | Что за форк |
| --- | --- | --- |
| MrSomFeRGO/yamusic-rs-macos | апстрим 1.2.x, 9 коммитов | самый полный по macOS: светофор, NSPopover, Dock, Cmd, обновление ZIP с пином сертификата |
| Savvy08/yamusic-rs-macos | апстрим 1.2.1, 4 коммита | Metal, скруглённое окно, карточка-плеер в menu bar с настройкой режимов |
| M1kage-dev/yamusic-rs | апстрим 1.2.1, 34 коммита | автообновление из .dmg, универсальная сборка, CI-контракт; ближе всего к нашему слою (`src/platform/*`) |
| baksogen/yamusic-rs | апстрим 1.1.9, 58 коммитов | окно, Dock/Cmd+Q, Metal с автооткатом, нотаризация, на базе rnikitin |
| rnikitin/yamusic-rs | апстрим 1.0.2, 75 коммитов (старый моноблок, 260 коммитов позади) | первоисточник идей: светофор, перемотка, память; код не переносим напрямую |

Чего у нас нет (проверено по нашему дереву): нативного светофора (окно сейчас с `no-frame` и своими кнопками, см. `own-frame` в `ui/app.slint`),
Metal (в `src/main.rs` жёстко `skia-software`), обработки Dock/Cmd+Q, Cmd-шорткатов, самообновления на macOS
(`src/platform/update.rs` только Windows), universal-сборки (CI `plus.yml` собирает arm64 на intel-раннере), popover-плеера
(у нас NSMenu), App Nap. Уже есть и совпадает с форками: Now Playing с обложкой и `positionTime`, медиаклавиши,
шаблонный значок статусбара, Discord по Unix-сокету, таймауты Ynison, LaunchAgent, один экземпляр.

Сложность: S до дня, M 1-3 дня, L неделя и больше. Колонка «Где»: форк, файлы.

## Очередь по ценности для пользователя

### 1. Нативный «светофор», прозрачный заголовок, скругление окна (M-L)
- Что видит пользователь: родные кнопки закрыть/свернуть/развернуть слева, контент заходит под заголовок, углы и тень как у системных окон, работает «зелёная кнопка» и системное изменение размера.
- Где: MrSom: `src/gui/shell.rs`, `src/platform/sys/macos.rs` (prepare, set_dark_titlebar), `ui/classic.slint`, `ui/classic_state.slint`, `ui/app.slint`. baksogen: `src/mac/window.rs` (restyle_window, place_traffic_lights), `ui/app.slint`. rnikitin: `src/mac.rs`. Savvy: `src/gui/shell.rs`, `src/main.rs`. M1kage: `src/gui/shell.rs`, `ui/*.slint`.
- Подход общий: Slint `no-frame: false` (winit decorations) плюс бит FullSizeContentView и прозрачный тайтлбар через objc2; радиус 24pt через приватный `_setCornerRadius:` с проверкой `respondsToSelector` (baksogen, rnikitin); отступ кнопок «как у Finder» (центры 26/49/72 pt от угла); у MrSom и baksogen шапки страниц и «Классика» сдвинуты под светофор через отдельное свойство высоты заголовка. У Savvy окно скруглено и прозрачно без своих кнопок.
- Риски: приватный API скругления (может исчезнуть в новых macOS, нужен фолбэк); конфликты с winit при пересборке маски (baksogen и rnikitin долго ловили циклы сброса: маску не форсировать, трогать только frame кнопок); кнопки теряются после выхода из fullscreen и при live resize; сдвиг вёрстки по всем страницам и «Классике»; мини-плеер без светофора. Новых крейтов немного: `objc2`, `objc2-app-kit` (у нас уже есть), у Savvy ещё `raw-window-handle`, `objc2-quartz-core`.
- Зависимости: даёт основу для пунктов 2, 3, 4.

### 2. Светофор после fullscreen, нативный fullscreen, тёмный заголовок (S-M)
- Что: после выхода из полноэкранного режима кнопки не пропадают; окно уважает системный fullscreen (Spaces), заголовок темы переключается вместе с темой приложения.
- Где: baksogen `src/mac/window.rs` (init_window_observers, on_exit_fullscreen); MrSom `src/platform/sys/macos.rs` (watch_native_fullscreen, set_dark_titlebar, is_maximized), свойство `native-fullscreen` в `ui/app.slint`.
- Риски: только вместе с пунктом 1; наблюдатель на NSWindowDidExitFullScreenNotification с небольшой задержкой (0.12 с у rnikitin) после winit.

### 3. Dock и завершение: возврат окна по клику на значок, Cmd+Q, выход из системы (M)
- Что: закрыли окно, музыка играет; клик по значку в Dock возвращает окно; Cmd+Q, «Завершить» в Dock и выход из системы закрывают приложение корректно с сохранением положения окна, без зависания.
- Где: baksogen `src/mac/app.rs` (applicationShouldHandleReopen, applicationShouldTerminate: NSTerminateLater); MrSom `src/platform/sys/macos.rs` (bind_application, reply_to_termination) и `src/gui/shell.rs` (скрытие окна через Slint, чтобы рендерер не умирал и окно открывалось заново).
- Риски: методы добавляются в делегат winit через рантайм objc (хрупко при обновлении winit); нужно скрывать окно через Slint, а не `orderOut`, иначе при повторном показе остаётся пустое окно (исправление MrSom).
- Нужно для popover-плеера (пункт 5).

### 4. Сочетания Cmd (S)
- Что: Cmd+F поиск, Cmd+W закрыть окно, Cmd+M свернуть, Cmd+, настройки, Cmd+Q выход; горячие клавиши плеера используют Cmd вместо Ctrl.
- Где: MrSom `src/gui/keys.rs` (mac_shortcut по физическим кодам клавиш, primary = SUPER, тест `command_shortcuts_use_physical_keys`). У нас SUPER в `keys.rs` пока только в тесте на «модификаторы не срабатывают».
- Риски: физические коды клавиш, чтобы работало в русской раскладке (у MrSom так); не перехватывать Cmd+C/V/A в полях ввода.
- Дополнительно S: Пробел как вторая клавиша паузы (baksogen `src/gui/keys.rs`; не перебивает пользовательские назначения).

### 5. Мини-плеер в строке меню: popover вместо NSMenu (L)
- Что: клик по значку открывает карточку под ним: обложка, прогресс с перемоткой, пауза/след/пред, лайк, громкость; у Savvy карточка тонируется цветом обложки. Режим значка в настройках: только при сворачивании, всегда, выключен (блок «macOS» в настройках).
- Где: MrSom `src/platform/menubar.rs` (722 строки, чистый AppKit: NSPopover, NSTrackingArea, свои ползунки, закрытие по клику вовне); Savvy `src/platform/menubar.rs` (184 строки, значок и позиция клика) + карточка нарисована в Slint (`ui/app.slint`, `ui/account.slint`, событие TogglePopover(x, y)), шаблонная иконка `packaging/icons/menubar_template@2x.png`; baksogen `src/mac/menu.rs` (простое меню, как у нас).
- Риски: у MrSom больше кода и AppKit-зависимостей (набор features `objc2-app-kit` сильно шире); у Savvy карточка в Slint требует второго окна без рамки или оверлея и работы с координатами экрана. Оба варианта L; вариант Savvy проще визуально унифицировать с приложением, вариант MrSom не создаёт второе окно Slint и не будит рендерер.
- Зависимости: пункт 3 (жизненный цикл окна); у нас уже есть `statusbar.rs` с NSMenu, его можно оставить как правый клик.

### 6. Автообновление на macOS (M-L)
- Что: кнопка «Обновить» сама скачивает релиз, проверяет, заменяет .app и перезапускает; на Linux/Windows это уже есть, у нас на macOS ведёт на страницу релиза.
- Где: M1kage `src/platform/update_macos.rs` (.dmg: SHA-256, hdiutil attach, проверка подписи, маленький скрипт-заменитель с ожиданием pid, откат на старый бандл, если новый не стартовал), `crates/core/src/update.rs` (выбор ассета), `crates/core/src/data/assets.rs`; MrSom `src/platform/update.rs` (ZIP, SHA-256, замена на том же томе, закрепление отпечатка листового сертификата `SIGN_CERT_SHA256`, `codesign --verify`); baksogen: версии вида `+fork.N` в обновлялке.
- Риски: замена бандла возможна, только если папка записываема (иначе открывать страницу релиза); проверка подписи для Apple Development сертификата хрупка (срок жизни, смена команды); у MrSom пин сертификата означает, что каждая смена сертификата ломает цепочку обновлений; смена подписи сбрасывает ACL Keychain (запрос доступа к токену, об этом пишет baksogen); нужен ассет нужного вида в релизах (у нас в CI пока `yamusic-rs-macos-arm64.zip` и `.dmg`). Версия в формате с метаданными (`+upstream.A.B.C` у M1kage) требует числового `CFBundleVersion`.
- Рекомендация: брать схему M1kage (dmg уже собирается у нас) с откатом, а пин сертификата MrSom добавить опционально.

### 7. Universal-сборка (arm64 + x86_64) и CI (M)
- Что: один .dmg для Apple Silicon и Intel.
- Где: M1kage `.github/workflows/build.yml`, `tools/macos-app.sh`, `tests/ci_contract.rb` (тест договорённостей CI, таймауты на задания); baksogen `tools/make_app.sh`, `tools/make_dmg.sh`, шаг Ensure x86_64 target; MrSom `tools/macos.sh`, CI с `MACOSX_DEPLOYMENT_TARGET=12.0` и сборкой universal только на тегах; rnikitin `tools/make_app.sh`, `tools/release.sh`.
- Риски: два прогона cargo + lipo, skia-safe берёт готовые бинарники под обе цели, время CI растёт; у нас arm64-раннеры в дефиците (заметка в `plus.yml`), поэтому universal на intel-раннере с кросс-таргетом; Intel физически не проверен ни у кого (M1kage прямо пишет). Подпись Apple Development локально, в CI ad-hoc (M1kage отказался от сертификата в CI из-за зависаний связки ключей).

### 8. App Nap выключать при воспроизведении (S)
- Что: пока играет музыка и окно скрыто, система не усыпляет процесс; нет заиканий и обрывов звука в фоне.
- Где: MrSom `src/platform/sys/macos.rs` (set_app_nap_disabled: `NSProcessInfo.beginActivityWithOptions`, режим UserInitiatedAllowingIdleSystemSleep, то есть Mac по-прежнему может засыпать).
- Риски: нужно feature `NSProcessInfo` у objc2-foundation; вызывать на главном потоке, привязать к состоянию play/pause. Особенно полезно вместе с пунктами 3 и 5.

### 9. Metal-рендер с безопасным откатом (M)
- Что: плавные анимации на Retina (софтовый Skia захлёбывается на 2x при анимациях, пишет Savvy); цена по памяти 100-150 МБ (оценка baksogen).
- Где: Savvy `src/main.rs` (renderer "skia" вместо "skia-software" на macOS, атрибуты окна через `WindowAttributesExtMacOS`); baksogen `crates/core/src/config.rs` (поле `gpu`, метка `gpu-check`: если процесс не дожил до подтверждения после первого показа, в следующий раз поле `gpu` сбрасывается в false), настройка «Ускорение видеокартой»; MrSom: Metal только по `YAMUSIC_RENDERER=skia`.
- Риски: память против плавности (противоречит нашему «лёгкому» профилю); откат при падении драйвера обязателен; проверить, что feature `skia-safe` с `metal` подтягивается через slint (у Savvy Cargo тот же `renderer-skia`, без дополнительных фич).
- Рекомендация: опция в настройках, по умолчанию выключена, с gpu-check от baksogen.

### 10. Нативные диалоги выбора файлов/папок через NSOpenPanel (S-M)
- Что: родные панели вместо `osascript`, правильный стартовый каталог, фильтр по `public.audio`/расширениям, без запуска процесса.
- Где: MrSom `src/platform/sys/macos.rs` (pick: NSOpenPanel, setDirectoryURL, allowedFileTypes); M1kage (фильтр `public.audio` для загрузок); rnikitin (исправление: диалог папки открывался только при наличии стартовой папки).
- Риски: нужно main thread; features NSOpenPanel/NSSavePanel/NSURL; наш osascript-вариант работает, выигрыш скромный.

### 11. Перемотка и потоковое воспроизведение (L, сначала проверить)
- Что: мгновенная перемотка без щелчков и обрывов трека, ползунок не откатывается.
- Где: rnikitin `src/stream.rs` (HttpStream по Range), `src/player.rs`, `src/fade.rs` (микрофейд 10 мс), rodio 0.22 `with_coarse_seek`; baksogen `crates/core/src/player/engine/*` (отдельный поток Ynison, громкость пишется один раз после остановки ползунка).
- Риски: база rnikitin 1.0.2, апстрим с 1.1.3 переписал плеер потоковым; у нас rodio 0.20 (`crates/core/Cargo.toml`), coarse seek требует 0.22. Перед переносом измерить, воспроизводится ли проблема у нас; идея переносима, код нет.

### 12. Оптимизация памяти по плану M3-M9 (L, сначала замерить)
- Что: у rnikitin RSS лендинга 532 -> 193 МБ после аудита: cache-rendering-hint только для видимых карточек, весовой лимит кэша страниц, общий `Arc<Vec<Track>>` для списка, бюджет декодирования обложек, меньше шрифтов.
- Где: rnikitin `PLAN.md`, `plan/plan-memory-optimization.md`, `src/landing.rs`, `src/images.rs`.
- Риски: база 1.0.2; апстрим 1.1.10/1.2 уже сделал часть (скин шрифтов и обложек в Skia, ленивые обложки). Нужен собственный замер на 1.2.x до любых правок.

### 13. Мелочи для Now Playing и значка (S)
- Что: корректный `playbackState` и позиция при перемотке из Пункта управления; таймеры обновления в режимах NSRunLoopCommonModes/EventTracking, чтобы Now Playing не замирал, пока открыто меню; шаблонный монохромный значок.
- Где: baksogen `src/mac/media.rs` (финальное ревью: playbackState), MrSom `src/platform/nowplaying.rs` (NSTimer в common modes, очередь событий), Savvy `src/platform/now_playing.rs`.
- Риски: у нас реализация уже рабочая (`src/platform/nowplaying.rs`), это сверка поведения, не перенос.

### 14. Сборка и процессы (S)
- Что: проверка договорённостей CI тестом (M1kage `tests/ci_contract.rb`), таймауты на задания и шаги CI, нотаризация на тегах через App Store Connect API-ключ (baksogen `.github/workflows/build.yml`, секреты MACOS_CERT_P12, NOTARY_KEY_*), иконка Sequoia с Icon Composer (MrSom `packaging/macos/AppIcon.svg`, `Info.plist`).
- Риски: нотаризация требует платного Developer ID (у нас Apple Development, для личной раздачи не годится); пока не нужна, если ставим только на свои Mac.

## Что не переносить

- Токены в файле 0600 вместо связки ключей (M1kage с 1.0.5, MrSom): они ушли от Keychain из-за нестабильной подписи в CI и запросов доступа. У нас Keychain с entitlement работает, это шаг назад по безопасности.
- Ad-hoc подпись в CI как норма (M1kage): сбрасывает ACL связки ключей при каждой сборке.
- Моноблок rnikitin (`src/gui.rs`, `src/player.rs`): структура 1.0.2, несовместима с нашим workspace; брать только идеи.
- Ynison с таймаутами: уже есть у нас (`crates/core/src/api/ynison.rs`).

## Рекомендуемые первыми

1. Нативный светофор с прозрачным заголовком и скруглением (пункты 1 и 2): самое заметное отличие от других мак-приложений, остальной визуал строится на нём; брать за образец MrSom и baksogen (маска winit остаётся, трогать только frame кнопок).
2. Dock reopen и Cmd+Q с сохранением окна (пункт 3) вместе с Cmd-шорткатами (пункт 4): быстрые, закрывают ощущение «не мак-приложение», и предусловие для menu bar-режима.
3. Автообновление из .dmg с откатом (пункт 6, схема M1kage): у нас уже есть .dmg и SHA-256, без этого каждая сборка ставится руками.
4. App Nap off при воспроизведении (пункт 8): S по трудозатратам, убирает реальные обрывы звука при скрытом окне.
5. Popover-плеер в строке меню (пункт 5, вариант MrSom на чистом AppKit): самая «мак-овая» фича, но L; идёт пятой, потому что зависит от пунктов 3 и 8. Universal-сборка (пункт 7) вставляется третьей-четвёртой, если нужна поддержка Intel.

## Что не удалось проверить

- Ни один из форков не собирался и не запускался: выводы из README, коммитов, списка файлов, заголовков и сигнатур функций.
- Intel-срез и поведение на macOS 11-14: у форков заявлено, подтверждения нет (M1kage проверял на macOS 27.2.1 arm64).
- Размер выигрыша Metal и память после аудита rnikitin на актуальной базе 1.2.x: цифры взяты из их README и планов.
- Запрос доступа к Keychain после смены подписи (baksogen) подтверждён только их текстом.
