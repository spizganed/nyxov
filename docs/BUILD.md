# Build Nyxov from source

For people who want to compile Nyxov themselves. Just want to use it? See [INSTALL.md](INSTALL.md). Want to send a change? See [CONTRIBUTING.md](../CONTRIBUTING.md).

Linux and Windows 11 share the single `main` branch.

## Toolchain

`rust-toolchain.toml` pins Rust 1.100.0. With `rustup` installed, the first build downloads it for you.

## System packages

The build needs FFmpeg 8 or 9 development files, `libclang`, PipeWire 1.2 or newer and D-Bus headers.

### Ubuntu 26.04, Debian

```sh
sudo apt-get install build-essential pkg-config clang libclang-dev \
  ffmpeg libavcodec-dev libavformat-dev libavutil-dev libswscale-dev \
  libswresample-dev libavfilter-dev libavdevice-dev \
  libpipewire-0.3-dev libspa-0.2-dev libdbus-1-dev libdrm-dev \
  libasound2-dev libx11-dev libxcb1-dev libxcb-shm0-dev libxcb-randr0-dev \
  libfontconfig-dev libfreetype-dev libxkbcommon-dev libxkbcommon-x11-dev \
  libwayland-dev libx11-xcb-dev libxcb-xkb-dev libva-dev
```

PipeWire must be 1.2 or newer because of explicit sync. Debian 12 ships 0.3.65: take `libpipewire-0.3-dev` and `libspa-0.2-dev` from bookworm-backports, as CI does.

### Arch, CachyOS, EndeavourOS

```sh
sudo pacman -S --needed base-devel clang pkgconf ffmpeg pipewire libva \
  libxkbcommon libxkbcommon-x11 xdg-desktop-portal
```

You can also build a native package with `makepkg -si` from `packaging/linux/aur/nyxov/` (tested on CachyOS) or `packaging/linux/aur/nyxov-git/` (not tested yet).

### Fedora

Enable [RPM Fusion](https://rpmfusion.org/Configuration) for the FFmpeg headers, then install (not tested yet):

```sh
sudo dnf install clang pkgconf ffmpeg-devel pipewire-devel alsa-lib-devel \
  libva-devel libdrm-devel libxkbcommon-devel libxkbcommon-x11-devel \
  wayland-devel fontconfig-devel freetype-devel
```

## Build and run

```sh
cargo build --release
./target/release/nyxov-daemon &
./target/release/nyxov ui
```

You get these binaries in `target/release/`. Keep them in the same folder.

- `nyxov`: the command line
- `nyxov-daemon`: the background recorder
- `nyxov-ui`: the desktop app
- `nyxov-kms`: the helper of [direct capture](INSTALL.md#direct-capture) (Linux). It does nothing until you set it up

This build uses the FFmpeg of your system. The Linux release packages bundle Nyxov's own FFmpeg and come from `tools/build-linux.sh`.

## Packaging

| Package | File | Tool |
| :--- | :--- | :--- |
| `.deb`, AppImage | `packaging/linux/Packager.toml` | `cargo-packager` |
| `.rpm` | `packaging/linux/rpm.toml` | `cargo-generate-rpm` |
| Arch | `packaging/linux/aur/nyxov/`, `packaging/linux/aur/nyxov-git/` | `makepkg` |
| Flatpak | `packaging/linux/flatpak/io.github.spizganed.Nyxov.yml` | `flatpak-builder`, see [INSTALL.md](INSTALL.md#flatpak) |
| Windows installer | `packaging/windows/nyxov.iss` | Inno Setup |
