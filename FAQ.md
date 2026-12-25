# FAQ

Short answers first, details after. "(not tested yet)" means it is built but has not run on real hardware. I test on one PC: Ryzen 5 5600X, RTX 2060, Windows 11 and CachyOS.

Something broken? Look in [known issues](KNOWN_ISSUES.md) first.

## Contents

- **[Getting started](#1-getting-started):** [Windows](#windows-quick-start) · [Linux](#linux-quick-start) · [where clips go](#where-are-my-clips) · [delete old clips](#can-nyxov-delete-old-clips-for-me) · [replay length](#how-long-is-the-replay) · [change the keys](#how-do-i-change-the-keys) · [save key per desktop](#how-do-i-set-the-save-key-on-my-desktop) · [turn off or uninstall](#how-do-i-turn-it-off-or-uninstall-it)
- **[Recording and clips](#2-recording-and-clips):** [clip or full recording](#what-is-the-difference-between-saving-a-clip-and-a-full-recording) · [mark a moment](#can-i-mark-a-moment-in-a-long-recording) · [MP4 and MKV](#why-are-clips-mp4-and-recordings-mkv) · [only one game](#can-i-record-only-one-game) · [screen-share dialog](#why-does-it-ask-to-share-my-screen-on-linux) · [in-game overlay](#is-there-an-in-game-overlay) · [go through new clips](#can-i-go-through-my-new-clips-quickly) · [clips on kills](#can-nyxov-save-clips-on-kills-or-name-clips-after-the-game-event)
- **[Sound](#3-sound):** [microphone](#does-it-record-my-microphone) · [save by voice](#can-i-save-a-clip-with-my-voice) · [only one app](#can-i-record-only-one-apps-sound) · [silent clip](#why-is-my-clip-silent-or-missing-an-apps-sound)
- **[Sharing and file size](#4-sharing-and-file-size):** [clip size](#how-big-is-a-clip) · [Discord](#how-do-i-share-a-clip-on-discord) · [GIF](#can-i-export-a-gif)
- **[Performance](#5-performance-and-your-games):** [FPS cost](#does-it-slow-my-game) · [other recorders](#how-does-nyxov-compare-to-medal-the-nvidia-app-steelseries-gg-and-obs) · [NVIDIA profile file](#what-is-the-nvidia-profile-file-nyxov-writes-on-linux)
- **[Graphics cards and systems](#6-graphics-cards-and-systems):** [GPUs](#which-gpus-are-supported) · [Linux distros and desktops](#which-linux-distros-and-desktop-environments-are-supported) · [Windows](#how-does-nyxov-work-on-windows)
- **[Privacy and safety](#7-privacy-and-safety):** [uploads](#privacy-and-uploads) · [license](#what-is-the-license)
- **[Troubleshooting](#8-troubleshooting):** [report a bug](#how-do-i-report-a-bug)
- **[Engineering decisions](#9-engineering-decisions):** why it is built this way

## 1. Getting started

### Windows quick start

Run the installer, play, and press `Alt+F10` when something good happens.

1. Download [`nyxov-windows-x64-setup.exe`](https://github.com/spizganed/nyxov/releases/latest/download/nyxov-windows-x64-setup.exe) and run it. It installs for your user only and needs no admin rights. Because the installer is not signed, Windows may show "Windows protected your PC": click **More info**, then **Run anyway**, or verify the file against [`SHA256SUMS`](https://github.com/spizganed/nyxov/releases/latest/download/SHA256SUMS). No installer wanted? Unzip the [portable version](https://github.com/spizganed/nyxov/releases/latest/download/nyxov-windows-x64-portable.zip) and start `nyxov-ui.exe`.
2. The setup asks for language, theme, capture, audio, GPU, save key and startup. After that Nyxov sits in the tray.
3. Your clips are in `Videos\Nyxov` and in the Nyxov window.

### Linux quick start

Run the AppImage, play, and press `Alt+F10` (`Alt+F9` on GNOME) when something good happens.

1. Download [`nyxov-x86_64.AppImage`](https://github.com/spizganed/nyxov/releases/latest/download/nyxov-x86_64.AppImage) and start it. It adds itself to your app menu.
2. Go through the setup. On Wayland your desktop asks [which screen to share](#why-does-it-ask-to-share-my-screen-on-linux), once.
3. On Hyprland and sway, [add one line for the save key](#how-do-i-set-the-save-key-on-my-desktop).
4. Your clips are in `~/Videos/Nyxov` and in the Nyxov window.

```sh
chmod +x nyxov-*.AppImage && ./nyxov-*.AppImage
```

Prefer a `.deb`, `.rpm` or Arch `PKGBUILD`? See the [install guide](docs/INSTALL.md). For Wayland, X11 and desktop setup details, see the [Linux guide](https://spizganed.github.io/nyxov/linux.html).

### Where are my clips?

In the `Nyxov` folder inside your Videos folder, named by date and time. The Nyxov window shows them all, and you can trim, shrink and share them there.

To use another folder, change **Clip folder** in Settings > Clips & Storage. On Windows the default follows your Videos folder, which OneDrive may move.

Each clip is also tagged with its game: the app that had the focus for most of the clip. The search box finds clips by it. On KDE and GNOME, Nyxov cannot see the focus of native Wayland windows. It goes by the sound there, and some clips get no game.

### Can Nyxov delete old clips for me?

Yes, on Linux, if you turn it on: Settings > Clips & Storage > **Delete old clips**. It is off by default, and not available on Windows or in the Flatpak.

Set an age, a total size, or both. Nyxov first shows how many clips would go. From then on it moves old clips to the Trash after each save, oldest first, at most 50 at a time.

- **Always stays:** clips with a star, clips you edited or renamed, shrunk files, full recordings, clips from the last 24 hours, open clips, and any file Nyxov did not save as a clip.
- **Restored or copied clips** are safe for 24 hours, then the limits count again. Give them a star to keep them.
- **The size limit** also counts clips from the last 24 hours and open ones. The other files that stay do not count.
- **Disk space** comes back only when you empty the Trash.
- **When in doubt, nothing goes:** if Nyxov cannot read your stars or the clip folder, or the drive has no Trash it can use, it deletes nothing.

### How long is the replay?

60 seconds by default. Change **Replay length** in Settings > Capture & Video: 15 seconds to 5 minutes with one click, or your own value up to 1 hour.

A longer replay uses more memory: about 190 MB per minute at 25 Mbit/s. The video stays at a limit: 25 Mbit/s at 1080p and 60 FPS, more at a higher resolution or frame rate. Calm scenes need less. With a fixed bitrate the setting shows an estimate.

Nyxov keeps up to 2 GB of the replay in RAM and moves the older part to your drive (tested on Linux and Windows). It leaves 5 GB of the drive free; with less than that, the replay stays in RAM. If the full length does not fit, the setting shows how much the replay holds. A shorter replay, such as the default 60 seconds, writes nothing to the drive.

### How do I change the keys?

In Settings > Hotkeys. On Wayland your desktop owns the keys, so [the steps depend on your desktop](#how-do-i-set-the-save-key-on-my-desktop).

| Action | Default | On GNOME |
| --- | --- | --- |
| Save a clip | `Alt+F10` | `Alt+F9` |
| Pause or resume the replay | `Alt+F8` | `Alt+F11` |
| Start or stop a full recording | `Alt+F7` | `Alt+F12` |

A single key like `Home` or `F9` can be a shortcut too (tested on Hyprland, sway and X11). It also fires while you type it in a chat, and Settings warns you about that. If another app already holds your key, such as NVIDIA Instant Replay on `Alt+F10`, Settings says so.

### How do I set the save key on my desktop?

On Windows, X11 and KDE it just works. GNOME usually needs nothing either. Hyprland and sway need one line in their config.

**KDE Plasma:** nothing to set. Change it with **Change shortcut** in Nyxov or in the Plasma System Settings.

**GNOME:** the key is `Alt+F9`, because GNOME uses `Alt+F10` itself. It needs `gnome-control-center`. If the key does nothing, add a shortcut that runs `nyxov clip` in the GNOME Settings > Keyboard ([known issue](KNOWN_ISSUES.md#linux)).

**Hyprland 0.57 and newer**, in `hyprland.lua`:

```lua
hl.bind("ALT + F10", hl.dsp.global("io.github.spizganed.Nyxov:save-clip"))
```

**Older Hyprland**, in `hyprland.conf`:

```conf
bind = ALT, F10, global, io.github.spizganed.Nyxov:save-clip
```

**sway**, in your sway config:

```conf
bindsym Alt+F10 exec nyxov clip
```

**Other desktops:** bind the command `nyxov clip` in the shortcut settings of your desktop. As a last resort, join the `input` group and turn on **Input devices** in Settings. Nyxov then reads the key from your keyboard directly. Do not use that with anti-cheat games.

If no key is set, the Nyxov window says "Save key not bound" and shows what to do. More in the [install guide](docs/INSTALL.md#save-key-per-desktop).

### How do I turn it off or uninstall it?

Pause it with `Alt+F8` (`Alt+F11` on GNOME) or the tray icon. If you uninstall Nyxov, your clips and settings stay.

- **Keep it from starting with the PC:** turn off **Start with system** in Settings > App & Appearance.
- **Pause while the PC is locked:** the replay pauses by itself while the PC is locked (tested on KDE). Turn it off with **Pause when locked** in Settings > Capture & Video. Full recordings keep running.
- **Uninstall on Windows:** Windows Settings > Apps > Nyxov > Uninstall. Portable version: turn off **Start with system**, quit Nyxov from the tray and delete the folder.
- **Uninstall the AppImage:** Settings > System & About > **Remove Nyxov from this PC**.
- **Uninstall a package:** `sudo apt remove nyxov`, `sudo dnf remove nyxov` or `sudo pacman -R nyxov`.

Settings live in `%APPDATA%\nyxov` on Windows and `~/.config/nyxov` on Linux. To remove the AppImage by hand, see [Uninstall](README.md#uninstall).

## 2. Recording and clips

### What is the difference between saving a clip and a full recording?

A clip is what just happened. A full recording is what happens from now on, until you stop it.

- **Clip** (`Alt+F10`): saves the last minute, or whatever length you set.
- **Full recording** (`Alt+F7`): press once to start, again to stop.
- **Short clip**: set a **Short save key** and **Short clip length** in Settings > Hotkeys to save only the last seconds. The clip can come out a little longer. Tested on KDE, Windows and X11. KDE asks before it gives Nyxov a new key, and no Nyxov key works until you answer.

In a terminal: `nyxov clip --last 30`.

### Can I mark a moment in a long recording?

Yes. Set a **Marker key** in Settings > Hotkeys and press it during a full recording, or run `nyxov marker`. The editor shows a tick for each marker, and `N` and `Shift+N` jump to the next and the previous one. A saved edit has no markers. On Windows the NVIDIA App already uses `Alt+F9`, so pick another key.

### Why are clips MP4 and recordings MKV?

MP4 plays almost everywhere, so it is good for sharing. MKV still plays if the PC crashes in the middle of a long recording.

If you want clips as MKV too, change **File type** in Settings > Clips & Storage. Full recordings are always MKV. Both keep your separate audio tracks.

### Can I record only one game?

Yes. In Settings > Capture & Video, choose **Specific apps** and add your game. Nyxov then records only while it runs.

**Desktop** records all the time, and **Manual** only after you resume it yourself.

This sets when Nyxov records, not what it sees. It always captures a whole monitor, not one window.

### Why does it ask to share my screen on Linux?

Because Wayland does not let apps read the screen without your permission. It is the same dialog as for screen sharing in a browser. Nyxov remembers your choice, so later starts do not ask again. On X11 and Windows there is no dialog.

### Is there an in-game overlay?

Nothing goes into your game: no injection, no hooks. You hear a short sound when a clip is saved.

There is also a small note in a screen corner, off by default: **On-screen note** in Settings > Notifications. It says for about 2 seconds that a clip is saved, a recording starts or stops, or something failed. It is a window of Nyxov, not of the game, and takes no clicks and no focus.

- **Windows 11:** the note is not in your clips. In CS2 it cost no measurable FPS ([numbers](docs/BENCHMARKS.md)).
- **Linux:** the note is also in your clips. It works on KDE Plasma. Hyprland, Sway, COSMIC and X11 are not tested yet. GNOME on Wayland does not allow such windows.
- **Exclusive full screen on Windows:** a game in this mode can cover the note. The sound still plays.

There is also a notification for each saved clip, off by default: **Desktop notification on save** in Settings > Notifications (on Windows not tested yet). KDE [hides it while Nyxov records](KNOWN_ISSUES.md#linux). You can turn the sounds and the warnings off on the same page.

### Can I go through my new clips quickly?

Yes. Turn on **Review new clips** in Settings > Clips & Storage. The library then shows **Review** when there are new clips. It plays them one by one: Enter keeps a clip, B stars it, Del moves it to the Trash (Ctrl+Z brings it back).

### Can Nyxov save clips on kills, or name clips after the game event?

No. Nyxov never looks inside the game, so it cannot see a kill. Staying outside also gives anti-cheat nothing to flag. You can rename and star clips in the library.

## 3. Sound

### Does it record my microphone?

Yes, by default, on its own **Mic** track. You can mute it later without touching the game sound.

To never record it, turn off **Record microphone** in Settings > Audio.

Nyxov warns you when your microphone does not work, for example because the Windows privacy settings block it (not tested yet).

### Can I save a clip with my voice?

Yes. Turn on **Save by voice** in Settings > Audio and say "Jarvis, clip that", or pick your own English words. It is off by default.

- It listens on your PC only. No sound is sent anywhere.
- The first time it downloads the speech recognition ([Vosk](https://alphacephei.com/vosk/)): 48 MB on Linux, 56 MB on Windows.
- While on, it needs about 150 MB of memory. It sleeps while nobody talks.
- It needs **Record microphone**. Words that sound alike can save a clip too.
- Tested on Linux with computer voices. Windows is not tested yet. The Microsoft Store version does not have it.

### Can I record only one app's sound?

Yes. Each app gets its own track, so you can mute the rest in the editor or change their volume.

- **Never record an app:** add it to **Excluded apps** in Settings > Audio.
- **Record less from the start:** pick a preset there, such as **Game only** or **Game + Mic**.
- **Good to know:** when you save an edit, the tracks are mixed into one.

Separate tracks need Linux or Windows 11. Windows 10 records Desktop + Mic (not tested yet).

### Why is my clip silent, or missing an app's sound?

Most often the app is excluded, its track is muted, or it made no sound before you saved.

1. Look at **Excluded apps** and the preset in Settings > Audio.
2. Open the clip in the editor and check that the track is not muted or at 0 volume.
3. Still silent? [Send me a report](#how-do-i-report-a-bug).

## 4. Sharing and file size

### How big is a clip?

It depends on what is on the screen. A calm menu makes a small file, an explosion makes a big one, because Nyxov keeps the quality steady instead of the size. The average clip size is not measured yet. For smaller files, set **Quality** to **Small** or lower the frame rate in Settings > Capture & Video. For a clip you already have, use [Shrink](#how-do-i-share-a-clip-on-discord).

### How do I share a clip on Discord?

Point at the clip in the library, press the share button and pick **Fit into Discord (20 MB)**. Then paste it into Discord. In the editor, **Copy for Discord** does the same, with your cuts and your sound mix.

Small clips are converted too: you get H.264 video with one sound track. The plain **Copy** gives you the recorded file, often with several sound tracks, and in HEVC on RTX 40, RTX 50 and most AMD and Intel cards. That can freeze or stay silent in Discord. To record files that play in more places from the start, set **Video format (codec)** to **H.264** in Settings > Capture & Video.

- **Other sizes:** 25, 50 or 500 MB (Nitro), or your own from 1 to 4000 MB.
- **Formats:** MP4, MKV or WebM. A shrunk MP4 plays in Discord, browsers and phones.
- **Replace Original** swaps the clip for the shrunk file.
- **Prefer a link?** Upload to Litterbox, Catbox, Gofile, Pomf, qu.ax or tmpfiles.org, no account needed. Or connect your own Streamable account in Settings > Clips & Storage (the upload itself is not tested yet). Streamable has no official upload for other apps, so it can stop working at any time. "Link hosts" on the same page sets which sites the share button offers. With only one, it uploads right away.

From a terminal: `nyxov shrink clip.mkv --target 25`.

### Can I export a GIF?

Yes. Trim the clip to 15 seconds or less, open **Save & Share** and pick **GIF** as the format. A GIF has no sound and is often bigger than an MP4 of the same part.

## 5. Performance and your games

### Does it slow my game?

A little. In my Counter-Strike 2 test it cost 5.6 % of the frames per second on Windows and 3.8 % on Linux, the least of all recorders I tested (on Linux a tie with GPU Screen Recorder).

| Windows 11 | FPS lost | CPU, share of one core | Memory | Video memory |
| --- | ---: | ---: | ---: | ---: |
| **Nyxov** | 5.6 % | 3 % | 323 MB | 147 MB |
| NVIDIA App | 7.2 % | 8 % | 691 MB | 711 MB |
| OBS Studio | 7.5 % | 16 % | 504 MB | 217 MB |
| Medal | 14.0 % | 21 % | 1364 MB | 257 MB |
| SteelSeries GG | 15.2 % | 20 % | 1247 MB | 246 MB |

| Linux (KDE, Wayland) | FPS lost | CPU, share of one core | Memory | Video memory |
| --- | ---: | ---: | ---: | ---: |
| **Nyxov** | 3.8 % | 4 % | 330 MB | 125 MB |
| GPU Screen Recorder | 4.0 % | 9 % | 373 MB | 151 MB |
| OBS Studio | 14.3 % | 37 % | 505 MB | 266 MB |

- All ran in the tray with the same settings: H.264, 25 Mbit/s, 1080p60. SteelSeries GG has no bit rate setting and recorded 33 Mbit/s. A difference under 1 % is a tie.
- On Windows the open Nyxov window adds about 80 MB. Close it and that is gone.
- Saving a clip while you play costs no measurable FPS.
- Recording at 165 fps [costs about twice as much](KNOWN_ISSUES.md#recording) as 60 fps.

This is one PC and one game at 1080p. AMD, Intel, 1440p and 4K are not measured yet. Method and all numbers: [benchmarks](docs/BENCHMARKS.md).

### How does Nyxov compare to Medal, the NVIDIA App, SteelSeries GG and OBS?

Nyxov cost the least FPS, CPU and memory in my test on Windows, against the NVIDIA App, OBS, Medal and SteelSeries GG. On Linux it is a tie with GPU Screen Recorder in FPS, with half the CPU, and both are far ahead of OBS. The numbers are in [the tables above](#does-it-slow-my-game).

What the others have and Nyxov does not: clips that save themselves on a kill (Medal, SteelSeries GG, the NVIDIA App in some games), an overlay in the game, streaming (OBS, GPU Screen Recorder), and cards from AMD and Intel that are tested.

Feature table: [comparison](https://spizganed.github.io/nyxov/compare.html). Method: [benchmarks](docs/BENCHMARKS.md).

### What is the NVIDIA profile file Nyxov writes on Linux?

A small file that keeps your NVIDIA card at full memory speed while Nyxov records. Without it, the driver slows the memory down a bit.

In Counter-Strike 2 it cut the cost from -9.9 % to -8.6 % FPS. It applies only to Nyxov's recorder and only with NVIDIA's own driver. Laptops and battery use are not tested yet.

To remove it, turn off **Full GPU speed (NVIDIA)** in Settings > Capture & Video. Uninstalling removes it too. The file is `~/.nv/nvidia-application-profiles-rc.d/20-nyxov-cuda-no-stable-perf-limit`.

## 6. Graphics cards and systems

### Which GPUs are supported?

NVIDIA GTX 16 and RTX 20 or newer, AMD RX 5000 or newer, and Intel. I tested an RTX 2060, and one user an RTX 5070 on Windows 11. The rest should work but is not tested yet.

| Your card | What happens |
| --- | --- |
| **NVIDIA** GTX 16, RTX 20 and newer | Records on the GPU. RTX 2060 and RTX 5070 (Windows) tested, the others should work (not tested yet) |
| **NVIDIA** GTX 750, 900 and 10 | Should record on the GPU, at up to 1080p (not tested yet). The GT 1030 has no video encoder |
| **AMD** RX 5000 and newer | Should record on the GPU (not tested yet). The RX 6400 and RX 6500 XT have no video encoder |
| **Intel** with Quick Sync | Should record on the GPU (not tested yet) |
| **Too old:** NVIDIA GTX 400 and 500, most GTX 600 and 700, AMD HD 6000 and older | Records on another GPU in your PC, or on the CPU |
| **Unknown GPU or virtual machine** | Records on the CPU, at 1080p and 30 fps |

Recording on the CPU can lower your FPS, and Nyxov shows a warning when it does that by itself.

To choose yourself, use **Encoder** in Settings > Capture & Video: Auto, one of your GPUs, or the CPU. With two GPUs, Auto on Linux takes the one that drives your display. On Windows it takes the graphics card before the graphics chip of the processor (both not tested yet).

Got an AMD or Intel card? [Your report](#how-do-i-report-a-bug) helps a lot.

### Which Linux distros and desktop environments are supported?

Most current ones should work. You need glibc 2.36 and PipeWire 0.3.65 or newer, which is Debian 12 level. Ubuntu 22.04 and Linux Mint 21 are too old.

- **Tested on CachyOS with NVIDIA:** KDE Plasma 6.8, GNOME 51, Hyprland 0.57, sway 1.12 and Cinnamon 6.8 (X11).
- **Tested in a virtual machine:** Ubuntu 24.04 with GNOME 46 and Ubuntu 26.04 with GNOME 50.
- **Other desktops:** not tested yet. Tell me how it goes.

On Arch and CachyOS, use [my pacman repository](docs/INSTALL.md#with-pacman-recommended) or the AppImage. For other distros see the [install guide](docs/INSTALL.md), and for Wayland/X11 setup see the [Linux guide](https://spizganed.github.io/nyxov/linux.html).

### How does Nyxov work on Windows?

Windows 11 is fully supported, with the same features as Linux. The exception is [deleting old clips](#can-nyxov-delete-old-clips-for-me), which is Linux only.

Nyxov uses the screen capture, sound and hotkeys that Windows itself offers. It injects nothing, hooks nothing and never opens the game's process, so anti-cheat has nothing to flag.

Windows 10 is not tested yet.

## 7. Privacy and safety

### Privacy and uploads

Your clips stay on your PC unless you upload one yourself. Nyxov has no account, no telemetry and no ads.

It goes online for three things only:

- **Uploads you start,** to Litterbox, Catbox, Gofile, Pomf, qu.ax or tmpfiles.org, or to your Streamable account if you connect one. I do not run these hosts. The Streamable password stays in the keyring of your system and goes to Streamable only.
- **The update check,** which asks GitHub for the latest release. Set it to **Off** in Settings > System & About > Updates if you do not want it.
- **Save by voice,** if you turn it on: it downloads the speech recognition once, from GitHub and alphacephei.com. Your voice stays on your PC.

The details are on the [privacy page](https://spizganed.github.io/nyxov/privacy.html).

### What is the license?

Nyxov is free and open source under the [MIT license](LICENSE).

The downloads include my own build of FFmpeg, which is under the GPL. Its licences and a link to its source come with it (`FFmpeg-SOURCE.txt`). It does not touch the FFmpeg of your system.

## 8. Troubleshooting

### How do I report a bug?

Open Settings > Troubleshooting, press **Copy report** and paste it into a [GitHub issue](https://github.com/spizganed/nyxov/issues). The report hides your home path and user name.

If the app does not open, run `nyxov doctor report` in a terminal. It gives you the same report.

If your clips are too large, look wrong or do not play, press **Test everything** on the same page (or run `nyxov doctor full`) and add its result too (not tested yet on AMD and Intel). Start Nyxov first. The test saves a short clip and a short recording of your screen, shrinks one, checks the files and deletes them. Then it records a test picture with each video codec of your graphics card. It takes about a minute. Nothing leaves your PC. You may hear the save sound. While "Delete old clips" is on, the test saves no clip, because each new clip can move old ones to the Trash.

If I ask for more detail (not tested yet on every system):

1. Open Settings > **Troubleshooting** and raise **Log detail**.
2. Make the problem happen again.
3. Press **Copy debug report**.
4. Reset the switches with the arrow next to each one. They can make recording slower or fail.

## 9. Engineering decisions

For the curious. How it all works is in [the tech overview](docs/TECH.md), and what I tuned, tried and dropped is in [the optimizations](docs/OPTIMIZATIONS.md). All numbers come from [the benchmarks](docs/BENCHMARKS.md), measured on my one test PC.

### Why capture the screen the way each system does it?

It is fast, and it keeps Nyxov out of your game. That means the ScreenCast portal and PipeWire on Wayland, and Windows Graphics Capture on Windows, with DXGI as the fallback. On NVIDIA the frames go to the encoder without a trip through the CPU.

### Why hardware encoders first, and the CPU as a real option?

Your graphics card has a part made just for video, so recording barely touches the CPU. The CPU encoder (libx264) is there for PCs without a usable GPU encoder, because a clip is better than no clip.

Which one should you pick in Settings?

- **Auto** is right for most people. It uses your GPU, and the CPU only when no GPU can record.
- **CPU (libx264)** helps when GPU recording does not work. It needs a lot more CPU, which can lower your FPS, and it records H.264 only.

In Counter-Strike 2 on Linux, the CPU encoder used 93 % of one core against 5 %. It cost fewer FPS there (-5.6 % against -9.1 %), because the graphics card was the limit. Other games can differ. If your games slow down, switch back to Auto.

### Why not a fixed bitrate?

A fixed bitrate wastes data on calm scenes. Nyxov aims for a quality instead and stops at a limit: 25 Mbit/s at 1080p and 60 FPS, 35 at 120 FPS, 38 at 1440p and 60 FPS. Only the hardest scenes, such as fireworks, reach it. Then the picture gets a little softer and the file does not grow.

I tested this on an RTX 2060. AMD on both systems and Intel on Windows use the same limit (not tested yet). Intel on Linux records with constant quality and no limit, because some Arc cards there fail with a limit.

To change it, open Settings > Capture & Video. **Quality** moves the quality and the limit together. Under **Advanced video settings**, CBR gives a fixed bitrate and CQP gives constant quality without a limit.

### Why keep the replay in RAM as encoded video?

Encoded video is small, and RAM saves your SSD from constant writing. In a 2-hour test on Windows with a save every 10 minutes, the memory stayed flat. If you are low on RAM and want a long replay, set **Replay buffer storage** to **Disk** in Settings > Capture & Video.

### Why my own trimmed FFmpeg 9.1?

So every install has the same codecs, whatever your system ships. It holds only what Nyxov uses and has no network code. The Windows bundle is 24 MB. Only the Arch package uses your system's FFmpeg.

### Why Opus and one track per app?

So you can turn the game down and your friends up after the fact. Opus keeps that small, at 128 kbit/s per track. A tuned setting for live tracks cut the CPU use for audio by 31 %.

### Why Rust and gpui-fast?

The recorder has to be light, so it is a small native program. The window is a separate program, drawn on the GPU, that quits when you close it. Open and idle, it uses under 1 % of a CPU core (KDE Wayland).

### Why does the player decode on the GPU?

It keeps the CPU free. On Linux with NVIDIA, a 1080p60 clip in a window takes 4.5 % of one core, down from 30 % in the first version (mpv takes 3.3 %). On Windows it is about 10.1 %. On AMD and Intel under Linux the picture still takes a detour through memory.

### Why only the newest versions?

Newer tools are faster and have fewer bugs, so I build for the latest Rust, FFmpeg, drivers and desktops. Older setups are best effort: they may work, but I do not promise it.
