<p align="center">
  <img src="assets/icons/hicolor/256x256.png" alt="Revry icon" width="128">
</p>

<h1 align="center">Revry</h1>

<p align="center">Fast, lightweight instant-replay clip recorder for Linux and Windows.</p>

<p align="center"><a href="https://spizganed.github.io/revry/"><b>Website</b></a> · <a href="https://github.com/spizganed/revry/releases/latest"><b>Download</b></a></p>

<p align="center">
  <a href="https://github.com/spizganed/revry/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/spizganed/revry"></a>
  <a href="https://github.com/spizganed/revry/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/spizganed/revry/actions/workflows/ci.yml/badge.svg"></a>
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-blue.svg"></a>
</p>

<p align="center">
  <img src="docs/media/library-oled.png" alt="Revry clip library (OLED theme)" width="800">
</p>

Revry keeps the last few minutes of your screen and sound in memory. When something great happens, press one key and it becomes a clip. No in-game overlay, no account, and nothing runs in the UI when the window is closed.

Linux and Windows are both first-class: one codebase, native capture on each, the same app and the same features.

## Privacy

Revry works fully offline. It has no account, no telemetry and no ads, and your clips stay on your PC.

It uses the network only for:
- **Update checks:** one request a day to the GitHub API. Pick **Never check** in Settings to turn them off.
- **Uploads you start:** a Litterbox, Catbox or Gofile link.

## Features

**Recording**
- **Hardware encoding on any GPU:** NVIDIA (NVENC), AMD and Intel. H.264, HEVC or AV1, with tuned defaults for your GPU.
- **Native capture:** PipeWire screen capture on Wayland, X11 capture, and Windows Graphics Capture on Windows by default (DXGI Desktop Duplication as a fallback). No DLL injection or hooks, so anti-cheat stays happy.
- **Per-app audio tracks:** game, voice chat, mic and background apps each get their own track, on Linux (PipeWire) and Windows 11 (WASAPI process loopback). Exclude any app you never want recorded. Each track stays continuous through silence, so audio and video stay in sync.
- **Global save key:** `Alt+F10` by default (`Alt+F9` on GNOME). A short chime and a notification confirm each clip.

**Clips**
- **Built-in editor:** trim the start and end, split the clip and cut out the parts you don't want, in a single-screen editor with Undo and Redo. Cuts are exact, and Revry only re-encodes when it has to. Full-screen preview.
- **Audio per track:** mute any track or change its volume, for example turn the game down and your voice chat up. Revry remembers your levels.
- **Built-in shrink:** one click makes a clip fit Discord's 10 MB (MP4, MKV or WebM), or pick 20, 50, 500 MB or your own size. If the size target is missed, Revry steps the resolution down. **Replace Original** swaps the clip for the shrunk file.
- **Upload for a link:** Litterbox, Catbox or Gofile, no account. Or copy the clip and paste it into Discord.
- **Library:** a grid of clips grouped by day, with search, filters, sort by date, name, size or length, stars, rename and batch delete. Opens faster from the tray.

**App**
- **Setup wizard** on first launch: language, theme, capture, audio, GPU, save key and startup.
- **18 languages**, picked from your system language or by hand.
- **3 themes:** OLED, Dark (the default) and Light, with an accent colour of your choice. Settings has 5 categories.
- **Tray icon**, start with your desktop session, and signed in-app updates.
- **CLI** for scripts and compositor keybinds.

## Benchmarks

**These are v0.1.0 results** (old method, Valorant and Deadlock). v0.2.0 numbers (CS2 FPS benchmark map, same settings on Linux and Windows, against OBS) will be added before release.

How much in-game FPS each recorder costs while its replay buffer runs. Every app records 1080p60 with its hardware encoder and keeps its own window open. Lower is better.

Test PC: Ryzen 5 5600X, RTX 2060, 16 GB RAM, 1920x1080 monitor. Each run is 30 to 40 s of shooting bots with uncapped FPS, then a saved clip. CPU is the share of one core, RAM is the app's private memory. Each number is an average of 2 runs unless noted.

**Windows 11, Valorant Practice Range** (no recorder: 470.6 FPS, 1% low 326.6)

| Recorder | FPS cost | 1% low cost | CPU | RAM |
|---|---|---|---|---|
| **Revry 0.1.0** | **-7.3%** | **-4.8%** | **7%** | **436 MB** |
| OBS Studio 33 (in the tray, 1 run) | -8.8% | -7.7% | 14% | 502 MB |

From an earlier round with some background apps still open (no recorder: 463 FPS):

| Recorder | FPS cost | 1% low cost | CPU | RAM |
|---|---|---|---|---|
| Medal.tv (HEVC, 25 Mb/s) | -5.9% | -9.5% | 27% | 1525 MB |
| NVIDIA App (H.264) | -6.7% | -8.9% | 6% | 892 MB |
| OBS Studio 33 (window open) | -10.9% | -15.7% | 20% | 495 MB |
| SteelSeries GG Moments (H.264) | -18.2% | -27.7% | 12% | 1897 MB |

**Linux (CachyOS, KDE Plasma 6 Wayland), Deadlock under Proton** (no recorder: 140.2 FPS, 1% low 92.7)

| Recorder | FPS cost | 1% low cost | CPU | RAM |
|---|---|---|---|---|
| **Revry 0.1.0** | **-12.2%** | **-12.6%** | **6%** | **351 MB** |
| OBS Studio 33 (in the tray) | -16.4% | -17.8% | 48% | 520 MB |

Revry and OBS use the same settings: HEVC NVENC, constant QP 22, preset p5, 2 B-frames, Opus audio, MKV. On Linux both capture through the desktop's screen-sharing portal, which accounts for most of the cost there. Game Bar was not measured: its background recording never started with Valorant.

## Screenshots

<p align="center">
  <img src="docs/media/editor-oled.png" alt="Revry clip editor (OLED theme)" width="800">
</p>

## Install

Get the file for your system from [GitHub Releases](https://github.com/spizganed/revry/releases/latest):

| Your system | Download | Install |
| --- | --- | --- |
| **Windows 11** | `Revry-<ver>-windows-x64-setup.exe` | Run the installer |
| **Linux** (recommended) | `Revry-<ver>-x86_64.AppImage` | `chmod +x Revry-*.AppImage && ./Revry-*.AppImage` |

Both update themselves from inside the app. The AppImage runs on most distributions and adds Revry to your app menu on the first start. Ubuntu 24.04 and Debian 13 are too old for it (it needs FFmpeg 8 and a newer glibc).

**Prefer a package?** These show up in your package manager, but they are in no distribution repository, so your system updater does not update them. When a release is out, Revry shows the exact command to run.

| System | Download | Install |
| --- | --- | --- |
| Arch, CachyOS, EndeavourOS, Manjaro | `revry.PKGBUILD` | The command below |
| Ubuntu 26.04+, Debian testing / sid | `revry_<ver>_amd64.deb` | `sudo apt install ./revry_<ver>_amd64.deb` |
| Fedora 43–44 (with [RPM Fusion](https://rpmfusion.org/Configuration)) | `revry-<ver>-1.x86_64.rpm` | `sudo dnf install ./revry-<ver>-1.x86_64.rpm` |

- **Arch:** there is no AUR package yet (AUR sign-ups are locked). This builds a pacman package from the latest release with its dependencies; run it again to update:
  ```sh
  mkdir -p ~/revry-pkg && cd ~/revry-pkg && curl -fLo PKGBUILD https://github.com/spizganed/revry/releases/latest/download/revry.PKGBUILD && makepkg -si
  ```
- **Flatpak:** not on Flathub yet. Build it locally with [docs/INSTALL.md](docs/INSTALL.md#flatpak).
- **More:** [docs/INSTALL.md](docs/INSTALL.md) covers RPM Fusion on Fedora, the Linux tarball, the save key per desktop and `config.toml`. [docs/BUILD.md](docs/BUILD.md) covers building from source.

## Uninstall

Clips and settings are never deleted: they stay in your clips folder and in `~/.config/revry`.

- **Windows:** Settings, Apps, Revry, Uninstall.
- **AppImage:** Settings, Setup, Remove Revry from this PC. By hand: stop Revry, then delete the AppImage and these files: `~/.config/autostart/dev.revry.Revry.Daemon.desktop`, `~/.config/systemd/user/app-dev.revry.Revry.Daemon@autostart.service.d/revry.conf`, `~/.local/share/applications/dev.revry.Revry.desktop`, `~/.local/share/icons/hicolor/256x256/apps/revry.png` and the `~/.local/bin/revry` link.
- **Arch, Ubuntu / Debian, Fedora:** remove the `revry` package: `sudo pacman -R revry`, `sudo apt remove revry` or `sudo dnf remove revry`.

## CLI

Clips go to `Videos/Revry` in your home folder. You can also drive Revry from a terminal or PowerShell:

```sh
revry clip                          # save the buffer as a clip
revry status                        # show daemon status
revry pause                         # stop buffering
revry resume                        # start buffering again
revry shrink clip.mkv --target 25   # shrink a clip to 25 MB or less
revry doctor                        # print a paste-ready system report
revry doctor --report               # add logs, config and the newest clip info for a bug report
revry ui                            # open the desktop app
```

Setting the save key on Wayland desktops: see [docs/INSTALL.md](docs/INSTALL.md#save-key-per-desktop).

## Help and contributing

- Common questions: [FAQ.md](FAQ.md)
- Bug reports: in the app use **Settings → System & About → Copy report** or **Save report** (same as `revry doctor --report`). It hides your home path and user name. Add the log files from **Open logs folder** if asked
- Contributing guide: [CONTRIBUTING.md](CONTRIBUTING.md)
- Architecture and internals: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- Security reports: [SECURITY.md](SECURITY.md)

## License

Revry is licensed under the [MIT License](LICENSE). The Windows installer and the AppImage bundle FFmpeg, which is licensed under the GPL. Each ships `FFmpeg-SOURCE.txt` with where its FFmpeg source is. The fonts and icons Revry embeds come with their licences (SIL OFL, ISC) in the packages, and `THIRD-PARTY-LICENSES.txt` lists the licences of the Rust crates.
