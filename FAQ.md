# FAQ

## How to read this

- Every answer starts with **TL;DR:** one plain sentence. Read that and stop, or read on for the details.
- The details are for advanced users. Terms are explained in brackets the first time.
- **(not tested yet)** means we built it but have not run it on real hardware. Everything else here was tested. The test PC is one Ryzen 5 5600X with an RTX 2060 (Windows 11 and CachyOS).
- Numbers come from [docs/BENCHMARKS.md](docs/BENCHMARKS.md). **(not measured yet)** means no number exists.
- **Windows:** and **Linux:** mark parts that differ per system. A contents entry with (Windows) or (Linux) only applies to that system. Unmarked answers apply to both.
- Known problems with workarounds: [KNOWN_ISSUES.md](KNOWN_ISSUES.md).

## Contents

1. [Getting started](#1-getting-started)
   - [Windows quick start](#windows-quick-start) (Windows)
   - [Linux quick start](#linux-quick-start) (Linux)
   - [Where are my clips?](#where-are-my-clips)
   - [Can Nyxov delete old clips for me?](#can-nyxov-delete-old-clips-for-me)
   - [How long is the replay?](#how-long-is-the-replay)
   - [How do I change the keys?](#how-do-i-change-the-keys)
   - [How do I set the save key on my desktop?](#how-do-i-set-the-save-key-on-my-desktop) (Linux; Windows needs nothing)
   - [How do I turn it off or uninstall it?](#how-do-i-turn-it-off-or-uninstall-it)
2. [Recording and clips](#2-recording-and-clips)
   - [What is the difference between saving a clip and a full recording?](#what-is-the-difference-between-saving-a-clip-and-a-full-recording)
   - [Why are clips MP4 and recordings MKV?](#why-are-clips-mp4-and-recordings-mkv)
   - [Can I record only one game?](#can-i-record-only-one-game)
   - [Why does it ask to share my screen on Linux?](#why-does-it-ask-to-share-my-screen-on-linux) (Linux)
   - [Why are there no in-game overlays?](#why-are-there-no-in-game-overlays)
   - [Can Nyxov save clips on kills, or name clips after the game event?](#can-nyxov-save-clips-on-kills-or-name-clips-after-the-game-event)
3. [Sound](#3-sound)
   - [Does it record my microphone?](#does-it-record-my-microphone)
   - [Can I record only one app's sound?](#can-i-record-only-one-apps-sound)
   - [Why is my clip silent, or missing an app's sound?](#why-is-my-clip-silent-or-missing-an-apps-sound)
4. [Sharing and file size](#4-sharing-and-file-size)
   - [How big is a clip?](#how-big-is-a-clip)
   - [How do I share a clip on Discord?](#how-do-i-share-a-clip-on-discord)
5. [Performance and your games](#5-performance-and-your-games)
   - [Does it slow my game?](#does-it-slow-my-game)
   - [How does Nyxov compare to Medal, the NVIDIA App, SteelSeries GG and OBS?](#how-does-nyxov-compare-to-medal-the-nvidia-app-steelseries-gg-and-obs)
6. [Graphics cards and systems](#6-graphics-cards-and-systems)
   - [Which GPUs are supported?](#which-gpus-are-supported)
   - [Which Linux distros and desktop environments are supported?](#which-linux-distros-and-desktop-environments-are-supported) (Linux)
   - [How does Nyxov work on Windows?](#how-does-nyxov-work-on-windows) (Windows)
7. [Privacy and safety](#7-privacy-and-safety)
   - [Privacy and uploads](#privacy-and-uploads)
   - [What is the license?](#what-is-the-license)
8. [Troubleshooting](#8-troubleshooting)
   - [How do I report a bug?](#how-do-i-report-a-bug)
9. [Engineering decisions](#9-engineering-decisions)
   - [Why capture the screen the way each system does it?](#why-capture-the-screen-the-way-each-system-does-it)
   - [Why hardware encoders first, and the CPU as a real option?](#why-hardware-encoders-first-and-the-cpu-as-a-real-option)
   - [Why constant quality instead of a fixed bitrate?](#why-constant-quality-instead-of-a-fixed-bitrate)
   - [Why keep the replay in RAM as encoded video?](#why-keep-the-replay-in-ram-as-encoded-video)
   - [Why our own trimmed FFmpeg 9.1?](#why-our-own-trimmed-ffmpeg-91)
   - [Why Opus and one track per app?](#why-opus-and-one-track-per-app)
   - [Why Rust and gpui-fast?](#why-rust-and-gpui-fast)
   - [Why does the player decode on the GPU?](#why-does-the-player-decode-on-the-gpu)
   - [Why only the newest versions?](#why-only-the-newest-versions)

## 1. Getting started

### Windows quick start

**TL;DR:** Run the installer, press `Alt+F10` to save a clip, find it in `Videos\Nyxov`.

- Install: download `Nyxov-<ver>-windows-x64-setup.exe` from [GitHub Releases](https://github.com/spizganed/nyxov/releases/latest) and run it. It installs for your user only, with no admin rights.
- First run: the setup wizard asks for language, theme, capture, audio, GPU, save key and startup. Nyxov then sits in the tray.
- Keys: `Alt+F10` saves a clip, `Alt+F8` pauses the buffer, `Alt+F7` starts and stops a full recording.
- Clips: `Videos\Nyxov`, and in the Nyxov window.

### Linux quick start

**TL;DR:** Run the AppImage, press `Alt+F10` to save a clip (set the key once on GNOME, Hyprland and sway), find it in `~/Videos/Nyxov`.

- Install: download the AppImage from [GitHub Releases](https://github.com/spizganed/nyxov/releases/latest), then `chmod +x Nyxov-*.AppImage && ./Nyxov-*.AppImage`. It adds Nyxov to your app menu on the first start. Packages (`.deb`, `.rpm`, Arch `PKGBUILD`): [README](README.md#install).
- First run: the setup wizard asks for language, theme, capture, audio, GPU, save key and startup. On Wayland, a screen-share dialog appears once ([why](#why-does-it-ask-to-share-my-screen-on-linux)).
- Keys: `Alt+F10`, `Alt+F8` and `Alt+F7` as on Windows. GNOME uses `Alt+F9`, `Alt+F11` and `Alt+F12`. Some desktops need the key set once: [How do I set the save key on my desktop?](#how-do-i-set-the-save-key-on-my-desktop).
- Clips: `~/Videos/Nyxov`, and in the Nyxov window.

### Where are my clips?

**TL;DR:** In the `Nyxov` folder inside your Videos folder (`Videos/Nyxov`), and in the Nyxov window.

Open the Nyxov window to browse, trim, shrink and share them. Change the folder in Settings (clip folder) or with `save_dir` in `config.toml`. Clips are named by date and time.

- **Windows:** the folder follows your Videos folder, which OneDrive may move.
- **Linux:** always `~/Videos/Nyxov` by default.

Every clip carries a `game` tag: the app that had the focus for most of the clip's time (Nyxov checks once per second; if two apps tie, the one with more audio wins). The clip card shows it, and the search box finds clips by it. With `organize_by_game` (Settings), each game gets its own subfolder. Nyxov reads only the focused window's name and process id, never opens the game's process. It sees the focus on Windows, X11 and XWayland (Wine and Proton games). Hyprland and sway are read through their own socket. KWin Wayland and GNOME give no focus for native Wayland windows: the audio decides, else the clip has no game. A full recording is tagged from the time before it started.

### Can Nyxov delete old clips for me?

**TL;DR:** Yes on Linux, when you turn it on: Settings › Clips & Hotkeys › **Delete old clips**.

It is off by default. Set an age in days, a total size in GB, or both. Before it turns on, Nyxov shows the number, the size and the oldest of the clips that would go. After each saved clip it then moves old ones to the Trash, the oldest first, at most 50 at a time.

- **What stays:** clips with a star, clips you edited or renamed, shrunk files, full recordings, clips of the last 24 hours, a clip that is open, and every file that Nyxov did not save as a clip. They do not count toward the size either, except clips of the last 24 hours and an open one.
- **Copied, restored and backed-up clips** stay for 24 hours, also when their date is old. After that the limits count again, so give a clip a star if you take it back from the Trash and want to keep it.
- **The Trash still uses disk space** until you empty it.
- Nyxov deletes nothing when it cannot read your stars or the clip folder, or when the drive has no Trash that you can write to.
- Not in the Flatpak and not on Windows.

### How long is the replay?

**TL;DR:** 60 seconds by default, and you can pick 15 seconds up to 5 minutes.

The default comes from the profile for your GPU (`profiles/gpus/*.toml`, 60 s). The simple control in Settings offers 15, 30, 60, 120 and 300 s. In `config.toml`, `buffer_seconds` accepts 1 s to 1 h. A longer buffer uses more RAM (the buffer holds encoded video, see [Why keep the replay in RAM as encoded video?](#why-keep-the-replay-in-ram-as-encoded-video)). The memory of a long buffer is (not measured yet); the benchmark numbers use a 30 s buffer.

### How do I change the keys?

**TL;DR:** Open Settings and click **Change shortcut**. On some Linux desktops you set the key in the desktop instead.

Defaults: `Alt+F10` saves a clip, `Alt+F8` pauses or resumes the replay buffer, `Alt+F7` starts or stops a full recording.

- **Windows:** these defaults, changed in Settings.
- **Linux:** the same on KDE, Hyprland, sway, Cinnamon and X11. On GNOME they are `Alt+F9`, `Alt+F11` and `Alt+F12`. On Wayland your desktop owns global keys, so each desktop needs its own steps: [the next question](#how-do-i-set-the-save-key-on-my-desktop).
- **Any key works**, with or without modifiers: `Home`, `F9`, `Ctrl+Shift+K`. Letters, digits, F1 to F24, Space, Print, Pause, Insert, Delete, Home, End, Page Up, Page Down and the arrows (bare-key binding on a real desktop: not tested yet). A key without a modifier also fires while you type it in a game or chat, so Settings shows a warning (**Dismiss** hides it until the next change, **Don't show again** for good). If another app holds the key (for example NVIDIA Instant Replay on `Alt+F10`), Settings says so.

### How do I set the save key on my desktop?

**TL;DR:** Windows, X11 and KDE need nothing. On GNOME, Hyprland and sway you add one line or shortcut once.

**Windows:** Nyxov registers the key with `RegisterHotKey`. Nothing to set.

**Linux:**

- KDE Plasma: the `GlobalShortcuts` portal (the desktop's own key service) binds `Alt+F10`. Click **Change shortcut** in Nyxov Settings (or change it in Plasma System Settings).
- GNOME: the portal binds the key. It needs `gnome-control-center`. Without it, bind `nyxov clip` in Settings > Keyboard. GNOME uses `Alt+F10` for "Toggle maximization", so the default save key on GNOME is `Alt+F9`. GNOME also uses `Alt+F7` and `Alt+F8` for move and resize, so the toggle keys default to `Alt+F11` (buffer) and `Alt+F12` (recording) there. If your save key is a GNOME shortcut, the app footer and `nyxov doctor` show a warning. Pick another key in Nyxov, or remove that shortcut in Settings > Keyboard > Keyboard Shortcuts. All three keys work on Ubuntu 26.04 (GNOME 50, GDM). In a GNOME 51 test under another login manager GNOME did not pass the key presses on; a shortcut that runs `nyxov clip` in Settings > Keyboard worked.
- Hyprland: add `hl.bind("ALT + F10", hl.dsp.global("io.github.spizganed.Nyxov:save-clip"))` to `hyprland.lua` (Hyprland 0.57 and newer), or `bind = ALT, F10, global, io.github.spizganed.Nyxov:save-clip` to `hyprland.conf` (older versions).
- sway: add `bindsym Alt+F10 exec nyxov clip` to the sway config. sway has no `GlobalShortcuts` portal.
- X11 (Cinnamon): Nyxov grabs the key itself.
- Other desktops: bind `nyxov clip` in the desktop shortcut settings. Or set `evdev = true` under `[hotkey]` and join the `input` group. Nyxov then reads the key from `/dev/input/event*`.

When no key is bound, `nyxov-ui` shows "Save key not bound" and the bind line for your desktop. `nyxov doctor` shows the `GlobalShortcuts` state. More: [docs/INSTALL.md](docs/INSTALL.md#save-key-per-desktop).

### How do I turn it off or uninstall it?

**TL;DR:** Pause it with `Alt+F8` or the tray icon. To remove it, uninstall like any app. Your clips and settings stay.

- Pause: `Alt+F8` (`Alt+F11` on GNOME), the tray icon, or `nyxov pause` (`nyxov resume` starts it again). The buffer stops recording while paused.
- Pause by itself: turn on **Pause when locked** in Settings > Capture & Video (off by default). The buffer pauses while the PC is locked, on Linux also while the desktop reports idle, and resumes after. A full recording keeps running, and a buffer you paused yourself stays paused (not tested yet).
- Do not start with the PC: change **Start with system** in Settings > App & Appearance > Startup & Window.
- **Windows:** Settings, Apps, Nyxov, Uninstall. Settings stay in `%APPDATA%\nyxov`.
- **Linux:**
  - AppImage: Settings, Setup, Remove Nyxov from this PC. By hand: [README](README.md#uninstall).
  - Packages: `sudo pacman -R nyxov`, `sudo apt remove nyxov` or `sudo dnf remove nyxov`.
  - Settings stay in `~/.config/nyxov`.
- Clips are never deleted: they stay in your clips folder.

## 2. Recording and clips

### What is the difference between saving a clip and a full recording?

**TL;DR:** A clip is the last stretch of the past, saved when you press the key. A full recording starts when you press its key and runs until you stop it.

- Clip (`Alt+F10`): Nyxov copies the replay buffer to a file. The moment already happened. Default container MP4.
- Full recording (`Alt+F7` to start and stop): records from now on until you stop it. Recordings are always MKV.
- Short clip: `nyxov clip --last 30` saves only the last 30 seconds. For a key, set **Short save key** and **Short clip length** in Settings > Clips & Hotkeys (no key by default). The clip starts at a keyframe, so it can be a little longer. If the buffer holds less, you get all of it (the key is tested on KDE, Windows and X11). KDE asks once before it gives Nyxov a new key, and no Nyxov key works until you answer.
- `Alt+F8` only pauses and resumes the replay buffer.
- Both hold the same separate audio tracks.

### Why are clips MP4 and recordings MKV?

**TL;DR:** MP4 plays almost everywhere, so it suits sharing. MKV survives a crash, so it suits long recordings.

Clips get shared, and MP4 plays almost everywhere. They are fragmented MP4, so a clip still plays if the save is cut off. Full recordings are MKV: a recording cut off by a crash or a power loss still plays. Both hold many Opus audio tracks, and trim and track mute do not re-encode. You can switch clips to MKV in Settings (`container = "mkv"`). Use Shrink to make a small file for sharing. Track names survive in MP4 as `handler_name`.

### Can I record only one game?

**TL;DR:** Yes. Tell Nyxov which game to watch and it buffers only while that game runs.

Capture has two modes in the setup: **Desktop** (buffer all the time) and **Allowlist** (buffer only while an app from your list runs). `config.toml` also has `mode = "manual"`: buffer only after you resume it by hand (`nyxov resume`, the tray or the key). Allowlist matches process names (for example `cs2`). It decides when Nyxov records, not what part of the screen: Nyxov captures a monitor, not one window. On X11 the monitor is `active` (the focused window's monitor) or a number; on Wayland the portal dialog picks it.

### Why does it ask to share my screen on Linux?

**TL;DR:** On Wayland, programs may not read the screen without asking. Nyxov uses the same permission dialog as screen sharing in a browser, and remembers your answer.

Wayland desktops give out the screen through the ScreenCast portal (the desktop's own screen-share service). The dialog appears on the first start. Nyxov keeps the portal's restore token (`screencast-restore-token` in its state folder), so later starts show no dialog. In our Ubuntu 24.04 + GNOME 46 test, the next start came up without the dialog. On X11 and Windows there is no dialog. This is also why Nyxov needs no hooks in the game: it records the screen the way the desktop shares it.

### Why are there no in-game overlays?

**TL;DR:** Overlays can get you flagged by anti-cheat, so Nyxov uses a sound and a notification instead.

Overlays can trigger anti-cheat systems. Wayland, X11 and each desktop handle overlays in different ways. Nyxov plays a short low-latency audio chime and can show a desktop notification (KDE hides it while the screen is shared, see [KNOWN_ISSUES.md](KNOWN_ISSUES.md#linux); on Windows not tested yet). The pause and record keys have their own quiet sounds. You can turn each off (`save_cue`, `key_cue`, `notify`). Warnings have their own switch, `notify_warnings`.

### Can Nyxov save clips on kills, or name clips after the game event?

**TL;DR:** No. Nyxov never looks inside the game, so it cannot see kills.

That needs game memory reads, injected code or a game-specific API, and Nyxov stays outside the game so anti-cheat has nothing to flag. Clips are named by date and time. You can rename and star them in the library.

## 3. Sound

### Does it record my microphone?

**TL;DR:** Yes by default, on its own track. You can turn it off.

The default microphone goes on a separate **Mic** track, so you can mute it in the editor later without touching the game sound. Turn it off with `record_mic = false` in `config.toml`. The setup wizard also asks about audio on the first start.

### Can I record only one app's sound?

**TL;DR:** Nyxov records each app on its own track, so you keep only the ones you want. You can also block apps for good.

- Each app that plays sound gets its own track, named after the app, plus one for the mic and an `All` mix. In the editor you can mute any track or change its volume.
- Blocked apps: add an app to **Excluded apps** in Settings ("Apps whose audio is never recorded"), or set `audio_exclude = ["spotify"]` in `config.toml`.
- With `audio_split = false` all apps go to one Game track and the mic stays on Mic.
- After an editor save, the audio tracks are mixed into one `All` track. Trim and mute alone keep the separate tracks.

### Why is my clip silent, or missing an app's sound?

**TL;DR:** Most often the app is on your excluded list, a track is muted in the editor, or the app made no sound before you saved.

- Check **Excluded apps** in Settings and `audio_exclude` in `config.toml`.
- Open the clip in the editor and look at the track list: a track may be muted or at 0 volume.
- With `audio_split = false` every app is in the Game track.
- The player plays the `All` track first, so a clip is not silent just because the Game track is.
- A track with no sound stays silent but continuous, so audio and video keep in sync.
- **Windows:** per-app tracks need Windows 11. Windows 10 falls back to Desktop + Mic (not tested yet, [KNOWN_ISSUES.md](KNOWN_ISSUES.md)).
- Still silent? Press **Copy report** (see [How do I report a bug?](#how-do-i-report-a-bug)).

## 4. Sharing and file size

### How big is a clip?

**TL;DR:** It depends on the picture: busy scenes make bigger files. Shrink makes any clip small enough to send.

Nyxov keeps the quality steady instead of the file size (see [Why constant quality instead of a fixed bitrate?](#why-constant-quality-instead-of-a-fixed-bitrate)), so a calm menu is small and an explosion is big. The default NVIDIA profiles use constant QP 20: the lowest setting that kept fireworks and fast snow visually clean in our quality test (VMAF 95, worst 1 % of frames 90; QP 22 missed on both). AMD and Intel profiles use 24 (not tested yet). We have no measured average clip size yet (not measured yet). The simple encoder control offers quality High, Balanced or Small and frame rate 30, 60 or 120. Recording at 165 fps costs about twice as much as 60 fps ([KNOWN_ISSUES.md](KNOWN_ISSUES.md)).

### How do I share a clip on Discord?

**TL;DR:** Open the clip, pick the 20 MB (Discord) Shrink preset, then paste the file into Discord.

- Shrink presets: 20 MB (the Discord free limit), 25, 50 and 500 MB (Nitro), or your own size from 1 to 4000 MB. Output is MP4 (plays in Discord, browsers and phones), MKV or WebM.
- **Replace Original** swaps the clip for the shrunk file.
- Copy the clip in the app and paste it into Discord (Ctrl+V), or upload it for a link (Litterbox, Catbox or Gofile, no account).
- Shrink re-encodes, with a size target as a hard limit. From the terminal: `nyxov shrink clip.mkv --target 25`.

## 5. Performance and your games

### Does it slow my game?

**TL;DR:** A little. In our tests it cost about 9 to 10 % of the frames per second, the same as OBS on Windows and less than OBS on Linux.

Counter-Strike 2, Medium settings, HEVC NVENC, constant QP 22, 30 s buffer, RTX 2060 (full table and method: [README](README.md#benchmarks) and [docs/BENCHMARKS.md](docs/BENCHMARKS.md)):

| System | FPS cost | CPU (share of one core) | Memory |
| --- | ---: | ---: | ---: |
| Windows 11 (no recorder: 360.5 FPS) | -8.7 % | 4-5 % | 472 MB |
| Linux, KDE Plasma Wayland (no recorder: 232.2 FPS) | -10.0 % | 5 % | 389 MB |

- A difference under about 1 % is a tie.
- On Windows the Nyxov window adds about 120 MB while it is open and nothing once you close it, because the UI is a separate process. On Linux an idle open window shows no measurable GPU or CPU cost. The memory the window adds on Linux is (not measured yet).
- Saving a clip in the middle of a run costs no measurable FPS. That is measured on Windows and Linux. In a 2-hour run with a save every 10 minutes memory stays flat on Windows; on Linux it settled at 420 MB after 361 MB at the start.
- Recording at 165 fps costs about twice as much as 60 fps (Windows, CS2: -17 % against -8 % FPS).
- One PC, one NVIDIA GPU, one game. AMD, Intel, 1440p and 4K are (not measured yet).

### How does Nyxov compare to Medal, the NVIDIA App, SteelSeries GG and OBS?

**TL;DR:** On Windows, Nyxov and OBS cost the same FPS, and Nyxov uses far less processor and memory.

On Windows 11 in Counter-Strike 2, Nyxov and OBS Studio 33 cost about the same FPS (-8.7 % and -9.2 %). Nyxov uses 4-5 % of one CPU core against 12 % and 472 MB of memory against 544 MB, both in the tray. On Linux: Nyxov -10.0 %, 5 % CPU, 389 MB; OBS -15.0 %, 46 % CPU, 590 MB. On Windows the Nyxov window adds about 120 MB while it is open and nothing once you close it, because the UI is a separate process.

An older round (Nyxov 0.1.0, Valorant) measured the others: SteelSeries GG Moments 1897 MB, Medal.tv 1525 MB, NVIDIA App 892 MB. Those runs used another game and setup, so compare them with care. The method and all numbers are in [docs/BENCHMARKS.md](docs/BENCHMARKS.md).

### What is the NVIDIA profile file Nyxov writes on Linux?

**TL;DR:** Nyxov writes one small file so your NVIDIA card keeps its full memory clock while it records. Turn it off in Settings > Capture & Video > **Full GPU speed (NVIDIA)**.

Recording uses CUDA, and the driver then drops the card from performance state P0 to P2 (memory 6801 instead of 7000 MHz on our RTX 2060). The file `~/.nv/nvidia-application-profiles-rc.d/20-nyxov-cuda-no-stable-perf-limit` tells the driver not to do that. In CS2 it cut the cost from -9.9 % to -8.6 % FPS and added about 0.2 W at idle ([docs/BENCHMARKS.md](docs/BENCHMARKS.md)). Only the proprietary NVIDIA driver reads it, and the rule matches only the `nyxov-daemon` process. To turn it off, switch off **Full GPU speed (NVIDIA)** in Settings > Capture & Video (or set `nvidia_keep_p0 = false` under `[encode]` in `config.toml`). Nyxov restarts its recorder and removes the file; uninstall removes it too. Laptops and battery use are (not tested yet).

## 6. Graphics cards and systems

### Which GPUs are supported?

**TL;DR:** NVIDIA cards from the GTX 16 and RTX 20 series up should work; we tested only an RTX 2060. AMD and Intel should work (not tested yet). With no usable GPU, Nyxov records on the processor.

- NVIDIA GTX 16xx and RTX 20xx and newer, through NVENC. Only the RTX 2060 is tested; the other cards are (not tested yet).
- AMD RX 5000 and newer, through VA-API (not tested yet). The RX 6400 and RX 6500 XT have no hardware encoder.
- Intel QuickSync, through VA-API (not tested yet).
- Older GPUs: a GPU without a hardware encoder cannot record on the GPU. That covers NVIDIA GTX 400/500, AMD HD 6000 and older, and Kepler cards (most GTX 600/700; the GTX 750 and 750 Ti are Maxwell), whose last driver (470) is too old for Nyxov's NVENC. Nyxov then uses the next GPU with an encoder, else encodes with libx264 on the CPU and shows a warning. A GPU that Nyxov has no profile for (a virtual machine, another vendor) records the same way, at 1080p30. `nyxov doctor` tells you which one it picked. To choose yourself, open Settings > Encoder: Auto, one entry per detected GPU, or CPU (libx264, software). On a PC with two GPUs, Auto uses the GPU that drives your display (not tested yet). A change applies after the daemon restarts.

Per-GPU defaults live in `profiles/gpus/`. Pull requests are welcome. See `CONTRIBUTING.md`.

All benchmark numbers so far come from one PC: Ryzen 5 5600X, RTX 2060, Windows 11 and CachyOS with KDE Plasma. AMD and Intel GPUs have not been measured yet. If you run one, a `nyxov doctor --report` file in an issue helps the most.

### Which Linux distros and desktop environments are supported?

**TL;DR:** Most current Linux desktops should work. KDE Plasma, GNOME, Hyprland, sway and Cinnamon are tested.

Nyxov is developed on CachyOS with KDE Plasma. It uses standard `xdg-desktop-portal` and PipeWire, and it has an X11 capture path. It is tested on KDE Plasma 6.8, GNOME 51, Hyprland 0.57, sway 1.12 and Cinnamon 6.8 (X11), all on CachyOS with an NVIDIA GPU. Other desktops are not tested yet, so please report problems. The Linux packages bundle their own FFmpeg and need glibc 2.36+ and PipeWire 0.3.65+ (Debian 12 level). On Arch and CachyOS, use the AppImage or build the release `nyxov.PKGBUILD`, which links the FFmpeg your system has (tested on CachyOS). Some compositors have no `GlobalShortcuts` portal. See [How do I set the save key on my desktop?](#how-do-i-set-the-save-key-on-my-desktop).

### How does Nyxov work on Windows?

**TL;DR:** Windows 11 is fully supported, with the same features as Linux, and it is safe with anti-cheat.

Windows 11 is fully supported, from the same codebase and with the same features as Linux. Nyxov captures with Windows Graphics Capture by default (DXGI Desktop Duplication as a fallback), records per-app audio with WASAPI process loopback plus your mic, and registers the save key with `RegisterHotKey`. It finds running games with a Toolhelp process scan: no DLL injection, no hooks and no `OpenProcess`, so it is anti-cheat safe. The per-user installer (`Nyxov-<ver>-windows-x64-setup.exe`) bundles the DLLs of Nyxov's own FFmpeg 9.1 build.

## 7. Privacy and safety

### Privacy and uploads

**TL;DR:** Nyxov keeps your clips on your PC and sends nothing unless you upload a clip yourself.

Nyxov is local-first. It sends no data to Nyxov servers. Clips leave your PC only when you upload one to a public link host (Litterbox, Catbox or Gofile, no account). The update check asks GitHub for the latest release; you can turn it off in Settings > System & About > Updates (**Off**).

### What is the license?

**TL;DR:** Nyxov is free and open source (MIT).

Nyxov is MIT. The Windows installer and the Linux packages (AppImage, deb, rpm, tarball) bundle Nyxov's own GPL FFmpeg build, with its licences, build info and source link (`FFmpeg-SOURCE.txt`). Libraries carry a `-nyxov` suffix, so they never clash with the system FFmpeg.

## 8. Troubleshooting

### How do I report a bug?

**TL;DR:** Open Settings > System & About, press **Copy report**, and paste it into a GitHub issue. For more detail, use Troubleshooting under Capture & Video.

Open Settings > System & About and press **Copy report** (or **Save report**). The same report comes from `nyxov doctor --report`. It redacts your home path and user name. Paste it into a [GitHub issue](https://github.com/spizganed/nyxov/issues). Check [KNOWN_ISSUES.md](KNOWN_ISSUES.md) first.

For a bug that needs more detail, open Settings > Capture & Video > **Troubleshooting**, raise **Log detail**, reproduce the problem, then press **Copy debug report**. These switches can make recording slower or fail. Press the reset arrow next to each one when you are done. (Not tested yet on every OS.)

## 9. Engineering decisions

Why Nyxov is built this way, and the number behind each choice. All numbers: one PC (Ryzen 5 5600X, RTX 2060). The full list, including what we tried and dropped: [docs/OPTIMIZATIONS.md](docs/OPTIMIZATIONS.md). Tech stack and crates: [docs/TECH.md](docs/TECH.md). Internals: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

### Why capture the screen the way each system does it?

**TL;DR:** Each system has its own built-in way to share the screen. Using it keeps Nyxov fast and out of the game.

- Linux, Wayland: the ScreenCast portal and PipeWire, with DMA-BUF frames (graphics-card memory handed over directly). On NVIDIA they go through EGL into CUDA and to NVENC with no CPU copy. Waiting for the GPU before dropping a frame: a 20 s test on a 165 Hz screen went from 372 drops to 0 (commit 3fcaeab). A frame pacer (one frame slot per 1/fps): daemon CPU 2.4 % against 6.7 to 8.6 % on a 30 min soak. The zero-copy path as a separate A/B is (not measured yet). On Linux, the portal itself accounts for most of the FPS cost (Nyxov -10.0 %, OBS -15.0 %, which uses the same portal).
- Linux, X11: BGRA straight to NVENC, about 7 % CPU instead of 21 % at 1080p60 with a moving window.
- Windows: Windows Graphics Capture (WGC) by default, DXGI as the fallback. Frames go from D3D11 to NVENC on the GPU. Nyxov and OBS cost the same FPS on Windows (-8.7 % and -9.2 %); the D3D11 zero-copy step has no drop count in its commit (not measured yet).
- No hooks, no injection: anti-cheat has nothing to flag.

### Why hardware encoders first, and the CPU as a real option?

**TL;DR:** The graphics card has a chip made for video, so the game keeps its speed. When there is no such chip, the processor does it instead of nothing.

NVENC on NVIDIA, VA-API on Linux and AMF or Quick Sync on Windows for AMD and Intel (only NVENC is tested). One FFmpeg code path serves them all. The NVENC `delay=0` setting sends packets as soon as they are ready: video tail lag 50 to 17 ms, and on Windows 55 to 84 MB less private memory, at the same FPS. The encoder probe is cached: it was about 450 ms of an 870 ms daemon start on Windows. CPU (libx264) is chosen automatically when no GPU can encode, or by you in Settings > Encoder. The fallback records at 1080p30, and the status says it uses the CPU. Tested on Ubuntu 24.04 GNOME 46 in a VM. The CPU cost of that mode is (not measured yet).

### Why constant quality instead of a fixed bitrate?

**TL;DR:** The picture quality stays the same in every scene. Busy scenes get more data, so fireworks and smoke do not turn to mush.

NVIDIA profiles use constant QP (CQP) 20: every frame gets the same quality setting, and the file size follows the scene. A fixed bitrate (a set amount of data per second, as video sites use) starves fast scenes and wastes bits on calm ones. The price is that clip size varies, which Shrink solves when you share: it re-encodes with a size target (VBR, a bitrate set to hit the size). A quality-over-bitrate A/B and clip-size numbers are (not measured yet). Config keys: `rate_control` (`cqp`, `vbr`, `cbr`) and `quality`.

### Why keep the replay in RAM as encoded video?

**TL;DR:** Encoded video is small, so a minute of replay costs little memory and nothing is written to your disk until you save.

The ring buffer holds encoded packets (video and Opus audio), never raw frames. It drops whole keyframe groups, so a saved clip always starts on a keyframe. A save copies a snapshot of the buffer without stopping the encoder, and trim and mute do not re-encode. Memory while recording, in the tray: 472 MB on Windows and 389 MB on Linux (PSS: shared libraries counted once), with the window closed. A 2-hour run with a save every 10 minutes keeps memory flat (Windows). RAM is the default to avoid SSD wear; an optional disk-backed buffer (`buffer_storage = "disk"`) is available in Settings for long replays on low-RAM PCs.

### Why our own trimmed FFmpeg 9.1?

**TL;DR:** Every install gets the same video tools, whatever your system ships, and the download stays small.

The build keeps only the codecs, muxers and filters Nyxov uses, with no network. The same FFmpeg on every distro means no RPM Fusion and only hardware paths we tested. Libraries carry a `-nyxov` suffix, so they never clash with a system FFmpeg. The Windows bundle is 24 MB. A startup gain is (not measured yet). Build and pins: `tools/ffmpeg/`.

### Why Opus and one track per app?

**TL;DR:** You can turn the game down and your friends up after the fact, and the sound stays small.

Opus is small and good at 128 kbit/s stereo per track by default (20 ms blocks). Compression level 5 for live tracks cut audio CPU by 31 % on the CS2 bench. A track with no sound costs almost no CPU: after five silent blocks it reuses the last silent packet instead of encoding. Per-app capture: PipeWire on Linux, WASAPI process loopback on Windows 11.

### Why Rust and gpui-fast?

**TL;DR:** The recorder must be light, so it is a small native program. The window is drawn on the GPU and does nothing when closed.

Rust for the daemon and the UI. The UI uses `gpui-kit` on gpui-fast (our fork of the GPU-drawn gpui engine, retained mode: only changed views redraw). The UI is a separate process that starts on demand and exits when its window closes, so a closed window costs nothing. Open and idle (KDE Wayland): GPU 38.4 to 38.6 %, UI CPU under 1 %. Fat LTO (link-time optimisation across all code) made the UI 79.6 to 54.6 MB and the daemon 19.7 to 12.0 MB, with FPS and CPU tied. The cost of a window resized 85 times a second is 33 % of a core.

### Why does the player decode on the GPU?

**TL;DR:** Playing a clip uses little power because the graphics card decodes and scales the picture.

On NVIDIA with Linux, NVDEC frames are scaled on the GPU and handed to the UI without a copy through memory. 1080p60 H.264 in a window: 30 % of one core at the start, 4.5 % now (mpv takes 3.3 %). Full screen: 13.5 % to 3.7 % (mpv 3.1 %). It uses less graphics memory than mpv (225 against 375 MiB) and frees most of it after 30 s of pause. Windows also keeps the picture on the card: about 10.1 % of a core at 58.5 of 60 fps (CPU decode 62 to 97 %). VA-API (AMD, Intel) on Linux still copies through memory. Steps: [docs/OPTIMIZATIONS.md](docs/OPTIMIZATIONS.md#player).

### Why only the newest versions?

**TL;DR:** Newer tools are faster and have fewer bugs, so Nyxov follows them. Older setups work if they can, and no promises.

Policy: Nyxov targets the latest Rust, gpui, FFmpeg (9.1), drivers and desktops, and the native path of each OS. Older setups are best effort. This is why Ubuntu 22.04 and Linux Mint 21 are too old (glibc 2.36 and PipeWire 0.3.65 are the floor) and Windows 10 is not tested (per-app audio needs Windows 11).
