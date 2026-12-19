# Known issues

Problems we know about in the current version, and what to do about them. Found something else? See [How do I report a bug?](FAQ.md#how-do-i-report-a-bug).

## Hardware and systems

- **AMD and Intel GPUs are not tested yet.** All testing so far ran on an NVIDIA RTX 2060. On Linux, the VA-API encoder does not yet use the GPU that captures the screen, so a PC with two GPUs (for example a laptop with integrated and dedicated graphics) may encode on the wrong one.
- **AV1 hardware encoding is not tested yet.** It needs an RTX 40, RX 7000 or Intel Arc GPU.
- **Desktops other than KDE Plasma are not tested yet:** GNOME, Hyprland, sway and X11 sessions.
- **Windows 10 is not supported.** Per-app audio tracks need Windows 11.

## Linux

- **Switching HDR on or off while Revry records may crash KWin on NVIDIA.** We are testing this. Until then, change HDR with Revry stopped.
- **Fedora 45 and newer ship FFmpeg 9, which the `.rpm` does not support.** Use the AppImage or build from source.
- **Ubuntu 24.04 and Debian 13 are too old** for the AppImage and the `.deb`.
- **No AUR or Flathub package yet.** Use the `revry.PKGBUILD` from the release or build the Flatpak locally ([docs/INSTALL.md](docs/INSTALL.md)).

## Recording

- **Recording at 165 fps costs twice as much as 60 fps:** -17 % game FPS against -8 %, 12 % of one CPU core against 5 %, and about 75 MB more memory (RTX 2060, Windows, Counter-Strike 2). Use 60 fps unless you need more.

## Windows

- **The microphone timestamps drifted by about 3.6 s on one test run.** We could not repeat it yet and are investigating. If your mic track goes out of sync, send a report.
