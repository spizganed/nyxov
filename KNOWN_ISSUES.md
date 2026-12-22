# Known issues

What does not work yet in the current version, and what you can do about it. Found something else? [Tell us](FAQ.md#how-do-i-report-a-bug).

## Hardware and systems

- **AMD and Intel GPUs are not tested yet.** We only have an NVIDIA RTX 2060. PCs with two GPUs, such as many laptops, are not tested yet either. If Nyxov records on the wrong GPU, pick the right one under **Encoder** in Settings > Capture & Video.
- **AV1 hardware encoding is not tested yet.** It needs an RTX 40, RX 7000 or Intel Arc GPU.
- **Clips and memory use are much too large with AV1 in 0.2.0.** AV1 is the default on RTX 40 and 50 cards, and 0.2.0 asks them for a far higher quality than intended. A test with a software AV1 encoder gave files about 2.4 times as large. Pick **HEVC** under **Video format (codec)** in Settings > Capture & Video. The next release fixes it.
- **AMD on Linux, HEVC at 1080p with Mesa older than 26.2:** some players may show 8 extra lines at the bottom of a clip (read from the driver source, not seen on hardware). Pick H.264 or update Mesa.
- **Only some desktops are tested.** Those are KDE Plasma, GNOME, Hyprland, sway and Cinnamon (X11) on CachyOS with NVIDIA, and GNOME on Ubuntu 24.04 and 26.04 in a virtual machine.
- **Windows 10 has no separate track for each app** (not tested yet). It records Desktop + Mic. Separate tracks need Windows 11 (build 20348 or newer).

## Linux

- **Hyprland: a clip of a still desktop can have sound but no picture.** Hyprland sends no frames while nothing on the screen changes. In a game or a video it works.
- **GNOME: the save key can do nothing if you do not log in through GDM.** It works on Ubuntu 26.04 (GNOME 50, GDM). In our GNOME 51 test with another login manager, Nyxov showed the key, but GNOME did not pass the key presses on. Add a shortcut that runs `nyxov clip` in the GNOME Settings > Keyboard instead.
- **GNOME: locking the screen ends the screen share.** The replay starts again after you unlock, but empty. A full recording ends at the lock, so start a new one.
- **KDE: no "Clip saved" notification while Nyxov records.** Plasma turns on Do Not Disturb while the screen is shared. You still hear the save sound, and warnings still show. To see the notification, turn that option off in System Settings > Notifications.
- **Your microphone can be missing in clips after a game or app closes, in 0.2.0.** It happens when you set a sound output for that app in the volume mixer. Restart Nyxov, or pause and resume the replay, before you play again. Fixed in the next release.
- **Ubuntu 22.04 and Linux Mint 21 are too old** for the Linux packages. You need glibc 2.36 and PipeWire 0.3.65 or newer.
- **There is no AUR or Flathub package yet.** Use the `nyxov.PKGBUILD` from the release, or [build the Flatpak yourself](docs/INSTALL.md#flatpak) (not tested yet).

## Recording

- **The replay starts again when the screen resolution changes,** for example when you alt-tab out of a game that runs in another resolution than the desktop. A clip then has only the time since the change. Save before you alt-tab, or run the game in the desktop resolution. The next release keeps the whole replay (tested on KDE with an NVIDIA card).
- **Long replays can be shorter than you set in 0.2.0.** The replay holds at most 2 GB. At 25 Mbit/s that is about 11 minutes. For longer, use a full recording. The next release moves what does not fit to your drive.
- **The sound of an MP4 clip can be a few hundredths of a second early in some players, in 0.2.0.** Save as MKV, or export the clip from the editor. Fixed in the next release.
- **165 fps costs about twice as much as 60 fps.** We measured -17 % game FPS against -8 %, 12 % of one CPU core against 5 %, and about 75 MB more memory (RTX 2060, Windows, Counter-Strike 2). Stay at 60 fps unless you need more.

## Windows

- **No notification after a save?** Windows hides them when they are off in Settings > System > Notifications, and can hide them while a game runs in full screen (Do not disturb). The save sound plays either way. How the notifications look is not tested yet.
- **The microphone drifted out of sync by about 3.6 s in one test run.** We could not repeat it yet and are looking into it. If it happens to you, [send a report](FAQ.md#how-do-i-report-a-bug).
