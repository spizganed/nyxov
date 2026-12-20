# FAQ

## Why are there no in-game overlays?

Overlays can trigger anti-cheat systems. Wayland, X11 and each desktop handle overlays in different ways. Nyxov plays a short low-latency audio chime and can show a desktop notification. Both work everywhere.

## Which Linux distros and desktop environments are supported?

Nyxov is developed on CachyOS with KDE Plasma. It uses standard `xdg-desktop-portal` and PipeWire, and it has an X11 capture path. It is tested on KDE Plasma 6.8, GNOME 51, Hyprland 0.57, sway 1.12 and Cinnamon 6.8 (X11), all on CachyOS with an NVIDIA GPU. Other desktops are not tested yet, so please report problems. The Linux packages bundle their own FFmpeg and need glibc 2.36+ and PipeWire 0.3.65+ (Debian 12 level). On Arch and CachyOS, use the AppImage or build the release `nyxov.PKGBUILD`, which links the FFmpeg your system has. Some compositors have no `GlobalShortcuts` portal. See the next section.

## How do I set the save key on my desktop?

- KDE Plasma: the `GlobalShortcuts` portal binds `Alt+F10`. Click **Change shortcut** in Nyxov Settings (or change it in Plasma System Settings).
- GNOME: the portal binds the key. It needs `gnome-control-center`. Without it, bind `nyxov clip` in Settings > Keyboard. GNOME uses `Alt+F10` for "Toggle maximization", so the default save key on GNOME is `Alt+F9`. GNOME also uses `Alt+F7` and `Alt+F8` for move and resize, so the toggle keys default to `Alt+F11` (buffer) and `Alt+F12` (recording) there. If your save key is a GNOME shortcut, the app footer and `nyxov doctor` show a warning. Pick another key in Nyxov, or remove that shortcut in Settings > Keyboard > Keyboard Shortcuts. In our GNOME 51 test the portal bound the keys but GNOME did not pass the key presses on; a shortcut that runs `nyxov clip` in Settings > Keyboard worked.
- Hyprland: add `hl.bind("ALT + F10", hl.dsp.global("io.github.spizganed.Nyxov:save-clip"))` to `hyprland.lua` (Hyprland 0.57 and newer), or `bind = ALT, F10, global, io.github.spizganed.Nyxov:save-clip` to `hyprland.conf` (older versions).
- sway: add `bindsym Alt+F10 exec nyxov clip` to the sway config. sway has no `GlobalShortcuts` portal.
- X11: Nyxov grabs the key itself.
- Other desktops: bind `nyxov clip` in the desktop shortcut settings. Or set `evdev = true` under `[hotkey]` and join the `input` group. Nyxov then reads the key from `/dev/input/event*`.

When no key is bound, `nyxov-ui` shows "Save key not bound" and the bind line for your desktop. `nyxov doctor` shows the `GlobalShortcuts` state.

## Which GPUs are supported?

- NVIDIA GTX 16xx and RTX 20xx and newer, through NVENC.
- AMD RX 5000 and newer, through VA-API (not tested yet). The RX 6400 and RX 6500 XT have no hardware encoder.
- Intel QuickSync, through VA-API (not tested yet).
- Older GPUs: a GPU without a hardware encoder cannot record on the GPU. That covers NVIDIA GTX 400/500, AMD HD 6000 and older, and Kepler cards (most GTX 600/700; the GTX 750 and 750 Ti are Maxwell), whose last driver (470) is too old for Nyxov's NVENC. Nyxov then uses the next GPU with an encoder, else encodes with libx264 on the CPU and shows a warning. A GPU that Nyxov has no profile for (a virtual machine, another vendor) records the same way, at 1080p30. `nyxov doctor` tells you which one it picked. To choose yourself, open Settings > Encoder: Auto, one entry per detected GPU, or CPU (libx264, software). On a PC with two GPUs, Auto uses the GPU that drives your display (not tested yet). A change applies after the daemon restarts.

Per-GPU defaults live in `profiles/gpus/`. Pull requests are welcome. See `CONTRIBUTING.md`.

All benchmark numbers so far come from one PC: Ryzen 5 5600X, RTX 2060, Windows 11 and CachyOS with KDE Plasma. AMD and Intel GPUs have not been measured yet. If you run one, a `nyxov doctor --report` file in an issue helps the most.

## Why are clips MP4 and recordings MKV?

Clips get shared, and MP4 plays almost everywhere. They are fragmented MP4, so a clip still plays if the save is cut off. Full recordings are MKV: a recording cut off by a crash or a power loss still plays. Both hold many Opus audio tracks, and trim and track mute do not re-encode. You can switch clips to MKV in Settings. Use Shrink to make a small file for sharing.

## Privacy and uploads

Nyxov is local-first. It sends no data to Nyxov servers. Clips leave your PC only when you upload one to a public link host (Litterbox, Catbox or Gofile, no account). The update check asks GitHub for the latest release; you can turn it off in Settings.

## How does Nyxov work on Windows?

Windows 11 is fully supported, from the same codebase and with the same features as Linux. Nyxov captures with Windows Graphics Capture by default (DXGI Desktop Duplication as a fallback), records per-app audio with WASAPI process loopback plus your mic, and registers the save key with `RegisterHotKey`. It finds running games with a Toolhelp process scan: no DLL injection, no hooks and no `OpenProcess`, so it is anti-cheat safe. The per-user installer (`Nyxov-<ver>-windows-x64-setup.exe`) bundles the DLLs of Nyxov's own FFmpeg 9.1 build.

## How does Nyxov compare to Medal, the NVIDIA App, SteelSeries GG and OBS?

On Windows 11 in Counter-Strike 2, Nyxov and OBS Studio 33 cost about the same FPS (-8.7 % and -9.2 %). Nyxov uses 4-5 % of one CPU core against 12 % and 472 MB of memory against 544 MB, both in the tray. The Nyxov window adds about 120 MB while it is open and nothing once you close it, because the UI is a separate process.

An older round (Nyxov 0.1.0, Valorant) measured the others: SteelSeries GG Moments 1897 MB, Medal.tv 1525 MB, NVIDIA App 892 MB. Those runs used another game and setup, so compare them with care. The method and all numbers are in [docs/BENCHMARKS.md](docs/BENCHMARKS.md).

## Can Nyxov save clips on kills, or name clips after the game event?

No. That needs game memory reads, injected code or a game-specific API, and Nyxov stays outside the game so anti-cheat has nothing to flag. Clips are named by date and time. You can rename and star them in the library.

## What is the license?

Nyxov is MIT. The Windows installer and the Linux packages (AppImage, deb, rpm, tarball) bundle Nyxov's own GPL FFmpeg build, with its licences, build info and source link (`FFmpeg-SOURCE.txt`). Libraries carry a `-nyxov` suffix, so they never clash with the system FFmpeg.

## How do I report a bug?

Open Settings > System & About and press **Copy report** (or **Save report**). The same report comes from `nyxov doctor --report`. It redacts your home path and user name. Paste it into a [GitHub issue](https://github.com/spizganed/nyxov/issues). Check [KNOWN_ISSUES.md](KNOWN_ISSUES.md) first.
