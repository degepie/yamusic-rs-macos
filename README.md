<div align="center">

<img src="docs/logo.png" width="112" height="112" alt="">

# Яндекс Музыка RS для macOS

Неофициальный клиент Яндекс Музыки для Mac: тот же интерфейс, что у официального приложения,
но в одном .app на 28 МБ на Rust вместо Electron — около 76 МБ памяти в Мониторинге системы.

**Русский** · [English](README.en.md)

Форк [SpolzerMod/yamusic-rs](https://github.com/SpolzerMod/yamusic-rs) с приложением для macOS на Apple Silicon:
родные кнопки окна и Dock, меню в строке меню, медиаклавиши, «Сейчас играет», токены в Keychain. Заодно — фикс зависания окна на Linux/Wayland.
Всё остальное — как в оригинале, форк сверяется с ним каждую ночь.

[![сборка](https://img.shields.io/github/actions/workflow/status/degepie/yamusic-rs-macos/plus.yml?branch=plus&label=%D1%81%D0%B1%D0%BE%D1%80%D0%BA%D0%B0&labelColor=1c1c1f)](https://github.com/degepie/yamusic-rs-macos/actions/workflows/plus.yml)
[![compat](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2Fdegepie%2Fyamusic-rs-macos%2Fbadges%2Fcompat.json&labelColor=1c1c1f)](https://github.com/degepie/yamusic-rs-macos/compare/plus...SpolzerMod:yamusic-rs:main)
[![fresh](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2Fdegepie%2Fyamusic-rs-macos%2Fbadges%2Fbuild.json&labelColor=1c1c1f)](https://github.com/degepie/yamusic-rs-macos/releases/tag/nightly)
[![оригинал](https://img.shields.io/badge/%D0%BE%D1%80%D0%B8%D0%B3%D0%B8%D0%BD%D0%B0%D0%BB-SpolzerMod%2Fyamusic--rs-2b2b30?labelColor=1c1c1f&logo=github)](https://github.com/SpolzerMod/yamusic-rs)

<a href="https://github.com/degepie/yamusic-rs-macos/releases/download/nightly/yamusic-rs-macos-arm64.dmg"><img height="40" alt="macOS" src="https://img.shields.io/badge/macOS-%D1%81%D0%BA%D0%B0%D1%87%D0%B0%D1%82%D1%8C%20.dmg-ffd60a?style=for-the-badge&logo=apple&logoColor=white&labelColor=1c1c1f"></a>&nbsp;
<a href="https://github.com/degepie/yamusic-rs-macos/releases/download/nightly/yamusic-rs-x86_64.AppImage"><img height="40" alt="Linux AppImage" src="https://img.shields.io/badge/Linux-AppImage%20%C2%B7%20Wayland--%D1%84%D0%B8%D0%BA%D1%81-ffd60a?style=for-the-badge&logo=linux&logoColor=white&labelColor=1c1c1f"></a>&nbsp;
<a href="https://github.com/SpolzerMod/yamusic-rs/releases/latest"><img height="40" alt="Windows, Android" src="https://img.shields.io/badge/Windows%20%C2%B7%20Android-%D1%83%20%D0%BE%D1%80%D0%B8%D0%B3%D0%B8%D0%BD%D0%B0%D0%BB%D0%B0-ffd60a?style=for-the-badge&logo=github&logoColor=white&labelColor=1c1c1f"></a>

<br><br>

<img src="docs/compare.gif" width="100%" alt="Шторка: слева официальное приложение, справа Яндекс Музыка RS. Страницы альбома и исполнителя в светлой и тёмной теме">

<sub>Слева официальное приложение, справа RS. Аккаунт, страница и момент одни и те же.</sub>

</div>

<br>

Официальная Яндекс Музыка для компьютера — это сайт внутри Electron: семь процессов и около 850 МБ
памяти. RS повторяет её до пикселя, с теми же шрифтами, цветами и страницами, но написана на Rust
и рисует окно сама. Один файл, один процесс, 64 МБ. Есть сборки для Windows, Linux и Android.

Проект неофициальный и с Яндексом не связан. Нужен ваш аккаунт Яндекса, а для полных треков — Плюс,
как и в официальном приложении. Интерфейс на русском, английском, узбекском или казахском, тоже как
в официальном приложении.

## Что умеет

Всё, к чему вы привыкли в официальном приложении: «Моя волна», коллекция, поиск, подкасты и книги,
текст песни, эквалайзер, мини-плеер. Плюс то, чего там нет:

- классическое оформление, как в старом приложении из Microsoft Store, со своим «Радио»;
- скачивание треков в обычные файлы с обложкой и тегами, по папкам «Исполнитель/Альбом»;
- режим «Лёгкий» без анимаций;
- статус «Слушает …» в Discord.

<img src="docs/lyrics.gif" width="100%" alt="Полноэкранный плеер RS: обложка слева, справа текст песни прокручивается вместе с треком">

## Сколько весит

| Windows | Официальное | RS |
| :--- | ---: | ---: |
| Память | 852 МБ | **64 МБ** |
| Процессы | 7 | **1** |
| Размер на диске | 356 МБ | **26 МБ** |
| Процессор | 2,9% | **0,4%** |

| Android | Официальное | RS |
| :--- | ---: | ---: |
| Размер APK | 59 МБ | **12,5 МБ** |
| Память | ~235 МБ | **~100 МБ** |
| Процессор в фоне | 15–26% | **2%** |

<details>
<summary><b>Как мерили</b></summary>

<br>

<img src="docs/live.gif" width="100%" alt="Графики памяти и процессора за 50 секунд. Официальное приложение держится около 800–850 МБ, RS — около 60 МБ. Процессор в среднем 2,9% против 0,4%">

Оба приложения по очереди проходят один сценарий, клики идут по таймеру: запуск, на 10-й секунде
«Для вас и Тренды» с прокруткой, на 24-й включается трек, на 32-й полноэкранный плеер с текстом.
Каждые полсекунды снимаются Private Bytes и процессорное время всех процессов приложения, память
в таблице — в конце сценария. Размер — папка установленного оригинала против одного `yamusic-rs.exe`.

Windows 11, Core i3-13100, 2560×1440 с масштабом 125%, окно 1280×800. Android — эмулятор
с Android 15, музыка играет в фоне. На вашем железе цифры будут другими, но разница того же порядка.

</details>

## Установка

### Windows

1. Скачайте [`yamusic-rs.exe`](https://github.com/SpolzerMod/yamusic-rs/releases/latest/download/yamusic-rs.exe)
   и положите в любую папку. Установщика нет, всё в одном файле.
2. Запустите. Приложение покажет код: введите его на [ya.ru/device](https://ya.ru/device)
   с компьютера или телефона.

У exe нет цифровой подписи, поэтому SmartScreen при первом запуске может сказать «Windows защитила
ваш компьютер». Нажмите «Подробнее» и «Выполнить в любом случае». Exe собирается на GitHub Actions
из исходников, как это проверить — [в вопросах](#как-проверить-что-exe-собран-из-этих-исходников).

<details>
<summary><b>Обновление и удаление</b></summary>

<br>

Приложение само проверяет новые версии. Кнопка «Обновить» скачивает новый exe, сверяет SHA-256
с релизом и перезапускается. Если папка закрыта для записи (например, `Program Files`), откроется
страница релиза, и файл можно заменить руками.

Чтобы удалить: выключите автозапуск в настройках, если включали, удалите `yamusic-rs.exe` и папку
`%APPDATA%\yamusic-rs` с настройками и кэшем. Скачанные треки лежат в `Музыка\Яндекс Музыка`.

</details>

### Linux

| Система | Файл | Установка |
| :--- | :--- | :--- |
| Debian, Ubuntu, Mint | `yamusic-rs_<версия>-1_amd64.deb` | `sudo apt install ./yamusic-rs_*.deb` |
| Fedora, openSUSE | `yamusic-rs-<версия>-1.x86_64.rpm` | `sudo dnf install ./yamusic-rs-*.rpm` |
| Arch | [`PKGBUILD`](packaging/aur/PKGBUILD) | `makepkg -si` |
| Любая другая | [`yamusic-rs-x86_64.AppImage`](https://github.com/SpolzerMod/yamusic-rs/releases/latest/download/yamusic-rs-x86_64.AppImage) | `chmod +x` и запустить |

Для ARM (Raspberry Pi 4/5, Asahi Linux) — те же файлы с `arm64` или `aarch64` в имени. В меню
приложение называется «Яндекс Музыка RS», вход так же по коду.

<details>
<summary><b>AppImage не запускается, обновление, удаление</b></summary>

<br>

Если AppImage пишет `Cannot mount AppImage`, поставьте `fuse3` или запускайте так:
`APPIMAGE_EXTRACT_AND_RUN=1 ./yamusic-rs-x86_64.AppImage`.

О новой версии приложение сообщит само, пакет ставится поверх старого той же командой.
Удаляется через `apt remove` или `dnf remove`. Настройки лежат в `~/.config/yamusic-rs`,
кэш в `~/.cache/yamusic-rs`, токен — в связке ключей под именем «Яндекс Музыка RS».

</details>

### Android

Скачайте [`yamusic-rs-arm64-v8a.apk`](https://github.com/SpolzerMod/yamusic-rs/releases/latest/download/yamusic-rs-arm64-v8a.apk)
на телефон, разрешите установку из браузера или файлового менеджера и войдите по коду на
[ya.ru/device](https://ya.ru/device). Музыка играет в фоне и управляется из шторки. Новую версию
приложение предложит в профиле, APK ставится поверх с сохранением входа и настроек.

### macOS

Скачайте [`yamusic-rs-macos-arm64.dmg`](https://github.com/degepie/yamusic-rs-macos/releases/download/nightly/yamusic-rs-macos-arm64.dmg) (Apple Silicon, macOS 11+),
откройте и перетащите «Яндекс Музыка RS» в «Программы» (есть и [`.zip`](https://github.com/degepie/yamusic-rs-macos/releases/download/nightly/yamusic-rs-macos-arm64.zip)). Сборка подписана ad-hoc, без нотаризации, поэтому
перед первым запуском снимите карантин:

```bash
xattr -dr com.apple.quarantine "/Applications/Яндекс Музыка RS.app"
```

Что есть именно на Mac:

- окно с родными кнопками («светофор») и прозрачным заголовком; закрытие прячет окно, клик по значку
  в Dock возвращает его, ⌘Q — выход;
- меню в строке меню: трек, обложка и управление, значок меняется на паузе и во время игры;
- медиаклавиши и «Сейчас играет» в пункте управления;
- токены в Keychain.

Замер на MacBook Air M1
(macOS 27.2): приложение занимает 28 МБ на диске, через 7 минут на главной — 76 МБ памяти (phys_footprint,
как в Мониторинге системы). Свежая сборка
каждого коммита ветки `plus` — в пререлизе [nightly](https://github.com/degepie/yamusic-rs-macos/releases/tag/nightly).
Собрать самому: `PROFILE=release sh tools/macapp.sh` (без `PROFILE` — быстрая пробная сборка), результат — `target/macos/Яндекс Музыка RS.app`.

## Где работает

| Система | |
| :--- | :--- |
| **Windows 11** x64 | Основная, проверяется каждая версия. |
| **Windows 10** x64 | Работает, регулярно не проверяется. Углы окна прямые. |
| **Linux** x86_64 и ARM64 | glibc 2.35+: Ubuntu 22.04+, Debian 12+, Mint 21+, Fedora, openSUSE, Arch. Wayland и X11. |
| **Android** 8+ | 64-битный ARM. |
| Аврора ОС | Неофициальная сборка от [danilvoe](https://github.com/danilvoe/yamusic-rs/releases), мы её не проверяем. |
| Windows на ARM | Должна работать через эмуляцию x64, не проверялась. |
| Windows 7 и 8.1 | Не поддерживается: текущий Rust под них не собирает. |
| macOS | 11+ на Apple Silicon — сборка этого форка, см. [macOS](#macos). |

Шрифты и иконки RS берёт из установленного официального приложения, а если его нет — один раз
скачивает с music.yandex.ru.

## Вопросы

#### Это безопасно? Куда уходит мой токен?

Пароль приложение не видит: вход идёт по коду через ya.ru/device. Токен хранится зашифрованным
(DPAPI на Windows, связка ключей на Linux, Keychain на macOS) и уходит только на `yandex.ru` и `yandex.net`. Ещё
приложение ходит на GitHub за обновлениями и в Discord на этом же компьютере, если включён статус.
Телеметрии нет. Подробности и как отозвать токен — в [SECURITY.md](SECURITY.md#как-устроена-защита).

#### Как проверить, что exe собран из этих исходников?

Релизы собирает GitHub Actions из кода тега, руками ничего не загружается. Хеши файлов напечатаны
в логе сборки (шаг «SHA-256») и совпадают с хешами в релизе. Сборка воспроизводимая: exe, бинарник
и `.deb` из одного кода получаются побайтно одинаковыми, так что можно сделать форк с именем
`yamusic-rs`, собрать тот же тег и сравнить. Хеш скачанного файла:

```powershell
Get-FileHash .\yamusic-rs.exe -Algorithm SHA256
```

#### Почему так мало памяти?

Оригинал — это сайт в Chromium с отдельными процессами под окно, страницу, видеокарту и звук.
RS — обычная программа: интерфейс на [Slint](https://slint.dev), рисует его [Skia](https://skia.org)
на процессоре. Видеокарта сделала бы прокрутку чуть дешевле, но один драйвер забирает 100–150 МБ.

#### Как включить классическое оформление?

«Настройки → Интерфейс → Классический». Вход, коллекция и настройки у обоих оформлений общие.

#### Можно запускать сразу в трее?

Да, `yamusic-rs.exe --tray`. Второй запуск не открывает вторую копию, а показывает уже открытое окно.

#### Что-то сломалось

Лог лежит в `%APPDATA%\yamusic-rs\log.txt`, на Linux в `~/.config/yamusic-rs/log.txt`. API Яндекса
неофициальный и иногда меняется. Откройте [issue](https://github.com/SpolzerMod/yamusic-rs/issues/new/choose),
форма подскажет, что приложить. Просто вопрос — в [обсуждения](https://github.com/SpolzerMod/yamusic-rs/discussions/categories/q-a).

## Как помочь

Ошибки, которые есть и в оригинале, лучше нести туда: [issues оригинала](https://github.com/SpolzerMod/yamusic-rs/issues/new/choose).
Здесь — только то, что касается macOS-сборки и фикса Wayland; правки для них присылайте pull request в ветку `plus`.

Оригинал бесплатный и без рекламы, автора можно поддержать по ссылке в [его README](https://github.com/SpolzerMod/yamusic-rs#как-помочь).

## Разработка

```bash
git clone https://github.com/degepie/yamusic-rs-macos
cd yamusic-rs-macos
cargo run-fast
```

Нужен Rust 1.95+, на Windows ещё Build Tools с C++, на Linux компилятор C и заголовки библиотек.
Подробно — в [CONTRIBUTING.md](CONTRIBUTING.md).

- `crates/core` — ядро без интерфейса: API Яндекса, плеер, звук, кэш и настройки;
- `src/` и `ui/` — окно для Windows, Linux и macOS;
- `android/` — оболочка для Android.

Интерфейс не рисовали на глаз: цвета и размеры сняты из CSS оригинала скриптами в `tools/`, новые
экраны сверяются с ним попиксельно. Как устроен код — в [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md),
правила для ИИ-агентов — в [AGENTS.md](AGENTS.md).

### Участники

Участники оригинала — на [странице проекта](https://github.com/SpolzerMod/yamusic-rs/graphs/contributors).

## Лицензия

Код под [GNU GPL 3.0](LICENSE): его можно использовать, менять и раздавать, но изменённая версия
должна выходить под той же лицензией и с исходниками. Copyright © 2026 Spolzer.

Шестерёнка в логотипе — логотип Rust от Rust Foundation, лицензия
[CC-BY 4.0](https://creativecommons.org/licenses/by/4.0/). Шрифты, иконки и словари Яндекса в репозиторий
не входят: RS берёт их с вашего компьютера или с music.yandex.ru.
