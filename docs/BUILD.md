# Building Nyxov from Source

Linux and Windows 11 share the single `main` branch.

## Toolchain

`rust-toolchain.toml` pins Rust **1.100.0**. If you have `rustup` installed, it will download the pinned toolchain automatically on the first build.

## System build dependencies

### Ubuntu 26.04 / Debian

```sh
sudo apt-get install build-essential pkg-config clang libclang-dev \
  ffmpeg libavcodec-dev libavformat-dev libavutil-dev libswscale-dev \
  libswresample-dev libavfilter-dev libavdevice-dev \
  libpipewire-0.3-dev libspa-0.2-dev libdbus-1-dev libdrm-dev \
  libasound2-dev libx11-dev libxcb1-dev libxcb-shm0-dev libxcb-randr0-dev \
  libfontconfig-dev libfreetype-dev libxkbcommon-dev libxkbcommon-x11-dev \
  libwayland-dev libx11-xcb-dev libxcb-xkb-dev libva-dev
```

The PipeWire headers must be 1.2 or newer (explicit sync). Debian 12 ships 0.3.65: take `libpipewire-0.3-dev` and `libspa-0.2-dev` from bookworm-backports, as CI does.

### Arch / CachyOS / EndeavourOS

```sh
sudo pacman -S --needed base-devel clang pkgconf ffmpeg pipewire libva \
  libxkbcommon libxkbcommon-x11 xdg-desktop-portal
```

You can also build and install a native Arch package directly with `makepkg -si` from `packaging/linux/aur/nyxov/` (tested on CachyOS) or `packaging/linux/aur/nyxov-git/` (not tested yet).

### Fedora

Enable [RPM Fusion](https://rpmfusion.org/Configuration) for FFmpeg development headers, then install the equivalent `-devel` packages (`ffmpeg-devel`, `pipewire-devel`, `alsa-lib-devel`, `libva-devel`, `libdrm-devel`, `libxkbcommon-devel`, `libxkbcommon-x11-devel`, `wayland-devel`, `fontconfig-devel`, `freetype-devel`, `clang`, `pkgconf`).

## Build and run

This builds against the system FFmpeg 8 development files. Release packages for Linux bundle Nyxov's own FFmpeg and come from `tools/build-linux.sh`.

```sh
cargo build --release
./target/release/nyxov-daemon &
./target/release/nyxov ui
```

The release build outputs three binaries to `target/release/`:

- `nyxov` (CLI)
- `nyxov-daemon` (background recorder)
- `nyxov-ui` (desktop app)

Keep all three binaries in the same folder.

## Packaging

Packaging manifests and scripts live under `packaging/`:

- **Linux `.deb` / AppImage:** `packaging/linux/Packager.toml` (`cargo-packager`)
- **Linux `.rpm`:** `packaging/linux/rpm.toml` (`cargo-generate-rpm`)
- **Arch PKGBUILDs:** `packaging/linux/aur/nyxov/` and `packaging/linux/aur/nyxov-git/`
- **Flatpak:** `packaging/linux/flatpak/io.github.spizganed.Nyxov.yml` (see [INSTALL.md](INSTALL.md#flatpak))
- **Windows installer:** `packaging/windows/nyxov.iss` (Inno Setup)
