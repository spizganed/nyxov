# FAQ

## Why are there no in-game overlays?

Overlays can trigger anti-cheat systems. Wayland, X11 and each desktop handle overlays in different ways. Revry plays a short low-latency audio chime and can show a desktop notification. Both work everywhere.

## Which Linux distros and desktop environments are supported?

Revry is developed on CachyOS with KDE Plasma. It uses standard `xdg-desktop-portal` and PipeWire, and it has an X11 capture path. Other desktops (GNOME, Hyprland, Sway) need less testing, so please report problems. The prebuilt packages need FFmpeg 8 (`libavcodec` 62), which Ubuntu 26.04 and Fedora 43 ship. On Arch and CachyOS, use the AppImage or build the release `revry.PKGBUILD`, which links the FFmpeg your system has. Some compositors have no `GlobalShortcuts` portal. See the next section.

## How do I set the save key on my desktop?

- KDE Plasma: the `GlobalShortcuts` portal binds `Alt+F10`. Click **Change shortcut** in Revry Settings (or change it in Plasma System Settings).
- GNOME: the portal binds the key. It needs `gnome-control-center`. Without it, bind `revry clip` in Settings > Keyboard. GNOME uses `Alt+F10` for "Toggle maximization", so the default save key on GNOME is `Alt+F9`. If your save key is a GNOME shortcut, the app footer and `revry doctor` show a warning. Pick another key in Revry, or remove that shortcut in Settings > Keyboard > Keyboard Shortcuts.
- Hyprland: add `bind = ALT, F10, global, dev.revry.Revry:save-clip` to `hyprland.conf`.
- sway: add `bindsym Alt+F10 exec revry clip` to the sway config. sway has no `GlobalShortcuts` portal.
- X11: Revry grabs the key itself.
- Other desktops: bind `revry clip` in the desktop shortcut settings. Or set `evdev = true` under `[hotkey]` and join the `input` group. Revry then reads the key from `/dev/input/event*`.

When no key is bound, `revry-ui` shows "Save key not bound" and the bind line for your desktop. `revry doctor` shows the `GlobalShortcuts` state.

## Which GPUs are supported?

- NVIDIA GTX 16xx and RTX 20xx and newer, through NVENC.
- AMD RX 5000 and newer, through VA-API. The RX 6400 and RX 6500 XT have no hardware encoder.
- Intel QuickSync, through VA-API. The VA-API path has had less hardware testing than NVENC.

Per-GPU defaults live in `profiles/gpus/`. Pull requests are welcome. See `CONTRIBUTING.md`.

## Why does Revry save as MKV by default?

MKV survives a crash during a buffer flush. It also holds many Opus audio tracks. Trim and track mute use stream copy, so they do not re-encode. Use Shrink to make a small MP4, MKV or WebM file for sharing.

## Privacy and uploads

Revry is local-first. It sends no data to Revry servers. Clips leave your PC only when you upload one to a public link host (Litterbox, Catbox or Gofile, no account). The update check asks GitHub for the latest release; you can turn it off in Settings.

## How does Revry work on Windows?

Windows 11 is fully supported, from the same codebase and with the same features as Linux. Revry captures with Windows Graphics Capture by default (DXGI Desktop Duplication as a fallback), records per-app audio with WASAPI process loopback plus your mic, and registers the save key with `RegisterHotKey`. It finds running games with a Toolhelp process scan: no DLL injection, no hooks and no `OpenProcess`, so it is anti-cheat safe. The per-user installer (`Revry-<ver>-windows-x64-setup.exe`) bundles the FFmpeg 8 DLLs.

## How do I report a bug?

Open Settings > System & About and press **Copy report** (or **Save report**). The same report comes from `revry doctor --report`. It redacts your home path and user name. Paste it into a [GitHub issue](https://github.com/spizganed/revry/issues).
