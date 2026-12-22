<p align="center">
  <img src="assets/icons/hicolor/256x256.png" alt="Nyxov icon" width="128">
</p>

<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/icons/svg/nyxov-wordmark.svg">
    <img src="assets/icons/svg/nyxov-wordmark-dark.svg" alt="Nyxov" width="240">
  </picture>
</h1>

<p align="center">Fast, lightweight instant-replay clip recorder for Linux and Windows.</p>

<p align="center"><a href="https://spizganed.github.io/nyxov/"><b>Website</b></a> · <a href="https://github.com/spizganed/nyxov/releases/latest"><b>Download</b></a> · <a href="https://ko-fi.com/spizganed"><b>Support on Ko-fi</b></a></p>

<p align="center">
  <a href="https://github.com/spizganed/nyxov/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/spizganed/nyxov"></a>
  <a href="https://github.com/spizganed/nyxov/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/spizganed/nyxov/actions/workflows/ci.yml/badge.svg"></a>
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-blue.svg"></a>
</p>

<p align="center">
  <img src="docs/media/library-oled.png" alt="Nyxov clip library (OLED theme)" width="800">
</p>

## What it does

Nyxov keeps the last minute of your screen and sound. Press a key and that minute becomes a clip.

It records in the background while you play. It adds no overlay to your game, needs no account and sends nothing anywhere unless you ask it to, except a check for updates that you can turn off.

**Who it is for:** anyone who wants to save a great moment after it happened: gamers, streamers and people who share clips with friends. You do not need to know how video works. The defaults are tuned for your graphics card (GPU).

## Get it

- **Windows 11:** download [`nyxov-windows-x64-setup.exe`](https://github.com/spizganed/nyxov/releases/latest/download/nyxov-windows-x64-setup.exe) and run it. [Older versions](https://github.com/spizganed/nyxov/releases).
- **Linux:** download the [AppImage](https://github.com/spizganed/nyxov/releases/latest/download/nyxov-x86_64.AppImage), the [`.deb`](https://github.com/spizganed/nyxov/releases/latest/download/nyxov_amd64.deb), the [`.rpm`](https://github.com/spizganed/nyxov/releases/latest/download/nyxov.x86_64.rpm) or the Arch `PKGBUILD` from [GitHub Releases](https://github.com/spizganed/nyxov/releases/latest). [Install](#install) below has the exact commands.

## The three keys

| Key | What it does |
|---|---|
| `Alt+F10` | Save a clip |
| `Alt+F8` | Pause or resume the replay buffer |
| `Alt+F7` | Start or stop a full recording |

On GNOME the keys are `Alt+F9`, `Alt+F11` and `Alt+F12`, because GNOME already uses the others. You can change all of them in Settings. Setup per desktop: [docs/INSTALL.md](docs/INSTALL.md#save-key-per-desktop).

## Where clips go

Clips go to the `Nyxov` folder inside your Videos folder (`Videos/Nyxov`). Open the Nyxov window to browse, trim, shrink and share them. Clips are MP4 by default, full recordings are MKV.

## Questions

Start with the [FAQ](FAQ.md). Known problems are in [KNOWN_ISSUES.md](KNOWN_ISSUES.md).

Below: goals, features, benchmarks, privacy, install options, the command line and how to help. For how it works inside (capture, encoders, FFmpeg build, crates, dependencies) see [docs/TECH.md](docs/TECH.md).

## Features

**Recording**
- **Hardware encoding on any GPU:** NVIDIA (NVENC), AMD and Intel (AMD and Intel not tested yet). H.264, HEVC or AV1 (AV1 not tested yet), with tuned defaults for your GPU. Settings > Encoder picks Auto, a specific GPU or the CPU (libx264); on a PC with two GPUs, Auto uses the one that drives your display (not tested yet).
- **Native capture:** PipeWire screen capture on Wayland, X11 capture, and Windows Graphics Capture on Windows by default (DXGI Desktop Duplication as a fallback). No DLL injection or hooks, so anti-cheat stays happy.
- **Per-app audio tracks:** game, voice chat, mic and background apps each get their own track, on Linux (PipeWire) and Windows 11 (WASAPI process loopback; Windows 10 falls back to Desktop + Mic, not tested yet). Pick from 5 presets (Separate tracks, Game + Discord + Mic, Game + Mic, Game only, or One track), exclude any app, and toggle opt-in RNNoise mic noise suppression.
- **Global save key:** `Alt+F10` by default (`Alt+F9` on GNOME), or any combo, single key, or mouse side button. A short chime confirms each clip, on Linux also a notification.
- **RAM replay buffer (default):** keeps encoded packets in memory to avoid SSD wear, with an optional Disk-backed buffer in Settings for long replays.

**Clips**
- **Built-in editor:** 16:9 player with filmstrip and waveform — trim, split into multiple parts, censor boxes (blur, solid color, or recolorable `"CENSORED"` tape), drag-to-crop/zoom, and slow-mo/speed (`0.25x`–`2x`), with Undo and Redo. Untouched clips stream-copy with zero quality loss. Full-screen preview.
- **Audio per track:** mute any track or change its volume, for example turn the game down and your voice chat up. Nyxov remembers your levels.
- **Built-in shrink:** one click makes a clip fit Discord's 20 MB (MP4, MKV or WebM), or pick 25, 50, 500 MB or your own size. If the size target is missed, Nyxov steps the resolution down. **Replace Original** swaps the clip for the shrunk file.
- **Upload for a link:** Litterbox, Catbox or Gofile, no account. Or copy the clip and paste it into Discord.
- **Library:** a grid of clips grouped by day, with search, filters, sort by date, name, size or length, stars, rename and batch delete. Opens faster from the tray.

**App**
- **Setup wizard** on first launch: language, theme, capture, audio, GPU, save key and startup.
- **18 languages**, picked from your system language or by hand.
- **3 themes:** OLED (the default), Dark and Light, with an accent colour of your choice. Settings has 5 categories.
- **Tray icon**, start with your desktop session, and signed in-app updates.
- **CLI** for scripts and compositor keybinds.

## Screenshots

<p align="center">
  <img src="docs/media/editor-oled.png" alt="Nyxov clip editor (OLED theme)" width="800">
</p>

## Goals

Fast and light on every system, by using what each platform already does best, without cutting features or a polished UI to get there.

- **Native paths everywhere.** Windows: Windows.Graphics.Capture, WASAPI per-app audio, RegisterHotKey. Linux: the desktop's ScreenCast portal with zero-copy DMA-BUF frames, PipeWire per-app audio, the GlobalShortcuts portal (X11 and evdev as fallbacks).
- **Hardware encoding.** NVENC on NVIDIA, VA-API on Linux and AMF or Quick Sync on Windows for AMD and Intel (AMD and Intel not tested yet). The replay buffer stays in memory as encoded video, not raw frames.
- **Nothing in the game.** No overlay, no injection, no hooks: Nyxov records the screen the way the desktop shares it.
- **A real app, not a debug panel.** Clip editor, per-app audio tracks, shrink to size, share links, a library, themes and 18 languages, on a GPU-drawn UI that runs as its own process and exits when you close its window.
- **Measured, not claimed.** Every performance number comes from a repeatable benchmark on both systems ([method](docs/BENCHMARKS.md)).

## Benchmarks

How much in-game FPS each recorder costs while its replay buffer runs, and what it uses itself. Lower cost is better. Full method and how the runs stay fair: [docs/BENCHMARKS.md](docs/BENCHMARKS.md). What we optimized, and what we dropped: [docs/OPTIMIZATIONS.md](docs/OPTIMIZATIONS.md).

Test PC: Ryzen 5 5600X, RTX 2060, 16 GB RAM, 1920x1080 monitor. Game: Counter-Strike 2, the "CS2 FPS BENCHMARK DUST2" workshop map (a fixed flythrough, the same on both systems), Medium settings, uncapped FPS. Nyxov and OBS record with the same settings: HEVC NVENC, constant QP 22, preset p5, 2 B-frames, 30 s buffer, Opus audio, MKV. Runs alternate between no recorder, Nyxov and OBS. Both run in the tray with their windows closed (with the Nyxov window open, add about 120 MB for the UI). CPU is the share of one core.

**Windows 11** (no recorder: 360.5 FPS, 1% low 163.4) and **Linux (CachyOS, KDE Plasma 6 Wayland)** (no recorder: 232.2 FPS, 1% low 99.6), plus the older v0.1.0 Valorant round (no recorder: 463 FPS):

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/media/charts/fps-cost-dark.svg">
  <img src="docs/media/charts/fps-cost-light.svg" alt="In-game FPS cost vs no recorder: Windows 11 CS2 Nyxov 0.2.0 -8.7% (1% low -13.9%) vs OBS 33 -9.2% (-13.8%); Linux CS2 Nyxov 0.2.0 -10.0% (-9.0%) vs OBS 33 -15.0% (-13.5%); older Valorant round Medal.tv -5.9%, NVIDIA App -6.7%, OBS 33 -10.9%, SteelSeries GG Moments -18.2%" width="720">
</picture>

[Exact numbers and method](docs/BENCHMARKS.md#results)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/media/charts/recorder-cpu-dark.svg">
  <img src="docs/media/charts/recorder-cpu-light.svg" alt="Recorder CPU (% of one core): Windows 11 CS2 Nyxov 0.2.0 4-5% vs OBS 33 12%; Linux CS2 Nyxov 0.2.0 5% vs OBS 33 46%; older Valorant round NVIDIA App 6%, SteelSeries GG Moments 12%, OBS 33 20%, Medal.tv 27%" width="720">
</picture>

[Exact numbers and method](docs/BENCHMARKS.md#results)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/media/charts/recorder-ram-dark.svg">
  <img src="docs/media/charts/recorder-ram-light.svg" alt="Recorder peak RAM: Windows 11 CS2 (private) Nyxov 0.2.0 472 MB vs OBS 33 544 MB; Linux CS2 (PSS) Nyxov 0.2.0 389 MB vs OBS 33 590 MB; older Valorant round OBS 33 495 MB, NVIDIA App 892 MB, Medal.tv 1525 MB, SteelSeries GG Moments 1897 MB" width="720">
</picture>

[Exact numbers and method](docs/BENCHMARKS.md#results)

On Windows both recorders capture through Windows.Graphics.Capture and encode on NVENC, so their FPS cost is the same; Nyxov uses less than half the CPU and less memory. On Linux both capture through the desktop's screen-sharing portal, which accounts for most of the cost there. Saving a clip in the middle of a run costs no measurable FPS. A 2-hour run with a save every 10 minutes keeps memory flat. Game Bar was not measured in the older Valorant round: its background recording never started with Valorant.

### Player CPU (Linux)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/media/charts/player-history-dark.svg">
  <img src="docs/media/charts/player-history-light.svg" alt="Nyxov Linux player CPU over time (1080p60 H.264 window, NVDEC): 30% -> 21% -> 12.7% -> 11.4% -> 7.7% -> 6.5% -> GPU-to-GPU 5.0%, vs mpv 0.41 at 3%" width="720">
</picture>

[Exact numbers and method](docs/BENCHMARKS.md#player-cost-linux)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/media/charts/player-modes-dark.svg">
  <img src="docs/media/charts/player-modes-light.svg" alt="Linux player CPU by mode: 1080p H.264 window 6.5% CPU-copy vs 5.0% GPU-to-GPU vs 3% mpv; 1080p H.264 full screen 11.5% vs 4.9% vs 3%; 1440p HEVC window 6.7% vs 5.3% vs 3%; 1440p HEVC full screen 13.7% vs 5.1%" width="720">
</picture>

[Exact numbers and method](docs/BENCHMARKS.md#player-cost-linux)

## Supported systems

- **Windows 11:** fully supported, same features as Linux. Tested on one PC (RTX 2060). AMD and Intel encoding (AMF, Quick Sync) is not tested yet.
- **Linux desktops:** developed on CachyOS with KDE Plasma. Tested on KDE Plasma 6.8, GNOME 51, Hyprland 0.57, sway 1.12 and Cinnamon 6.8 (X11), all on CachyOS with an NVIDIA GPU. Other desktops are not tested yet. Distributions: see [Install](#install).
- **GPUs:** NVIDIA through NVENC. Only the RTX 2060 is tested; other GTX 16xx and RTX 20xx and newer cards are (not tested yet). AMD RX 5000 and newer and Intel (VA-API on Linux) are not tested yet. A PC with no supported GPU records on the CPU (libx264) and shows a warning.
- **More detail:** [FAQ](FAQ.md#which-gpus-are-supported) and [KNOWN_ISSUES.md](KNOWN_ISSUES.md).

## Privacy

Nyxov works fully offline. It has no account, no telemetry and no ads, and your clips stay on your PC.

It uses the network only for:
- **Update checks:** one request a day to the GitHub API. Pick **Off** under Settings > System & About > Updates to turn them off.
- **Uploads you start:** a Litterbox, Catbox or Gofile link.

## Install

Click the file for your system to download the latest release directly ([all files and older versions](https://github.com/spizganed/nyxov/releases)).

| Your system | Download | Install |
| --- | --- | --- |
| **Windows 11** | [`nyxov-windows-x64-setup.exe`](https://github.com/spizganed/nyxov/releases/latest/download/nyxov-windows-x64-setup.exe) | Run the installer |
| **Linux** (recommended) | [`nyxov-x86_64.AppImage`](https://github.com/spizganed/nyxov/releases/latest/download/nyxov-x86_64.AppImage) | `chmod +x nyxov-*.AppImage && ./nyxov-*.AppImage` |

Both update themselves from inside the app. The AppImage runs on most distributions and adds Nyxov to your app menu on the first start. It needs glibc 2.36 or newer and PipeWire 0.3.65 or newer (Debian 12 level). Ubuntu 22.04 and Linux Mint 21 are too old.

**Prefer a package?** These show up in your package manager, but they are in no distribution repository, so your system updater does not update them. When a release is out, Nyxov shows the exact command to run.

| System | Download | Install |
| --- | --- | --- |
| Arch, CachyOS, EndeavourOS, Manjaro | `nyxov.PKGBUILD` (tested on CachyOS; EndeavourOS and Manjaro not tested yet) | The command below |
| Debian 12, 13 and testing, Ubuntu 24.04, 25.10 and 26.04, Linux Mint 22 | [`nyxov_amd64.deb`](https://github.com/spizganed/nyxov/releases/latest/download/nyxov_amd64.deb) | `sudo apt install ./nyxov_amd64.deb` |
| Fedora 40 to 45 | [`nyxov.x86_64.rpm`](https://github.com/spizganed/nyxov/releases/latest/download/nyxov.x86_64.rpm) | `sudo dnf install ./nyxov.x86_64.rpm` |

The Linux packages bundle Nyxov's own FFmpeg build, so you need no distribution FFmpeg or RPM Fusion. We tested install, a daemon with a synthetic source, save, shrink and `nyxov doctor` in containers on these distributions. Capture on a real desktop is tested on CachyOS and on Ubuntu 24.04 with GNOME 46 and Ubuntu 26.04 with GNOME 50 (in a virtual machine, so encoding on the CPU); not tested yet on the others. Other versions with glibc 2.36+ and PipeWire 0.3.65+ should work too (not tested yet).

- **Arch:** there is no AUR package yet (AUR sign-ups are locked). This builds a pacman package from the latest release with its dependencies; run it again to update (install tested on CachyOS; update not tested yet):
  ```sh
  mkdir -p ~/nyxov-pkg && cd ~/nyxov-pkg && curl -fLo PKGBUILD https://github.com/spizganed/nyxov/releases/latest/download/nyxov.PKGBUILD && makepkg -si
  ```
- **Flatpak:** not on Flathub yet, not tested yet. Build it locally with [docs/INSTALL.md](docs/INSTALL.md#flatpak).
- **More:** [docs/INSTALL.md](docs/INSTALL.md) covers the Linux tarball, the save key per desktop and `config.toml`. [docs/BUILD.md](docs/BUILD.md) covers building from source.

## Uninstall

Clips and settings are never deleted: they stay in your clips folder and in `~/.config/nyxov`.

- **Windows:** Settings, Apps, Nyxov, Uninstall.
- **AppImage:** Settings, Setup, Remove Nyxov from this PC. By hand: stop Nyxov, then delete the AppImage and these files: `~/.config/autostart/io.github.spizganed.Nyxov.Daemon.desktop`, `~/.config/systemd/user/app-io.github.spizganed.Nyxov.Daemon@autostart.service.d/nyxov.conf`, `~/.local/share/applications/io.github.spizganed.Nyxov.desktop`, `~/.local/share/icons/hicolor/256x256/apps/nyxov.png` and the `~/.local/bin/nyxov` link.
- **Arch, Ubuntu / Debian, Fedora:** remove the `nyxov` package: `sudo pacman -R nyxov`, `sudo apt remove nyxov` or `sudo dnf remove nyxov`.

## CLI

You can drive Nyxov from a terminal or PowerShell:

```sh
nyxov clip                          # save the buffer as a clip
nyxov clip --last 30                # save only the last 30 seconds
nyxov status                        # show daemon status
nyxov pause                         # stop buffering
nyxov resume                        # start buffering again
nyxov shrink clip.mkv --target 25   # shrink a clip to 25 MB or less (a clip that fits stays as it is)
nyxov doctor                        # print a paste-ready system report
nyxov doctor --report               # add logs, config and the newest clip info for a bug report
nyxov ui                            # open the desktop app
```

Setting the save key on Wayland desktops: see [docs/INSTALL.md](docs/INSTALL.md#save-key-per-desktop).

## Help and contributing

- Support the project: [Ko-fi](https://ko-fi.com/spizganed). Nyxov stays free and open source either way.
- Common questions: [FAQ.md](FAQ.md)
- Known issues: [KNOWN_ISSUES.md](KNOWN_ISSUES.md)
- Bug reports: in the app use **Settings → System & About → Copy report** or **Save report** (same as `nyxov doctor --report`). It hides your home path and user name. Add the log files from **Open logs folder** if asked
- Contributing guide: [CONTRIBUTING.md](CONTRIBUTING.md)
- Help make it faster: review our [optimizations](docs/OPTIMIZATIONS.md#help-wanted), propose new ones, and report performance or compatibility problems (OS, desktop, GPU, driver, `nyxov doctor --report`, numbers) in [issues](https://github.com/spizganed/nyxov/issues).
- How it works, tech stack and goals: [docs/TECH.md](docs/TECH.md)
- Architecture and internals: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- Security reports: [SECURITY.md](SECURITY.md)

## License

Nyxov is licensed under the [MIT License](LICENSE). The Windows installer and the Linux packages (AppImage, deb, rpm, tarball) bundle FFmpeg, which is licensed under the GPL. Each ships `FFmpeg-SOURCE.txt` with where its FFmpeg source is. The fonts and icons Nyxov embeds come with their licences (SIL OFL, ISC) in the packages, and `THIRD-PARTY-LICENSES.txt` lists the licences of the Rust crates.
