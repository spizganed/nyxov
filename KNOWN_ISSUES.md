# Known issues

What does not work yet in the current version, and what you can do about it. Found something else? [Tell me](FAQ.md#how-do-i-report-a-bug).

## Hardware and systems

- **AMD and Intel GPUs are not tested yet.** I only have an NVIDIA RTX 2060. PCs with two GPUs, such as many laptops, are not tested yet either. If Nyxov records on the wrong GPU, pick the right one under **Encoder** in Settings > Capture & Video.
- **AV1 is tested on one card only.** One user recorded Black Desert with an RTX 5070 on Windows 11 (1080p at 60 and 120 fps, version 0.3.4). I checked the clip and the log: no lost frames. AV1 on RTX 40, RX 7000 and newer, and Intel Arc is not tested yet, and neither is AV1 on Linux.
- **AMD on Linux, HEVC at 1080p with Mesa older than 26.2:** clips could have 8 extra lines at the bottom (read from the driver source). 0.3.9 has a fix that nobody has tried on an AMD card yet. If you see it, pick H.264 and [tell me](FAQ.md#how-do-i-report-a-bug).
- **Intel on Windows: each frame goes through the CPU** before Quick Sync encodes it (read from the source, not tested yet). It works, but costs more CPU than on NVIDIA.
- **Only some desktops are tested.** Those are KDE Plasma, GNOME, Hyprland, sway and Cinnamon (X11) on CachyOS with NVIDIA, and GNOME on Ubuntu 24.04 and 26.04 in a virtual machine.
- **Windows 10 has no separate track for each app** (not tested yet). It records Desktop + Mic. Separate tracks need Windows 11 (build 20348 or newer).

## Linux

- **Hyprland: a clip of a still desktop can have sound but no picture.** Hyprland sends no frames while nothing on the screen changes. In a game or a video it works.
- **GNOME: the save key can do nothing if you do not log in through GDM.** It works on Ubuntu 26.04 (GNOME 50, GDM). In my GNOME 51 test with another login manager, Nyxov showed the key, but GNOME did not pass the key presses on. Add a shortcut that runs `nyxov clip` in the GNOME Settings > Keyboard instead.
- **GNOME: locking the screen ends the screen share.** The replay starts again after you unlock, but empty. A full recording ends at the lock, so start a new one.
- **KDE: no "Clip saved" notification while Nyxov records.** Plasma turns on Do Not Disturb while the screen is shared. You still hear the save sound, and warnings still show. To see the notification, turn that option off in System Settings > Notifications.
- **Ubuntu 22.04 and Linux Mint 21 are too old** for the Linux packages. You need glibc 2.36 and PipeWire 0.3.65 or newer.
- **Arch package that you build yourself, with an NVIDIA driver older than 610: Nyxov records on the CPU.** The FFmpeg of Arch needs 610 (read from the source, not seen on hardware). GTX 750, 900 and 10 cards stop at driver 580. Use the package of my pacman repository, the AppImage or the tarball, which bring their own FFmpeg.
- **sway, Hyprland and COSMIC: a rotated monitor is recorded sideways** (read from the source, not tested yet).
- **Steam game mode (SteamOS, Bazzite) is not supported.** It has no screen share that Nyxov can use. Record in desktop mode.
- **AppImage and tarball without `wl-clipboard` or `xclip`: a copied clip leaves the clipboard when you close the window of Nyxov.** Paste first, or install the tool. The .deb, .rpm and Arch packages install both.
- **There is no AUR or Flathub package yet.** On Arch use [my pacman repository](docs/INSTALL.md#with-pacman-recommended). For a Flatpak, [build it yourself](docs/INSTALL.md#flatpak) (not tested yet).

## Recording

- **A clip that you send with the plain Copy can freeze or have no sound in Discord.** Copy gives you the recorded file, often with several sound tracks, and in HEVC on some cards. Use **Copy for Discord** in the editor, or the share button in the library and **Fit into Discord (20 MB)**, also for small clips.
- **After a change of the screen resolution, a clip keeps the size it started with.** The part in the other resolution is scaled to it, and can look stretched. Tested on KDE with an NVIDIA card.
- **165 fps costs about twice as much as 60 fps.** I measured -17 % game FPS against -8 %, 12 % of one CPU core against 5 %, and about 75 MB more memory (RTX 2060, Windows, Counter-Strike 2). Stay at 60 fps unless you need more.

## Windows

- **`nyxov doctor` can name the wrong FFmpeg.** With another FFmpeg on your PC, 0.3.9 shows the version and encoders of that one. Nyxov itself records with its own FFmpeg 9.1. The next version fixes the report. On Linux the extra `ffmpeg CLI` part and the encoder line have the same problem.
- **A game that outputs HDR itself can look too bright in a clip** (read from the source, not tested yet). The desktop and normal games are recorded with the right colours while HDR is on in Windows (tested).
- **No notification after a save?** Windows hides them when they are off in Settings > System > Notifications, and can hide them while a game runs in full screen (Do not disturb). The save sound plays either way. How the notifications look is not tested yet.
- **The microphone drifted out of sync by about 3.6 s in one test run.** I could not repeat it yet and am looking into it. If it happens to you, [send a report](FAQ.md#how-do-i-report-a-bug).
