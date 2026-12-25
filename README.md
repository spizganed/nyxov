<p align="center">
  <img src="assets/icons/hicolor/256x256.png" alt="" width="112">
</p>

<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/icons/svg/nyxov-wordmark.svg">
    <img src="assets/icons/svg/nyxov-wordmark-dark.svg" alt="Nyxov" width="240">
  </picture>
</h1>

<p align="center"><b>Clip it after it happened.</b><br>A free, open source alternative to Medal, ShadowPlay, SteelSeries Moments and the OBS replay buffer, for Linux and Windows 11.</p>

<p align="center">
  <a href="https://github.com/spizganed/nyxov/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/spizganed/nyxov"></a>
  <a href="https://github.com/spizganed/nyxov/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/spizganed/nyxov/actions/workflows/ci.yml/badge.svg"></a>
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-blue.svg"></a>
</p>

<p align="center">
  <a href="#install"><b>Download</b></a> ·
  <a href="https://spizganed.github.io/nyxov/"><b>Website</b></a> ·
  <a href="FAQ.md"><b>FAQ</b></a> ·
  <a href="https://ko-fi.com/spizganed"><b>Ko-fi</b></a>
</p>

<p align="center">
  <img src="docs/media/library-oled.png" alt="The Nyxov library: a grid of game clips with search, filters and stars" width="800">
</p>

Nyxov sits in the tray and keeps the last minute of your screen and sound in memory. Something great happens, you press `Alt+F10`, and that minute is a clip. Then trim it, turn the game down and your friends up, shrink it for Discord and send it.

No account, no ads, no watermark. It stays out of your game: no injection, no hooks. Tested on NVIDIA so far; AMD and Intel cards are built in but not tested yet.

## Why it exists

Saving the last minute is a small job. Most apps that do it want a lot in return.

- **A gigabyte of memory, just waiting in the tray.** I measured Medal at 1364 MB in 9 processes and SteelSeries GG at 1247 MB in 7. Nyxov: 323 MB in one.
- **Connections you did not ask for.** During the same game Medal talked to about 120 internet addresses, SteelSeries GG and the NVIDIA App to 7 each. Nyxov: none in that test.
- **An account before the first clip.** [Medal](https://medal.tv/auto-clipping) records nothing until you sign in, and the [SteelSeries guide](https://steelseries.com/blog/how-to-record-your-screen-desktop-862) starts with a login too.
- **Paying to get rid of things.** Free Medal [shows ads and adds a watermark](https://support.medal.tv/support/solutions/articles/48001218475-medal-premium-faq). To download your own clip without it, you watch an ad or pay. Recording your desktop is free, [uploading that clip is not](https://support.medal.tv/support/solutions/articles/48001157616-how-to-choose-your-recording-method).
- **Your clips as AI training data.** Medal's [privacy policy](https://medal.tv/privacy) covers that, unless you opt out.
- **No Linux.** Medal, SteelSeries GG and the NVIDIA App are Windows apps.

So Nyxov has no account, no ads, no watermark and no paid tier. Clips are normal files on your disk, and Linux and Windows get the same care.

It is also as light as I can make it, without leaving features out. I use the newest tools and each system's own way to capture, keep the video on the graphics card, and measure what I change. What does not help goes out again, and I [write that down too](docs/OPTIMIZATIONS.md#tried-and-dropped). When I [compare with others](#benchmarks), it is the same PC, the same game and the same settings, and a tie is called a tie.

## Install

| System | Download | Then |
| --- | --- | --- |
| **Windows 11** | [Installer](https://github.com/spizganed/nyxov/releases/latest/download/nyxov-windows-x64-setup.exe) | Run it. No admin rights needed. If Windows says "Windows protected your PC", click **More info**, then **Run anyway**: the installer is not signed. |
| **Windows 11, portable** | [Zip](https://github.com/spizganed/nyxov/releases/latest/download/nyxov-windows-x64-portable.zip) | Unzip it, start `nyxov-ui.exe`. No installer. |
| **Any Linux** | [AppImage](https://github.com/spizganed/nyxov/releases/latest/download/nyxov-x86_64.AppImage) | `chmod +x nyxov-*.AppImage && ./nyxov-*.AppImage` |
| **Debian 12+, Ubuntu 24.04+, Mint 22** | [.deb](https://github.com/spizganed/nyxov/releases/latest/download/nyxov_amd64.deb) | `sudo apt install ./nyxov_amd64.deb` |
| **Fedora 40 to 45** | [.rpm](https://github.com/spizganed/nyxov/releases/latest/download/nyxov.x86_64.rpm) | `sudo dnf install ./nyxov.x86_64.rpm` |

**Arch, CachyOS, EndeavourOS, Manjaro:** add my pacman repository once, then `pacman -Syu` keeps Nyxov up to date:

```sh
printf '\n[nyxov]\nSigLevel = Optional TrustAll\nServer = https://github.com/spizganed/nyxov/releases/latest/download\n' | sudo tee -a /etc/pacman.conf
sudo pacman -Syu nyxov
```

The Windows installer, the portable zip and the AppImage update themselves from inside the app. For the packages, Nyxov tells you when there is a new version and what to run.

Linux needs glibc 2.36 and PipeWire 0.3.65 or newer, so Ubuntu 22.04 and Mint 21 are too old. Flatpak, tarball, checksums and the settings file are in the [install guide](docs/INSTALL.md), [older versions](https://github.com/spizganed/nyxov/releases) on the releases page.

## The three keys

| | Default | On GNOME |
| --- | --- | --- |
| **Save a clip** | `Alt+F10` | `Alt+F9` |
| **Pause or resume the replay** | `Alt+F8` | `Alt+F11` |
| **Start or stop a full recording** | `Alt+F7` | `Alt+F12` |

Change them in Settings. Hyprland and sway need [one line in their config](docs/INSTALL.md#save-key-per-desktop).

Clips land in `Videos/Nyxov` as MP4, full recordings as MKV.

## What you get

<p align="center">
  <img src="docs/media/editor-oled.png" alt="The Nyxov editor: video, filmstrip timeline, and volume sliders for game, voice, music and mic" width="800">
</p>

- **A replay that is always ready.** 15 seconds to 1 hour, all the time or only while the apps you pick are open.
- **Every app on its own audio track.** Change the mix after the clip is saved, or leave an app out for good. Optional noise suppression for the mic.
- **A real editor.** Trim, split, crop, slow motion, blur or censor boxes, with undo.
- **Shrink to size.** One click fits a clip into Discord's 20 MB, or any size you set.
- **Share without an account.** Copy and paste the clip, or get a link from Litterbox, Catbox, Gofile, Pomf, qu.ax or tmpfiles.org. Your own Streamable account works too, if you connect it (upload not tested yet). Quick share does it right from the library, and you pick which sites it offers.
- **A library that stays tidy.** Clips know their game. Search, filter, sort and star them.
- **"Jarvis, clip that."** Save a clip with your voice, offline (off by default, not tested on Windows yet).
- **Your look.** Dark (true black for OLED), dark grey or light, your accent colour, 18 languages.

New in 0.3:

- a second key that saves only the last seconds (`nyxov clip --last 30`)
- old clips move to the Trash by themselves, if you turn it on (Linux)
- the replay pauses while the PC is locked
- Linux on Wayland: [direct capture](docs/INSTALL.md#direct-capture), without the screen share dialog (strongly recommended on KDE with NVIDIA: one switch, your password once)
- save the frame on screen as a PNG
- undo for deleted clips and for every edit
- a marker key for full recordings, GIF export, and a review of new clips
- replays of up to 1 hour: what does not fit in 2 GB of RAM goes to your drive

## Benchmarks

Recording is never free. This is what it costs in Counter-Strike 2, with every app in the tray:

| Windows 11 | FPS lost | CPU, share of one core | Memory | Video memory |
| --- | ---: | ---: | ---: | ---: |
| **Nyxov** | 5.6 % | 3 % | 323 MB | 147 MB |
| NVIDIA App | 7.2 % | 8 % | 691 MB | 711 MB |
| OBS Studio | 7.5 % | 16 % | 504 MB | 217 MB |
| Medal | 14.0 % | 21 % | 1364 MB | 257 MB |
| SteelSeries GG | 15.2 % | 20 % | 1247 MB | 246 MB |

| Linux | FPS lost | CPU, share of one core | Memory | Video memory |
| --- | ---: | ---: | ---: | ---: |
| **Nyxov** | 3.8 % | 4 % | 330 MB | 125 MB |
| GPU Screen Recorder | 4.0 % | 9 % | 373 MB | 151 MB |
| OBS Studio | 14.3 % | 37 % | 505 MB | 266 MB |

Measured on 25 December 2026 on one PC (Ryzen 5 5600X, RTX 2060, 1080p). All recorders got the same settings: H.264, 25 Mbit/s, 1080p at 60 FPS, a 30 second replay, in the tray, nothing else running. (SteelSeries GG has no bit rate setting and recorded 33 Mbit/s.) On Linux, Nyxov and GPU Screen Recorder are a tie. The Windows apps do not run there. Nyxov 0.3.6 on Windows, 0.3.5 on Linux (KDE Plasma, Wayland).

[All numbers and how I measure](docs/BENCHMARKS.md) · [What I optimized, and what did not work](docs/OPTIMIZATIONS.md)

## What is tested

| | Tested | Not tested yet |
| --- | --- | --- |
| **Graphics card** | NVIDIA RTX 2060. RTX 5070 with AV1 on Windows (one user) | other NVIDIA cards, AMD, Intel, PCs with two cards |
| **Windows** | Windows 11 | Windows 10 |
| **Linux desktop** | KDE Plasma, GNOME, Hyprland, sway, Cinnamon | all others |

All built, just not run on that hardware by me. If you do, [tell me how it went](https://github.com/spizganed/nyxov/issues). Without a supported graphics card Nyxov records on the CPU and says so. Details per distribution are in the [install guide](docs/INSTALL.md), current problems in [known issues](KNOWN_ISSUES.md).

## Privacy

No account, no telemetry, no ads. Your clips stay on your PC. Nyxov goes online for two things only:

- one update check a day against GitHub, which you can turn off under Settings > System & About
- uploads that you start yourself

## Command line

```sh
nyxov clip                          # save a clip
nyxov status                        # is it recording?
nyxov pause                         # stop the replay
nyxov resume                        # start it again
nyxov shrink clip.mkv --target 25   # shrink a clip to 25 MB or less
nyxov ui                            # open the window
nyxov tui                           # recorder, clips, search, copy, rename, links and Discord shrink in the terminal
nyxov doctor                        # quick check of your system
nyxov doctor full                   # test everything, about a minute
nyxov doctor fast                   # only the tests of the recorder
nyxov doctor report                 # everything I need for a bug report
```

## Uninstall

Your clips and settings always stay.

- **Windows:** Windows Settings > Apps > Nyxov > Uninstall
- **Windows, portable:** turn off **Start with system** in Settings, quit Nyxov from the tray, delete the folder
- **AppImage:** Settings > System & About > **Remove Nyxov from this PC**
- **Packages:** `sudo apt remove nyxov`, `sudo dnf remove nyxov` or `sudo pacman -R nyxov`

<details>
<summary>Remove the AppImage by hand</summary>

Stop Nyxov, delete the AppImage, then these files:

- `~/.config/autostart/io.github.spizganed.Nyxov.Daemon.desktop`
- `~/.config/systemd/user/app-io.github.spizganed.Nyxov.Daemon@autostart.service.d/nyxov.conf`
- `~/.local/share/applications/io.github.spizganed.Nyxov.desktop`
- `~/.local/share/icons/hicolor/256x256/apps/nyxov.png`
- `~/.local/bin/nyxov`

</details>

## Help out

- **Found a bug?** Settings > Troubleshooting > **Copy report**, then paste it into an [issue](https://github.com/spizganed/nyxov/issues). It hides your home path and user name.
- **Have an AMD or Intel card, another NVIDIA card or a laptop?** I own one RTX 2060. Start Nyxov, press Settings > Troubleshooting > **Test everything** (or run `nyxov doctor full`), then **Copy report**, and tell me how it went, also when it just works.
- **Have an idea?** [Tell me](https://github.com/spizganed/nyxov/issues/new/choose). Every idea is public and gets an answer.
- **Want to code?** Start with [contributing](CONTRIBUTING.md), [how it works](docs/TECH.md), [building](docs/BUILD.md) and the [architecture](docs/ARCHITECTURE.md). Ideas to make it faster: [help wanted](docs/OPTIMIZATIONS.md#help-wanted).
- **Security problem?** See [SECURITY.md](SECURITY.md).
- **Like it?** [Ko-fi](https://ko-fi.com/spizganed) pays for renting graphics cards to test on and a faster PC for builds and benchmarks. Nyxov stays free either way.

## How it is made

One person makes Nyxov in their free time, with a lot of help from AI, and plans to keep at it for a long time. AI writes code, tests decide: on a real PC, on Linux and Windows, with repeatable tests and [benchmarks](docs/BENCHMARKS.md) under the same conditions.

For hardware I do not own, I read how OBS, FFmpeg and GPU Screen Recorder deal with driver problems. I learn from them and do not copy their code.

## License

[MIT](LICENSE). The downloads include FFmpeg under the GPL, with `FFmpeg-SOURCE.txt` saying where its source is. `THIRD-PARTY-LICENSES.txt` lists the licences of the Rust crates, and the fonts and icons come with theirs (SIL OFL, ISC).
