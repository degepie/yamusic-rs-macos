<div align="center">

<img src="docs/logo.png" width="112" height="112" alt="">

# Yandex Music RS for macOS

An unofficial Yandex Music app for Mac. The interface is the same as the official app,
only this is a normal program: one 28 MB .app, about 76 MB in Activity Monitor.

[Русский](README.md) · **English**

A fork of [SpolzerMod/yamusic-rs](https://github.com/SpolzerMod/yamusic-rs) for Apple Silicon.
On the Mac it has its own window with the traffic lights, a menu-bar extra, media keys and Now Playing,
and the login stays in Keychain. On Linux the window no longer freezes on Wayland.
Everything else follows upstream, checked against it every night.

[![build](https://img.shields.io/github/actions/workflow/status/degepie/yamusic-rs-macos/plus.yml?branch=plus&label=build&labelColor=1c1c1f)](https://github.com/degepie/yamusic-rs-macos/actions/workflows/plus.yml)
[![compat](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2Fdegepie%2Fyamusic-rs-macos%2Fbadges%2Fcompat.json&labelColor=1c1c1f)](https://github.com/degepie/yamusic-rs-macos/compare/plus...SpolzerMod:yamusic-rs:main)
[![fresh](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2Fdegepie%2Fyamusic-rs-macos%2Fbadges%2Fbuild.json&labelColor=1c1c1f)](https://github.com/degepie/yamusic-rs-macos/releases/tag/nightly)
[![upstream](https://img.shields.io/badge/upstream-SpolzerMod%2Fyamusic--rs-2b2b30?labelColor=1c1c1f&logo=github)](https://github.com/SpolzerMod/yamusic-rs)

<a href="https://github.com/degepie/yamusic-rs-macos/releases/download/nightly/yamusic-rs-macos-arm64.dmg"><img height="40" alt="macOS" src="https://img.shields.io/badge/macOS-download%20.dmg-ffd60a?style=for-the-badge&logo=apple&logoColor=white&labelColor=1c1c1f"></a>&nbsp;
<a href="https://github.com/degepie/yamusic-rs-macos/releases/download/nightly/yamusic-rs-x86_64.AppImage"><img height="40" alt="Linux AppImage" src="https://img.shields.io/badge/Linux-AppImage%20%C2%B7%20Wayland%20fix-ffd60a?style=for-the-badge&logo=linux&logoColor=white&labelColor=1c1c1f"></a>&nbsp;
<a href="https://github.com/SpolzerMod/yamusic-rs/releases/latest"><img height="40" alt="Windows, Android" src="https://img.shields.io/badge/Windows%20%C2%B7%20Android-from%20upstream-ffd60a?style=for-the-badge&logo=github&logoColor=white&labelColor=1c1c1f"></a>

<br><br>

<img src="docs/compare.gif" width="100%" alt="Slider: the official app on the left, Yandex Music RS on the right. Album and artist pages in light and dark themes">

<sub>Official app on the left, RS on the right. Same account, same page, same moment.</sub>

</div>

<br>

The official desktop app is a website inside Electron: seven processes and about 850 MB of memory.
RS draws the same pages itself, with the same fonts and colours. On Windows that is one file, one
process and 64 MB. The Linux and Android builds live upstream.

The project is not affiliated with Yandex. You need your account, and full tracks open with Plus,
as in the official app. The language is the same set: Russian, English, Uzbek or Kazakh.

## What it does

What you are used to is here too: My Wave, your collection, search, podcasts and audiobooks,
lyrics, the equalizer, the mini player. And a few things the official app does not have:

- the look of the old Microsoft Store app, with its own Radio;
- tracks download as ordinary files, with cover art and tags, into "Artist/Album" folders;
- a "Lite" mode when the animations get in the way;
- Discord can show "Listening to …".

<img src="docs/lyrics.gif" width="100%" alt="RS full-screen player: cover on the left, lyrics scrolling along with the track on the right">

## Numbers

| Windows | Official | RS |
| :--- | ---: | ---: |
| RAM | 852 MB | **64 MB** |
| Processes | 7 | **1** |
| Size on disk | 356 MB | **26 MB** |
| CPU | 2.9% | **0.4%** |

| Android | Official | RS |
| :--- | ---: | ---: |
| APK size | 59 MB | **12.5 MB** |
| RAM | ~235 MB | **~100 MB** |
| CPU in background | 15–26% | **2%** |

<details>
<summary><b>How it was measured</b></summary>

<br>

<img src="docs/live.gif" width="100%" alt="RAM and CPU over 50 seconds. The official app stays around 800–850 MB, RS around 60 MB. CPU averages 2.9% vs 0.4%">

Both apps run the same scripted scenario one after another: launch, For You and Trends with
scrolling at 10 s, a track at 24 s, the full-screen player with lyrics at 32 s. Private Bytes and
CPU time of all the app's processes are sampled every half second; RAM in the table is at the end.
Size is the installed official app folder against one `yamusic-rs.exe`.

Windows 11, Core i3-13100, 2560×1440 at 125%, window 1280×800. Android is an Android 15 emulator
playing in the background. Your numbers will differ, the gap stays about the same.

</details>

## Install

### Windows

1. Download [`yamusic-rs.exe`](https://github.com/SpolzerMod/yamusic-rs/releases/latest/download/yamusic-rs.exe)
   and put it in any folder. There is no installer, it's all one file.
2. Run it. The app shows a code: enter it at [ya.ru/device](https://ya.ru/device) from any device.

The exe isn't signed, so SmartScreen may say "Windows protected your PC" on first launch. Click
"More info", then "Run anyway". The exe is built by GitHub Actions from source, see
[how to check](#how-do-i-check-the-exe-was-built-from-this-source).

<details>
<summary><b>Updating and uninstalling</b></summary>

<br>

The app checks for new versions itself. The "Update" button downloads the new exe, checks its
SHA-256 against the release and restarts. If the folder isn't writable (like `Program Files`), it
opens the release page and you replace the file by hand.

To uninstall: turn off autostart in the settings if you enabled it, delete `yamusic-rs.exe` and the
`%APPDATA%\yamusic-rs` folder with settings and cache. Downloaded tracks are in `Music\Яндекс Музыка`.

</details>

### Linux

| System | File | Install |
| :--- | :--- | :--- |
| Debian, Ubuntu, Mint | `yamusic-rs_<version>-1_amd64.deb` | `sudo apt install ./yamusic-rs_*.deb` |
| Fedora, openSUSE | `yamusic-rs-<version>-1.x86_64.rpm` | `sudo dnf install ./yamusic-rs-*.rpm` |
| Arch | [`PKGBUILD`](packaging/aur/PKGBUILD) | `makepkg -si` |
| Anything else | [`yamusic-rs-x86_64.AppImage`](https://github.com/SpolzerMod/yamusic-rs/releases/latest/download/yamusic-rs-x86_64.AppImage) | `chmod +x` and run |

For ARM (Raspberry Pi 4/5, Asahi Linux) use the same files with `arm64` or `aarch64` in the name.
The app shows up in the menu as "Яндекс Музыка RS", sign-in is the same code.

<details>
<summary><b>AppImage won't start, updating, uninstalling</b></summary>

<br>

If the AppImage says `Cannot mount AppImage`, install `fuse3` or run it like this:
`APPIMAGE_EXTRACT_AND_RUN=1 ./yamusic-rs-x86_64.AppImage`.

The app tells you about new versions, a package installs over the old one with the same command.
Remove it with `apt remove` or `dnf remove`. Settings are in `~/.config/yamusic-rs`, cache in
`~/.cache/yamusic-rs`, the token in the keyring as "Яндекс Музыка RS".

</details>

### Android

Download [`yamusic-rs-arm64-v8a.apk`](https://github.com/SpolzerMod/yamusic-rs/releases/latest/download/yamusic-rs-arm64-v8a.apk)
on your phone, allow installs from your browser or file manager and sign in with the code at
[ya.ru/device](https://ya.ru/device). Music keeps playing in the background and is controlled from
the notification. New versions show up in the profile, the APK installs over the old one.

### macOS

Download [`yamusic-rs-macos-arm64.dmg`](https://github.com/degepie/yamusic-rs-macos/releases/download/nightly/yamusic-rs-macos-arm64.dmg) — a Mac with Apple Silicon, macOS 11 or newer.
Open the image and drag «Яндекс Музыка RS» to Applications. A [zip](https://github.com/degepie/yamusic-rs-macos/releases/download/nightly/yamusic-rs-macos-arm64.zip) is next to it if you prefer that.
Apple has not checked this build, the signature is our own, so clear the quarantine before the first launch:

```bash
xattr -dr com.apple.quarantine "/Applications/Яндекс Музыка RS.app"
```

The window buttons are the native ones, and the title bar is transparent. Closing hides the window, the Dock icon brings it back, ⌘Q quits.
The menu bar shows the track, the cover and the buttons, and the icon changes when the music is playing and when it is paused.
Media keys and Now Playing in Control Center work. The login stays in Keychain.

On a MacBook Air M1 running macOS 27.2 the app takes 28 MB on disk. After seven minutes on the home page, Activity Monitor shows 76 MB.
A fresh build of every commit on `plus` is in [nightly](https://github.com/degepie/yamusic-rs-macos/releases/tag/nightly).
Build it yourself with `PROFILE=release sh tools/macapp.sh`. Without `PROFILE` you get a quick test build.
The finished app lands in `target/macos/Яндекс Музыка RS.app`.

## Platforms

| System | |
| :--- | :--- |
| **Windows 11** x64 | Main platform, every version is tested. |
| **Windows 10** x64 | Works, not tested regularly. Window corners are square. |
| **Linux** x86_64 and ARM64 | glibc 2.35+: Ubuntu 22.04+, Debian 12+, Mint 21+, Fedora, openSUSE, Arch. Wayland and X11. |
| **Android** 8+ | 64-bit ARM. |
| Aurora OS | Unofficial build by [danilvoe](https://github.com/danilvoe/yamusic-rs/releases), not tested by us. |
| Windows on ARM | Should work through x64 emulation, not tested. |
| Windows 7 and 8.1 | Not supported: current Rust doesn't build for them. |
| macOS | 11+ on Apple Silicon — built by this fork, see [macOS](#macos). |

Fonts and icons come from the official Yandex Music app, if it is installed. If it is not,
they are downloaded once from music.yandex.ru.

## FAQ

#### Is it safe? Where does my token go?

The app never sees your password: you sign in with a code at ya.ru/device. The token is stored
encrypted — through DPAPI on Windows, in the keyring on Linux, in Keychain on the Mac — and it
only goes to `yandex.ru` and `yandex.net`. The app talks to GitHub for updates. If the status is
on, it talks to Discord on the same computer. No telemetry. How to revoke the token is in
[SECURITY.md](SECURITY.md).

#### How do I check the exe was built from this source?

Releases are built by GitHub Actions from the tag, nothing is uploaded by hand. File hashes are
printed in the build log ("SHA-256" step) and match the release. The build is reproducible: the exe,
the Linux binary and the `.deb` come out byte-for-byte identical from the same code, so you can fork
it as `yamusic-rs`, build the same tag and compare. Hash of a downloaded file:

```powershell
Get-FileHash .\yamusic-rs.exe -Algorithm SHA256
```

#### Why so little memory?

The official app is a website in Chromium. The window, the page, the GPU and the audio each sit in
their own process. RS is an ordinary program: the interface is [Slint](https://slint.dev), drawn by
[Skia](https://skia.org) on the CPU. A GPU would make scrolling a bit cheaper, only the driver
itself takes 100–150 MB.

#### How do I switch to the classic look?

Settings → Interface → Classic. Sign-in, collection and settings are shared between the two looks.

#### Can it start in the tray?

Yes, `yamusic-rs.exe --tray`. A second launch doesn't open a second copy, it shows the open window.

#### Something broke

The log is in `%APPDATA%\yamusic-rs\log.txt`, on Linux in `~/.config/yamusic-rs/log.txt`. The
Yandex API is unofficial and changes sometimes. Open an [issue](https://github.com/SpolzerMod/yamusic-rs/issues/new/choose),
the form tells you what to attach. Questions go to [discussions](https://github.com/SpolzerMod/yamusic-rs/discussions/categories/q-a).

## Contributing

If a bug is also upstream, take it [there](https://github.com/SpolzerMod/yamusic-rs/issues/new/choose).
Here, report what breaks in the Mac build or in the Wayland window fix. Send those changes as a
pull request to the `plus` branch.

Upstream is free and has no ads. You can support its author via the link in [its README](https://github.com/SpolzerMod/yamusic-rs#contributing).

## Development

```bash
git clone https://github.com/degepie/yamusic-rs-macos
cd yamusic-rs-macos
cargo run-fast
```

You need Rust 1.95+, Build Tools with C++ on Windows, a C compiler and library headers on Linux.
Details are in [CONTRIBUTING.md](CONTRIBUTING.md).

- `crates/core` — the core without UI: Yandex API, player, audio, cache and settings;
- `src/` and `ui/` — the window for Windows, Linux and macOS;
- `android/` — the Android shell.

The UI isn't drawn by eye: colours and sizes are taken from the original's CSS by scripts in
`tools/`, new screens are compared with it pixel by pixel. Code layout is in
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md), rules for AI coding agents (in Russian) are in [AGENTS.md](AGENTS.md).

### Contributors

Upstream contributors are on the [project page](https://github.com/SpolzerMod/yamusic-rs/graphs/contributors).

## License

The code is licensed under [GNU GPL 3.0](LICENSE): you can use, change and share it, but a modified
version you distribute must use the same license and come with source. Copyright © 2026 Spolzer.

The gear in the logo is the Rust logo by the Rust Foundation, licensed under
[CC-BY 4.0](https://creativecommons.org/licenses/by/4.0/). Yandex fonts, icons and dictionaries are
not part of the repository: RS reads them from your computer or from music.yandex.ru.
