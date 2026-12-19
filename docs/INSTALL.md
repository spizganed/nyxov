# Advanced Installation & Setup

This guide covers detailed installation steps, platform-specific notes, runtime dependencies, desktop hotkeys, and manual configuration. For the quick overview, see the [README](../README.md).

All release files and `SHA256SUMS` are published on [GitHub Releases](https://github.com/spizganed/revry/releases/latest).

## Verify downloads

```sh
sha256sum -c --ignore-missing SHA256SUMS
```

---

## Platform details

### Windows 11

Download `Revry-<ver>-windows-x64-setup.exe` and run it.

- Per-user Inno Setup installer (no admin rights required).
- Bundles `revry.exe`, `revry-daemon.exe`, `revry-ui.exe`, and FFmpeg 8 DLLs, so it needs no extra dependencies.

### AppImage (Universal Linux)

Download `Revry-<ver>-x86_64.AppImage`, make it executable, and run it (or double-click it in your file manager):

```sh
chmod +x Revry-<ver>-x86_64.AppImage
./Revry-<ver>-x86_64.AppImage
```

- Bundles FFmpeg 8 and core runtime libraries, so it works on distros shipping newer or older FFmpeg versions (including Arch and Fedora 45+).
- Built on Ubuntu 26.04: its bundled libraries need glibc 2.43, so the app and the daemon do not start on Ubuntu 24.04, Linux Mint 22 or Debian 13.
- Opening the app starts the background daemon automatically.
- The setup wizard asks whether the daemon starts at login. You can change it later under **Settings → Recording → Start with system**.
- On each start, the AppImage adds Revry to your app menu (`~/.local/share/applications/dev.revry.Revry.desktop`) and links the `revry` command (`~/.local/bin/revry`), so `revry clip` and `revry doctor` work in a terminal. The save key needs the menu entry on Wayland. To remove Revry, delete the AppImage, those two files, and `~/.config/autostart/dev.revry.Revry.Daemon.desktop`.
- To run the daemon in the foreground manually, use `revry daemon`.

### Ubuntu 26.04 (`.deb`)

The `.deb` needs FFmpeg 8 (`libavcodec62`). Debian testing and sid moved to FFmpeg 9, so use the AppImage there.

```sh
sudo apt install ./revry_<ver>_amd64.deb
```

`apt` pulls all required runtime dependencies automatically.

### Fedora 44 (`.rpm`)

Enable [RPM Fusion](https://rpmfusion.org/Configuration) (`rpmfusion-free` and `rpmfusion-nonfree`) so `dnf` can install `ffmpeg-libs`, then install the package:

```sh
sudo dnf install ./revry-<ver>-1.x86_64.rpm
```

> **Note:** the `.rpm` needs FFmpeg 8 (`libavcodec.so.62`), which RPM Fusion ships for Fedora 44. Fedora 43 has FFmpeg 7.1 and Fedora 45+ has FFmpeg 9 (`libavcodec.so.63`), so there use the AppImage, Flatpak, or [build from source](BUILD.md).

### Arch / CachyOS / EndeavourOS

> **No AUR package:** There is currently no AUR package because AUR submissions are locked.

You have two easy options:

1. **AppImage (fastest, no build step):** Download `Revry-<ver>-x86_64.AppImage`, run `chmod +x Revry-*.AppImage && ./Revry-*.AppImage`.
2. **Native package via `makepkg`:** Arch moves to new FFmpeg majors before the prebuilt Linux tarball (FFmpeg 8) can follow. Instead, build a native package from the `revry.PKGBUILD` of the latest release. It shows up in pacman and your package manager. Copy and paste this (bash and fish). It installs the build dependencies and asks for your password once:

```sh
mkdir -p ~/revry-pkg && cd ~/revry-pkg && curl -fLo PKGBUILD https://github.com/spizganed/revry/releases/latest/download/revry.PKGBUILD && makepkg -si
```

The package is not in an Arch repository, so `pacman -Syu` does not update it. Revry tells you when a new release is out: run the same command again to update. Remove it with `sudo pacman -R revry`.

```sh
# Or with a PKGBUILD you downloaded:
makepkg -si -p revry.PKGBUILD

# Or from a cloned repo (release or main branch):
cd packaging/linux/aur/revry      # or packaging/linux/aur/revry-git
makepkg -si
```

### Flatpak

> Not tested yet.

A Flatpak manifest lives in `packaging/linux/flatpak/dev.revry.Revry.yml`. To build and install it locally:

1. Generate the offline Rust crate manifest from `Cargo.lock` (using `flatpak-cargo-generator.py`):
   ```sh
   flatpak-cargo-generator.py Cargo.lock -o packaging/linux/flatpak/cargo-sources.json
   ```
2. Build and install for your user:
   ```sh
   flatpak-builder --user --install --force-clean build packaging/linux/flatpak/dev.revry.Revry.yml
   ```

**Flatpak sandbox notes:**
- `save_dir` defaults to `~/Videos/Revry`. To save clips elsewhere, grant access with:
  ```sh
  flatpak override --user --filesystem=/path/to/folder dev.revry.Revry
  ```

### Linux Tarball (`.tar.gz`)

Download `revry-<ver>-x86_64-linux.tar.gz` (requires FFmpeg 8 / `libavcodec` 62):

1. Extract the whole tarball into one folder on your `PATH` (for example `~/.local/bin`). Keep `revry-daemon.service` next to the binaries: the in-app updater uses it to tell a tarball install apart, and turns updates off without it.
2. Optional systemd user service: copy `revry-daemon.service` to `~/.config/systemd/user/` and update `ExecStart=/usr/bin/revry-daemon` to match where you placed `revry-daemon`, then run:
   ```sh
   systemctl --user enable --now revry-daemon.service
   ```

---

## Runtime dependencies (reference)

You do **not** need to install these manually when using the Windows installer, `.deb`, `.rpm`, `makepkg`, AppImage, or Flatpak. This list is only for tarball installs or troubleshooting.

Revry links against FFmpeg 8 (`libavcodec` 62) in prebuilt Linux binaries:

- **Ubuntu 26.04:** `libavcodec62`, `libavformat62`, `libavfilter11`, `libavutil60`, `libswscale9`, `libswresample6`, `libpipewire-0.3-0t64`, `libasound2t64`, `libxkbcommon0`, `libxkbcommon-x11-0`, `libxcb1`, `libva2`, `libdrm2`, `libfontconfig1`, `libfreetype6`, `libwayland-client0`, `xdg-desktop-portal`.
- **Fedora 44:** `ffmpeg-libs` (RPM Fusion free), `pipewire-libs`, `alsa-lib`, `libva`, `libdrm`, `libxkbcommon`, `libxkbcommon-x11`, `libxcb`, `libwayland-client`, `fontconfig`, `freetype`, `xdg-desktop-portal`.
- **Arch / CachyOS / EndeavourOS:** `ffmpeg` (8 or newer), `pipewire`, `libva`, `libxkbcommon`, `libxkbcommon-x11`, `xdg-desktop-portal`.

---

## Save key per desktop

- **KDE Plasma:** The `GlobalShortcuts` portal binds `Alt+F10`. Click **Change shortcut** in Revry Settings (or change it in Plasma System Settings).
- **GNOME:** The portal binds the key (requires `gnome-control-center`; without it, bind `revry clip` in **Settings → Keyboard**). Because GNOME uses `Alt+F10` for "Toggle maximization", the default save key on GNOME is `Alt+F9`. GNOME also uses `Alt+F7` and `Alt+F8` for move and resize, so the toggle keys default to `Alt+F11` (buffer) and `Alt+F12` (recording) there. If your save key conflicts with a GNOME shortcut, the app footer and `revry doctor` will warn you. In our GNOME 51 test the portal bound the keys but GNOME did not pass the key presses on; a shortcut that runs `revry clip` in Settings > Keyboard worked.
- **Hyprland:** Add to `hyprland.lua` (Hyprland 0.57 and newer):
  ```lua
  hl.bind("ALT + F10", hl.dsp.global("dev.revry.Revry:save-clip"))
  ```
  or to `hyprland.conf` (older versions):
  ```conf
  bind = ALT, F10, global, dev.revry.Revry:save-clip
  ```
- **sway:** Add to your sway config (sway has no `GlobalShortcuts` portal):
  ```conf
  bindsym Alt+F10 exec revry clip
  ```
- **X11:** Revry grabs the key directly.
- **Windows 11:** Revry binds the key globally via Win32 `RegisterHotKey`.
- **Other desktops:** Bind `revry clip` in your desktop's shortcut settings, or set `evdev = true` under `[hotkey]` in `config.toml` and join the `input` group so Revry can read `/dev/input/event*`.

If no key is bound, Revry shows **"Save key not bound"** along with the bind line for your desktop. Run `revry doctor` to inspect `GlobalShortcuts` status.

---

## Configuration

Revry reads `$XDG_CONFIG_HOME/revry/config.toml` (usually `~/.config/revry/config.toml`; on Windows `%APPDATA%\revry\config.toml`). Missing files or keys fall back to defaults. The **Settings** page in the app edits this same file.

```toml
save_dir = "~/Videos/Revry"
container = "mkv"          # or "mp4"
audio_split = true
# audio_exclude = ["spotify"]  # optional: apps never captured into clips
save_cue = true
notify = false
# profile = "turing"       # optional: override auto-detected GPU profile generation
# buffer_seconds = 120     # optional: defaults to the GPU profile's recommended length

[capture]
mode = "desktop"           # or "allowlist" with apps = ["game"], or "manual"
monitor = "active"

[hotkey]
save_clip = "Alt+F10"
# evdev = false            # optional: opt-in /dev/input/event* fallback

[encode]
# Omitted keys inherit from the resolved GPU profile.
codec = "hevc"             # h264, hevc or av1
rate_control = "vbr"       # cqp, vbr or cbr
bitrate_kbps = 40000
# quality = 24             # CQP value or VBR target quality (lower is better)
# preset = "p4"            # NVENC preset p1..p7 (ignored by VA-API)
# b_frames = 2
# keyframe_interval_sec = 2
# fps = 60
```

GPU profiles in `profiles/gpus/` set the defaults for `buffer_seconds` and `[encode]`. Any omitted key inherits from the resolved profile; any key you set overrides it.
