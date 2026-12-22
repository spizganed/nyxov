# Known issues

Problems we know about in the current version, and what to do about them. Found something else? See [How do I report a bug?](FAQ.md#how-do-i-report-a-bug).

## Hardware and systems

- **AMD and Intel GPUs are not tested yet.** All testing so far ran on an NVIDIA RTX 2060. A PC with two GPUs (for example a laptop with integrated and dedicated graphics) is not tested yet either; if Nyxov records on the wrong one, pick the GPU in the settings under "Encoder".
- **AV1 hardware encoding is not tested yet.** It needs an RTX 40, RX 7000 or Intel Arc GPU.
- **Only some desktops are tested:** KDE Plasma, GNOME, Hyprland, sway and Cinnamon (X11) on CachyOS with NVIDIA, and GNOME on Ubuntu 24.04 and 26.04 in a virtual machine.
- **Windows 10 (not tested yet):** works with Desktop + Mic audio; per-app audio splitting requires Windows 11 (Build 20348+).

## Linux

- **Hyprland sends no frames while nothing on the screen changes.** A clip saved from a still desktop can have sound but no picture. In a game or a video it works.
- **GNOME: the save key can stay silent when you do not log in through GDM.** It works on Ubuntu 26.04 (GNOME 50, GDM). In our GNOME 51 test under another login manager Nyxov showed the binding, but GNOME did not pass the key presses on. Then bind a shortcut that runs `nyxov clip` in Settings > Keyboard.
- **GNOME ends the screen share when you lock the screen.** The replay starts again after you unlock, empty. A full recording that runs at the lock ends there.
- **KDE hides the "Clip saved" notification while Nyxov records.** Plasma turns on Do Not Disturb during screen sharing. The save sound still plays, and warnings still show. To see it, turn that option off under System Settings > Notifications.
- **Ubuntu 22.04 and Linux Mint 21 are too old** for the Linux packages (they need glibc 2.36 and PipeWire 0.3.65).
- **No AUR or Flathub package yet.** Use the `nyxov.PKGBUILD` from the release or build the Flatpak locally ([docs/INSTALL.md](docs/INSTALL.md)).

## Recording

- **Recording at 165 fps costs twice as much as 60 fps:** -17 % game FPS against -8 %, 12 % of one CPU core against 5 %, and about 75 MB more memory (RTX 2060, Windows, Counter-Strike 2). Use 60 fps unless you need more.

## Windows

- **No notification?** Nyxov hands them to Windows, which hides them when notifications are off in Settings > System > Notifications, and can hide them while a game runs in full screen (Do not disturb). The save sound does not depend on them. How they look is not tested yet.
- **The microphone timestamps drifted by about 3.6 s on one test run.** We could not repeat it yet and are investigating. If your mic track goes out of sync, send a report.
