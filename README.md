<p align="center">
  <img src="assets/icons/hicolor/256x256.png" alt="Revry icon" width="128">
</p>

<h1 align="center">Revry</h1>

<p align="center">Fast, lightweight instant-replay clip recorder for Windows and Linux.</p>

<p align="center">
  <a href="https://github.com/spizganed/revry/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/spizganed/revry"></a>
  <a href="https://github.com/spizganed/revry/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/spizganed/revry/actions/workflows/ci.yml/badge.svg"></a>
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-blue.svg"></a>
</p>

<p align="center">
  <img src="docs/media/library-oled.png" alt="Revry clip library (OLED theme)" width="800">
</p>

Revry quietly records the last few minutes of your screen in memory. Press one shortcut whenever something great happens to save a clip—no heavy overlay, and zero UI overhead when the window is closed.

## Features

- **Hardware-accelerated instant replay** — Uses your GPU (NVIDIA, AMD, Intel) for smooth recording on Windows and Linux with no in-game overlay and no anti-cheat conflicts.
- **Per-app audio tracks** — Saves your mic and each open app (game, voice chat, music) on separate tracks so you can adjust or mute individual apps later.
- **Built-in clip editor** — Trim clips cleanly, mix audio tracks, star favorites, and copy clips straight to your clipboard (`Ctrl+V` into Discord).
- **One-click Discord & GIF export** — Shrink clips to fit Discord upload limits (10 MB, 20 MB, 50 MB, 500 MB, or custom) or export trimmed GIFs right to your clipboard.
- **Instant sharing** — Share a link via Litterbox or Catbox (no account required), or upload to your own cloud or NAS with `rclone`.
- **Simple setup & clean UI** — First-launch setup wizard, system tray icon, save chimes, and 3 themes (including OLED).

## Screenshots

<p align="center">
  <img src="docs/media/editor-oled.png" alt="Revry clip editor (OLED theme)" width="800">
</p>

## Install

Download the latest release from [GitHub Releases](https://github.com/spizganed/revry/releases/latest). You don't need to hunt for extra packages—dependencies are either bundled or pulled automatically by your installer or package manager.

| OS / Distro | File to download | How to install |
| --- | --- | --- |
| **Windows 11** | `Revry-<ver>-windows-x64-setup.exe` | Run the installer |
| **Arch / CachyOS / EndeavourOS** | `Revry-<ver>-x86_64.AppImage` *(or `revry.PKGBUILD`)* | `chmod +x Revry-*.AppImage && ./Revry-*.AppImage` *(or `makepkg -si -p revry.PKGBUILD`)* |
| **Debian / Ubuntu** | `revry_<ver>_amd64.deb` | `sudo apt install ./revry_<ver>_amd64.deb` |
| **Fedora** | `revry-<ver>-1.x86_64.rpm` | `sudo dnf install ./revry-<ver>-1.x86_64.rpm` |
| **Universal Linux (AppImage)** | `Revry-<ver>-x86_64.AppImage` | `chmod +x Revry-*.AppImage && ./Revry-*.AppImage` |
| **Flatpak** | `packaging/linux/flatpak/dev.revry.Revry.yml` | `flatpak-builder --user --install --force-clean build packaging/linux/flatpak/dev.revry.Revry.yml` |

- **Arch / CachyOS / EndeavourOS:** There is **no AUR package** (AUR submissions are locked). Run the AppImage above, or download `revry.PKGBUILD` from the release and run `makepkg -si -p revry.PKGBUILD` to build and install with dependencies handled automatically.
- **Flatpak:** Not on Flathub yet—use the one-line `flatpak-builder` command in [docs/INSTALL.md](docs/INSTALL.md#flatpak) to install locally, or use the AppImage for instant zero-setup use.
- **More details:** See [docs/INSTALL.md](docs/INSTALL.md) for Fedora RPM Fusion setup, Linux tarballs, per-desktop shortcuts, and manual config, or [docs/BUILD.md](docs/BUILD.md) to build from source.

## CLI

Press `Alt+F10` to save a clip to your `Videos/Revry` folder (`Alt+F9` on GNOME). You can also control Revry from PowerShell or your terminal:

```sh
revry clip                          # save the buffer as a clip
revry status                        # show daemon status
revry pause                         # stop buffering
revry resume                        # start buffering again
revry shrink clip.mkv --target 25   # shrink a clip to 25 MB or less
revry doctor                        # print a paste-ready system report
revry ui                            # open the desktop app
```

Need help with platform setup, desktop shortcuts, or `config.toml`? See [docs/INSTALL.md](docs/INSTALL.md#save-key-per-desktop).

## Contributing & Help

- Common questions: [FAQ.md](FAQ.md)
- Contributing guide: [CONTRIBUTING.md](CONTRIBUTING.md)
- Architecture & internals: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)

## License

Revry is licensed under the [MIT License](LICENSE).
