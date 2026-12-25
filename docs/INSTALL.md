# Install and set up Nyxov

Pick your system, copy the command, set the save key. This page also covers `config.toml`.

New here? Start with the [README](../README.md). Building from source: [BUILD.md](BUILD.md). Something does not work: [known issues](../KNOWN_ISSUES.md) and the [FAQ](../FAQ.md).

## Pick your system

| Your system | Use | Section |
| :--- | :--- | :--- |
| Windows 11 | installer | [Windows 11](#windows-11) |
| Debian 12, 13, testing; Ubuntu 24.04, 25.10, 26.04; Linux Mint 22 | `.deb` | [Debian, Ubuntu, Mint](#debian-ubuntu-mint) |
| Fedora 40 to 45 | `.rpm` | [Fedora](#fedora) |
| Arch, CachyOS, EndeavourOS, Manjaro | my pacman repository | [Arch](#arch-cachyos-endeavouros) |
| Any other Linux | AppImage | [AppImage](#appimage) |
| You want plain files, no package | tarball | [Tarball](#tarball) |
| You want a sandbox | Flatpak, built locally (not tested yet) | [Flatpak](#flatpak) |

All prebuilt Linux packages need glibc 2.36 and PipeWire 0.3.65 or newer. Ubuntu 22.04 and Linux Mint 21 are too old.

They bundle Nyxov's own FFmpeg 9.1 build, so your distro's FFmpeg does not matter and stays untouched.

The download links always point to the latest release. Older versions are on the [releases page](https://github.com/spizganed/nyxov/releases).

### Verify a download

Optional. Get [`SHA256SUMS`](https://github.com/spizganed/nyxov/releases/latest/download/SHA256SUMS) into the same folder, then:

```sh
sha256sum -c --ignore-missing SHA256SUMS
```

## Windows 11

Download [`nyxov-windows-x64-setup.exe`](https://github.com/spizganed/nyxov/releases/latest/download/nyxov-windows-x64-setup.exe) and run it.

- It installs for your user only and needs no admin rights.
- Everything is inside, FFmpeg included. Nothing else to install.
- The installer is not signed, so Windows can say "Windows protected your PC". Click **More info**, then **Run anyway**. To check the file first, compare its checksum (`Get-FileHash` in PowerShell) with [`SHA256SUMS`](https://github.com/spizganed/nyxov/releases/latest/download/SHA256SUMS).

### Portable version

No installer: unzip [`nyxov-windows-x64-portable.zip`](https://github.com/spizganed/nyxov/releases/latest/download/nyxov-windows-x64-portable.zip) into a folder where you can write, for example in Documents, and start `nyxov-ui.exe`.

- It updates itself from inside the app. Keep the file `nyxov-portable.txt` in the folder: Nyxov knows by it that this is the portable version.
- Settings are in `%APPDATA%\nyxov`, as with the installer. So you can switch between the two.
- Before you move or delete the folder, turn off **Start with system** in Settings and quit Nyxov from the tray.

## Debian, Ubuntu, Mint

Download [`nyxov_amd64.deb`](https://github.com/spizganed/nyxov/releases/latest/download/nyxov_amd64.deb), then:

```sh
sudo apt install ./nyxov_amd64.deb
```

- `apt` pulls in the libraries it needs.
- The bundled FFmpeg lives in `/usr/lib/nyxov`.

## Fedora

Download [`nyxov.x86_64.rpm`](https://github.com/spizganed/nyxov/releases/latest/download/nyxov.x86_64.rpm), then:

```sh
sudo dnf install ./nyxov.x86_64.rpm
```

- You do not need RPM Fusion.
- The bundled FFmpeg lives in `/usr/lib/nyxov`.

## Arch, CachyOS, EndeavourOS

### With pacman (recommended)

Add my repository once. From then on `sudo pacman -Syu` updates Nyxov with the rest of your system:

```sh
printf '\n[nyxov]\nSigLevel = Optional TrustAll\nServer = https://github.com/spizganed/nyxov/releases/latest/download\n' | sudo tee -a /etc/pacman.conf
sudo pacman -Syu nyxov
```

- The package brings its own FFmpeg in `/usr/lib/nyxov`, so an FFmpeg update of Arch breaks nothing.
- pacman loads it over HTTPS from the GitHub release. The package is not signed with a key, that is what `Optional TrustAll` allows for this one repository.
- To remove it: `sudo pacman -Rs nyxov`, then delete the `[nyxov]` lines from `/etc/pacman.conf`.

New AUR accounts are closed right now, so there is no AUR package.

### Build it yourself

This builds a package from the `PKGBUILD` of the latest release. It installs the build dependencies and asks for your password once. Works in bash and fish:

```sh
mkdir -p ~/nyxov-pkg && cd ~/nyxov-pkg && curl -fLo PKGBUILD https://github.com/spizganed/nyxov/releases/latest/download/nyxov.PKGBUILD && makepkg -si
```

- Nyxov shows up in pacman and your package manager. Remove it with `sudo pacman -R nyxov`.
- `pacman -Syu` does not update it, because it is in no Arch repository. Nyxov tells you when a new release is out. Run the same command again to update (not tested yet).
- It links the FFmpeg you have. Arch moves to new FFmpeg majors before a prebuilt package can follow, so the package is built on your PC.

With a `PKGBUILD` you downloaded yourself:

```sh
makepkg -si -p nyxov.PKGBUILD
```

From a cloned repo (`nyxov` builds the release, `nyxov-git` the main branch):

```sh
cd packaging/linux/aur/nyxov      # or packaging/linux/aur/nyxov-git
makepkg -si
```

### No build step

Use the [AppImage](#appimage).

## AppImage

Download [`nyxov-x86_64.AppImage`](https://github.com/spizganed/nyxov/releases/latest/download/nyxov-x86_64.AppImage), then:

```sh
chmod +x nyxov-x86_64.AppImage
./nyxov-x86_64.AppImage
```

With `wl-clipboard` (Wayland) or `xclip` (X11) from your distribution, a copied clip stays on the clipboard after you close the window.

Or make it executable and double-click it in your file manager.

- Opening the app starts the background recorder (the daemon).
- The setup wizard asks if the daemon should start at login. Change it later in **Settings > App & Appearance > Startup & Window > Start with system**.
- `nyxov daemon` runs the daemon in the foreground.

On each start the AppImage adds two files:

- `~/.local/share/applications/io.github.spizganed.Nyxov.desktop`: the app menu entry. The save key needs it on Wayland.
- `~/.local/bin/nyxov`: a link, so `nyxov clip` and `nyxov doctor` work in a terminal.

To remove Nyxov, delete the AppImage, those two files and `~/.config/autostart/io.github.spizganed.Nyxov.Daemon.desktop`.

## Tarball

Download [`nyxov-x86_64-linux.tar.gz`](https://github.com/spizganed/nyxov/releases/latest/download/nyxov-x86_64-linux.tar.gz). You may need some [system libraries](#runtime-dependencies).

1. Extract the whole tarball into one folder, for example `~/.local/bin` or anywhere on your `PATH`.
2. Keep the files together. FFmpeg is in `lib/` next to the binaries. The updater and the launcher installer look for `nyxov-daemon.service` to see that this is a tarball install.
3. Start Nyxov. It installs its own menu entry (`~/.local/share/applications/io.github.spizganed.Nyxov.desktop`) and icon with the absolute path to `nyxov`, so the screen-share and shortcut portals accept the app ID.

Optional: run the daemon as a systemd user service. Copy `nyxov-daemon.service` to `~/.config/systemd/user/`, change `ExecStart=/usr/bin/nyxov-daemon` to the place of your `nyxov-daemon`, then:

```sh
systemctl --user enable --now nyxov-daemon.service
```

## Flatpak

Not on Flathub, and not tested yet. You can build it from a cloned repo.

1. Generate the offline crate list from `Cargo.lock`:

   ```sh
   flatpak-cargo-generator.py Cargo.lock -o packaging/linux/flatpak/cargo-sources.json
   ```

2. Build and install it for your user:

   ```sh
   flatpak-builder --user --install --force-clean build packaging/linux/flatpak/io.github.spizganed.Nyxov.yml
   ```

Clips go to `~/Videos/Nyxov`. To save them elsewhere, give the sandbox access to that folder:

```sh
flatpak override --user --filesystem=/path/to/folder io.github.spizganed.Nyxov
```

Limits of the sandbox (not tested yet):

- Nyxov sees no games outside the sandbox, so game names, per-game folders and Steam libraries do not work.
- The `evdev` hotkey fallback cannot open `/dev/input`. Use a desktop that binds the key, or another package.

## Save key per desktop

The save key is `Alt+F10`, and `Alt+F9` on GNOME.

| Desktop | What you do |
| :--- | :--- |
| Windows 11 | Nothing. Nyxov binds the key itself (`RegisterHotKey`). |
| KDE Plasma | Nothing. The `GlobalShortcuts` portal binds it. |
| GNOME | Nothing if `gnome-control-center` is installed. See [GNOME](#gnome). |
| X11 | Nothing. Nyxov grabs the key directly. |
| Hyprland | Add one line to your config. See [Hyprland](#hyprland). |
| sway | Add one line to your config. See [sway](#sway). |
| Anything else | See [other desktops](#other-desktops). |

To change the key, click **Change shortcut** in Nyxov Settings. On KDE you can also do it in Plasma System Settings.

If no key is bound, Nyxov shows "Save key not bound" and the bind line for your desktop. `nyxov doctor` shows the state of `GlobalShortcuts`.

### GNOME

GNOME already uses some of the usual keys, so Nyxov has other defaults there:

| Action | GNOME | Everywhere else | GNOME uses that key for |
| :--- | :--- | :--- | :--- |
| Save a clip | `Alt+F9` | `Alt+F10` | Toggle maximization |
| Buffer on or off | `Alt+F11` | `Alt+F8` | resize |
| Recording on or off | `Alt+F12` | `Alt+F7` | move |

- The portal binds the keys and needs `gnome-control-center`. Without it, bind `nyxov clip` in **Settings > Keyboard**.
- If your save key clashes with a GNOME shortcut, the app footer and `nyxov doctor` warn you.
- On Ubuntu 26.04 with GNOME 50 all three keys work through the portal.
- Key bound but nothing happens? In my GNOME 51 test under another login manager than GDM, GNOME did not pass the key presses on. A shortcut that runs `nyxov clip` in **Settings > Keyboard** worked. See [known issues](../KNOWN_ISSUES.md#linux).

### Hyprland

Hyprland 0.57 and newer, in `hyprland.lua`:

```lua
hl.bind("ALT + F10", hl.dsp.global("io.github.spizganed.Nyxov:save-clip"))
```

Older versions, in `hyprland.conf`:

```conf
bind = ALT, F10, global, io.github.spizganed.Nyxov:save-clip
```

### sway

sway has no `GlobalShortcuts` portal. Add this to your sway config:

```conf
bindsym Alt+F10 exec nyxov clip
```

The portal of sway asks for the monitor at each start, unless `XDPW_PERSIST_MODE` is set for it (read from its source, not tested yet). Run `systemctl --user edit xdg-desktop-portal-wlr`, add these lines, then log out and in again:

```ini
[Service]
Environment=XDPW_PERSIST_MODE=permanent
```

### Other desktops

Bind `nyxov clip` in the shortcut settings of your desktop.

If it has none, set `evdev = true` under `[hotkey]` in `config.toml` and join the `input` group, so Nyxov can read `/dev/input/event*`.

## Direct capture

**Strongly recommended on KDE Plasma (Wayland) with an NVIDIA card**, if you accept the warning below. Nyxov then takes the picture straight from the screen, without the screen share of the desktop and its dialog. The cost in games is the same. When it cannot record directly, the portal takes over.

Linux with Wayland only. It is off until you set it up, because it needs a helper with extra rights. Other desktops, AMD and Intel: not tested yet.

> **Direct capture lets programs you run read your screen without asking. It also records windows that hide from screen sharing. Turn it on only if you accept that.**

1. Turn on **Direct capture**: on the first page of the setup guide (KDE with NVIDIA), or in **Settings > Capture & Video**.
2. Your desktop asks for your password. Nyxov then sets everything up by itself.
3. Log out and in again, or restart the PC.

No password window (it needs `pkexec` and the password dialog of your desktop)? Run `sudo nyxov setup-direct-capture` in a terminal. For the AppImage or the tarball, use the full path: `sudo ~/Downloads/nyxov-x86_64.AppImage setup-direct-capture`.

The setup copies the small helper `nyxov-kms` to `/usr/local/libexec/`, makes the group `nyxov`, adds you to it, and gives the copy the right `cap_sys_admin`. Only root can change the copy, and only the group can start it. Packages never do this by themselves.

Settings and `nyxov doctor` show if Nyxov records directly, or through the portal and why. The portal takes over while:

- the screen is locked, or the desktop does not say if it is
- another user or terminal is on the screen
- the monitor is in HDR mode or rotated (not tested yet)
- KDE Night Light is on
- the desktop uses overlay planes, or the picture does not fill the monitor
- several monitors are on and `capture.monitor` names none

The portal can ask you to pick a monitor at that moment, if you never picked one before. Screen lockers that do not tell the desktop, such as swaylock, are not seen as a lock.

An update of Nyxov does not change the copy. When the new version needs another helper, the portal records until you run the setup again. Settings and `nyxov doctor` tell you.

To undo everything, turn the switch off, run `sudo nyxov remove-direct-capture` and restart Nyxov. **Do this before you uninstall Nyxov:** removing the package leaves `/usr/local/libexec/nyxov-kms` and the group `nyxov` in place. The Flatpak has no direct capture.

## Configuration

The **Settings** page edits this file. You can also edit it by hand:

- Linux: `$XDG_CONFIG_HOME/nyxov/config.toml`, usually `~/.config/nyxov/config.toml`
- Windows: `%APPDATA%\nyxov\config.toml`

A missing file or key means the default.

```toml
save_dir = "~/Videos/Nyxov"
container = "mp4"          # or "mkv"; recordings are always MKV
audio_split = true
# audio_exclude = ["spotify"]  # optional: apps never captured into clips
save_cue = true
key_cue = true             # sounds of the pause and record keys
notify = false             # notification for each saved clip
notify_warnings = true     # notification when recording stops, a clip fails or the disk is almost full
pause_when_locked = true   # pause the buffer while the session is locked
# direct_capture = false   # Linux, Wayland: see "Direct capture"
# auto_delete = true       # optional, Linux: move old saved clips to the Trash after a save (default false)
# auto_delete_days = 30    # clips older than this many days
# auto_delete_gb = 100     # the oldest clips while all saved clips are over this size
# profile = "turing"       # optional: override auto-detected GPU profile generation
# buffer_seconds = 120     # optional: defaults to the GPU profile's recommended length

[capture]
mode = "desktop"           # or "allowlist" with apps = ["game"], or "manual"
monitor = "active"         # or a number from 1 (not with the Wayland portal); direct capture also takes a name such as "DP-1"

[hotkey]
save_clip = "Alt+F10"
# toggle_buffer = "Alt+F8"    # pause or resume the buffer
# toggle_recording = "Alt+F7" # start or stop a full recording
# save_last = "Alt+F6"     # optional: a second key that saves only the last seconds
# save_last_seconds = 30
# marker = "Alt+F5"        # optional: mark a moment in a full recording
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

The `[encode]` values above are examples. The defaults of `buffer_seconds` and `[encode]` come from the GPU profile in `profiles/gpus/`. A key you set wins over the profile.

## What is tested

"Container" means: install, run the daemon with a synthetic source, save, shrink and `nyxov doctor`. It does not cover capture on a real desktop.

| System | Where | What I checked |
| :--- | :--- | :--- |
| Windows 11 | real PC, NVIDIA | recording and saved clips, see [BENCHMARKS.md](BENCHMARKS.md) |
| CachyOS | real PC, NVIDIA | KDE Plasma, GNOME, Hyprland, sway and Cinnamon (X11); the `PKGBUILD` |
| Ubuntu 26.04 | container, virtual machine with GNOME 50 | first start, the desktop's keys, next start without a dialog |
| Ubuntu 24.04 | container, virtual machine with GNOME 46 and CPU encoding | screen-share dialog, desktop and microphone tracks, a saved clip, next start without the dialog |
| Debian 12, 13 and testing, Ubuntu 25.10, Mint 22 | container | real desktop (not tested yet) |
| Fedora 40 to 45 | container | real desktop (not tested yet) |
| Arch | container | tarball and AppImage run |
| EndeavourOS, Manjaro | nowhere | (not tested yet) |
| Flatpak | nowhere | (not tested yet) |

## Runtime dependencies

Only for tarball installs and troubleshooting. The Windows installer, `.deb`, `.rpm`, `makepkg`, AppImage and Flatpak bring or install what they need.

You need no FFmpeg package: it is bundled (`libavcodec-nyxov.so.63` and friends). These system libraries are still needed:

- **Debian, Ubuntu:** `wl-clipboard` or `xclip`, `libpipewire-0.3-0t64` (`libpipewire-0.3-0` on Debian 12), `libasound2t64`, `libxkbcommon0`, `libxkbcommon-x11-0`, `libxcb1`, `libva2`, `libva-drm2`, `libdrm2`, `zlib1g`, `libfontconfig1`, `libfreetype6`, `libwayland-client0`, `xdg-desktop-portal`
- **Fedora:** `wl-clipboard` or `xclip`, `pipewire-libs`, `alsa-lib`, `libva`, `libdrm`, `libxkbcommon`, `libxkbcommon-x11`, `libxcb`, `libwayland-client`, `fontconfig`, `freetype`, `xdg-desktop-portal`
- **Arch, CachyOS, EndeavourOS:** `wl-clipboard` or `xclip`, `pipewire`, `libva`, `libxkbcommon`, `libxkbcommon-x11`, `xdg-desktop-portal`
