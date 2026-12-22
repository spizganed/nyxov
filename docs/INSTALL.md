# Advanced Installation & Setup

This guide covers detailed installation steps, platform-specific notes, runtime dependencies, desktop hotkeys, and manual configuration. For the quick overview, see the [README](../README.md).

All release files and `SHA256SUMS` are published on [GitHub Releases](https://github.com/spizganed/nyxov/releases/latest) ([older versions](https://github.com/spizganed/nyxov/releases)). The direct links below (`.../releases/latest/download/<name>`) work from the next release on (not tested yet); until then download from the releases page.

## Verify downloads

```sh
sha256sum -c --ignore-missing SHA256SUMS
```

---

## Platform details

### Windows 11

Download [`nyxov-windows-x64-setup.exe`](https://github.com/spizganed/nyxov/releases/latest/download/nyxov-windows-x64-setup.exe) and run it.

- Per-user Inno Setup installer (no admin rights required).
- Bundles `nyxov.exe`, `nyxov-daemon.exe`, `nyxov-ui.exe`, and the DLLs of Nyxov's own FFmpeg 9.1 build, so it needs no extra dependencies.

### AppImage (Universal Linux)

Download [`nyxov-x86_64.AppImage`](https://github.com/spizganed/nyxov/releases/latest/download/nyxov-x86_64.AppImage), make it executable, and run it (or double-click it in your file manager):

```sh
chmod +x nyxov-x86_64.AppImage
./nyxov-x86_64.AppImage
```

- Bundles Nyxov's own FFmpeg 9.1 build and core runtime libraries, so it works whatever FFmpeg your distro ships (including Arch and Fedora 45+).
- Built on Debian 12: needs glibc 2.36+ and PipeWire 0.3.65+. Ubuntu 22.04 and Linux Mint 21 are too old.
- Opening the app starts the background daemon automatically.
- The setup wizard asks whether the daemon starts at login. You can change it later under **Settings → App & Appearance → Startup & Window → Start with system**.
- On each start, the AppImage adds Nyxov to your app menu (`~/.local/share/applications/io.github.spizganed.Nyxov.desktop`) and links the `nyxov` command (`~/.local/bin/nyxov`), so `nyxov clip` and `nyxov doctor` work in a terminal. The save key needs the menu entry on Wayland. To remove Nyxov, delete the AppImage, those two files, and `~/.config/autostart/io.github.spizganed.Nyxov.Daemon.desktop`.
- To run the daemon in the foreground manually, use `nyxov daemon`.

### Debian 12, 13 and testing, Ubuntu 24.04, 25.10 and 26.04, Linux Mint 22 (`.deb`)

The `.deb` bundles Nyxov's own FFmpeg in `/usr/lib/nyxov` (libraries suffixed `-nyxov`), so it does not touch the system FFmpeg. It needs glibc 2.36+ and PipeWire 0.3.65+.

```sh
sudo apt install ./nyxov_amd64.deb
```

`apt` pulls all required runtime dependencies automatically.

We tested this install in containers on Debian 12, 13 and testing, Ubuntu 24.04, 25.10 and 26.04 and Mint 22 (daemon with a synthetic source, save, shrink, `nyxov doctor`). On Ubuntu 26.04 with GNOME 50 (a virtual machine) the first start, the keys of the desktop and the next start without a dialog work too. On Ubuntu 24.04 with GNOME 46 (a virtual machine, CPU encoding) we also tested the real desktop: the screen-share dialog, capture with desktop and microphone tracks, a saved clip, and the next start without the dialog (restore token). On the other systems capture on a real desktop is not tested yet.

### Fedora 40 to 45 (`.rpm`)

The `.rpm` bundles Nyxov's own FFmpeg in `/usr/lib/nyxov`, so you need no RPM Fusion. Install the package:

```sh
sudo dnf install ./nyxov.x86_64.rpm
```

We tested this install in containers on Fedora 40 to 45 (daemon with a synthetic source, save, shrink, `nyxov doctor`). Capture on a real desktop there is not tested yet.

### Arch / CachyOS / EndeavourOS

> **No AUR package:** There is currently no AUR package because AUR submissions are locked.

You have two easy options:

1. **AppImage (fastest, no build step):** Download [`nyxov-x86_64.AppImage`](https://github.com/spizganed/nyxov/releases/latest/download/nyxov-x86_64.AppImage), run `chmod +x nyxov-*.AppImage && ./nyxov-*.AppImage`.
2. **Native package via `makepkg`:** Arch moves to new FFmpeg majors before a prebuilt package can follow. The tarball and AppImage bundle their own FFmpeg and also run on Arch (container test), but the PKGBUILD links the FFmpeg you have. Build a native package from the `nyxov.PKGBUILD` of the latest release (tested on CachyOS; EndeavourOS and Manjaro not tested yet). It shows up in pacman and your package manager. Copy and paste this (bash and fish). It installs the build dependencies and asks for your password once:

```sh
mkdir -p ~/nyxov-pkg && cd ~/nyxov-pkg && curl -fLo PKGBUILD https://github.com/spizganed/nyxov/releases/latest/download/nyxov.PKGBUILD && makepkg -si
```

The package is not in an Arch repository, so `pacman -Syu` does not update it. Nyxov tells you when a new release is out: run the same command again to update (not tested yet). Remove it with `sudo pacman -R nyxov`.

```sh
# Or with a PKGBUILD you downloaded:
makepkg -si -p nyxov.PKGBUILD

# Or from a cloned repo (release or main branch):
cd packaging/linux/aur/nyxov      # or packaging/linux/aur/nyxov-git
makepkg -si
```

### Flatpak

> Not tested yet.

A Flatpak manifest lives in `packaging/linux/flatpak/io.github.spizganed.Nyxov.yml`. To build and install it locally:

1. Generate the offline Rust crate manifest from `Cargo.lock` (using `flatpak-cargo-generator.py`):
   ```sh
   flatpak-cargo-generator.py Cargo.lock -o packaging/linux/flatpak/cargo-sources.json
   ```
2. Build and install for your user:
   ```sh
   flatpak-builder --user --install --force-clean build packaging/linux/flatpak/io.github.spizganed.Nyxov.yml
   ```

**Flatpak sandbox notes:**
- `save_dir` defaults to `~/Videos/Nyxov`. To save clips elsewhere, grant access with:
  ```sh
  flatpak override --user --filesystem=/path/to/folder io.github.spizganed.Nyxov
  ```

### Linux Tarball (`.tar.gz`)

Download [`nyxov-x86_64-linux.tar.gz`](https://github.com/spizganed/nyxov/releases/latest/download/nyxov-x86_64-linux.tar.gz) (bundles Nyxov's own FFmpeg in `lib/` next to the binaries; needs glibc 2.36+ and PipeWire 0.3.65+):

1. Extract the whole tarball into one folder (for example `~/.local/bin`, or anywhere on your `PATH`). Keep `nyxov-daemon.service` next to the binaries: the in-app updater and launcher installer use it to tell a tarball install apart.
2. On start, Nyxov installs its launcher (`~/.local/share/applications/io.github.spizganed.Nyxov.desktop`) and icon itself with the absolute path to `nyxov`, so the screen-share and shortcut portals accept the app ID (not tested yet).
3. Optional systemd user service: copy `nyxov-daemon.service` to `~/.config/systemd/user/` and update `ExecStart=/usr/bin/nyxov-daemon` to match where you placed `nyxov-daemon`, then run:
   ```sh
   systemctl --user enable --now nyxov-daemon.service
   ```

---

## Runtime dependencies (reference)

You do **not** need to install these manually when using the Windows installer, `.deb`, `.rpm`, `makepkg`, AppImage, or Flatpak. This list is only for tarball installs or troubleshooting.

The prebuilt Linux packages bundle FFmpeg (`libavcodec-nyxov.so.63` and friends), so you need no FFmpeg package. They need glibc 2.36+ and PipeWire 0.3.65+. The system libraries below are still needed (names from Ubuntu, Fedora and Arch):

- **Debian / Ubuntu:** `libpipewire-0.3-0t64` (`libpipewire-0.3-0` on Debian 12), `libasound2t64`, `libxkbcommon0`, `libxkbcommon-x11-0`, `libxcb1`, `libva2`, `libva-drm2`, `libdrm2`, `zlib1g`, `libfontconfig1`, `libfreetype6`, `libwayland-client0`, `xdg-desktop-portal`.
- **Fedora:** `pipewire-libs`, `alsa-lib`, `libva`, `libdrm`, `libxkbcommon`, `libxkbcommon-x11`, `libxcb`, `libwayland-client`, `fontconfig`, `freetype`, `xdg-desktop-portal`.
- **Arch / CachyOS / EndeavourOS:** `pipewire`, `libva`, `libxkbcommon`, `libxkbcommon-x11`, `xdg-desktop-portal`.

---

## Save key per desktop

- **KDE Plasma:** The `GlobalShortcuts` portal binds `Alt+F10`. Click **Change shortcut** in Nyxov Settings (or change it in Plasma System Settings).
- **GNOME:** The portal binds the key (requires `gnome-control-center`; without it, bind `nyxov clip` in **Settings → Keyboard**). Because GNOME uses `Alt+F10` for "Toggle maximization", the default save key on GNOME is `Alt+F9`. GNOME also uses `Alt+F7` and `Alt+F8` for move and resize, so the toggle keys default to `Alt+F11` (buffer) and `Alt+F12` (recording) there. If your save key conflicts with a GNOME shortcut, the app footer and `nyxov doctor` will warn you. In our GNOME 51 test the portal bound the keys but GNOME did not pass the key presses on; a shortcut that runs `nyxov clip` in Settings > Keyboard worked.
- **Hyprland:** Add to `hyprland.lua` (Hyprland 0.57 and newer):
  ```lua
  hl.bind("ALT + F10", hl.dsp.global("io.github.spizganed.Nyxov:save-clip"))
  ```
  or to `hyprland.conf` (older versions):
  ```conf
  bind = ALT, F10, global, io.github.spizganed.Nyxov:save-clip
  ```
- **sway:** Add to your sway config (sway has no `GlobalShortcuts` portal):
  ```conf
  bindsym Alt+F10 exec nyxov clip
  ```
- **X11:** Nyxov grabs the key directly.
- **Windows 11:** Nyxov binds the key globally via Win32 `RegisterHotKey`.
- **Other desktops:** Bind `nyxov clip` in your desktop's shortcut settings, or set `evdev = true` under `[hotkey]` in `config.toml` and join the `input` group so Nyxov can read `/dev/input/event*`.

If no key is bound, Nyxov shows **"Save key not bound"** along with the bind line for your desktop. Run `nyxov doctor` to inspect `GlobalShortcuts` status.

---

## Configuration

Nyxov reads `$XDG_CONFIG_HOME/nyxov/config.toml` (usually `~/.config/nyxov/config.toml`; on Windows `%APPDATA%\nyxov\config.toml`). Missing files or keys fall back to defaults. The **Settings** page in the app edits this same file.

```toml
save_dir = "~/Videos/Nyxov"
container = "mp4"          # or "mkv"; recordings are always MKV
audio_split = true
# audio_exclude = ["spotify"]  # optional: apps never captured into clips
save_cue = true
key_cue = true             # sounds of the pause and record keys
notify = false             # notification for each saved clip
notify_warnings = true     # notification when recording stops, a clip fails or the disk is almost full
# pause_when_locked = true # optional: pause the buffer while the session is locked or (Linux) idle
# auto_delete = true       # optional, Linux: move old saved clips to the Trash after a save (default false)
# auto_delete_days = 30    # clips older than this many days
# auto_delete_gb = 100     # the oldest clips while all saved clips are over this size
# profile = "turing"       # optional: override auto-detected GPU profile generation
# buffer_seconds = 120     # optional: defaults to the GPU profile's recommended length

[capture]
mode = "desktop"           # or "allowlist" with apps = ["game"], or "manual"
monitor = "active"

[hotkey]
save_clip = "Alt+F10"
# save_last = "Alt+F6"     # optional: a second key that saves only the last seconds
# save_last_seconds = 30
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
# nvidia_keep_p0 = false   # Linux, NVIDIA: skip the app profile that keeps the GPU in P0 (default true)
```

GPU profiles in `profiles/gpus/` set the defaults for `buffer_seconds` and `[encode]`. Any omitted key inherits from the resolved profile; any key you set overrides it.
