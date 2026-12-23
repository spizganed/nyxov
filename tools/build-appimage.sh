#!/bin/bash
# Build the AppImage as the release workflow does: Ubuntu 26.04 (FFmpeg 8),
# release build, cargo-packager. It runs in a podman container, so the host
# distribution does not matter.
# Usage: tools/build-appimage.sh
# Output: target-appimage/packager/Nyxov_<version>_x86_64.AppImage (also a .deb).
# The container keeps the cargo home and the build in target-appimage/, so
# the next run is incremental.
set -euo pipefail
REPO=$(cd "$(dirname "$0")/.." && pwd)
IMAGE=localhost/nyxov-u2604-build
OUT=$REPO/target-appimage

# The build image: Ubuntu 26.04 with the packages of release.yml.
if ! podman image exists "$IMAGE"; then
  podman build -t "$IMAGE" - <<'EOF'
FROM docker.io/library/ubuntu:26.04@sha256:a8417def3fc37c2d8cf513fe69ef871d415a45a27847779fae461c5047710edd
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      ca-certificates curl git build-essential pkg-config clang libclang-dev \
      file rpm desktop-file-utils xz-utils \
      libavcodec-dev libavformat-dev libavutil-dev libswscale-dev \
      libswresample-dev libavfilter-dev libavdevice-dev \
      libpipewire-0.3-dev libspa-0.2-dev libdbus-1-dev libdrm-dev \
      libasound2-dev libx11-dev libxcb1-dev libxcb-shm0-dev libxcb-randr0-dev \
      libfontconfig-dev libfreetype-dev libxkbcommon-dev libxkbcommon-x11-dev \
      libwayland-dev libx11-xcb-dev libxcb-xkb-dev libva-dev \
    && rm -rf /var/lib/apt/lists/*
EOF
fi

mkdir -p "$OUT/home"
podman run --rm \
  -v "$REPO:/src:Z" -v "$OUT/home:/root:Z" \
  -e CARGO_TARGET_DIR=/src/target-appimage \
  -e APPIMAGE_EXTRACT_AND_RUN=1 \
  -w /src "$IMAGE" bash -euo pipefail -c '
    export PATH=/root/.cargo/bin:$PATH
    if ! command -v rustup > /dev/null; then
      curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none
    fi
    command -v cargo-packager > /dev/null || cargo install --locked --version 0.11.8 cargo-packager
    cargo build --release --locked -p nyxov-cli -p nyxov-daemon -p nyxov-ui -p nyxov-kms
    # cargo-packager 0.11 writes its AppRun with mode 0764, and appimagetool
    # refuses it. A file that exists is kept, so seed it with mode 0755.
    d=/root/.cache/.cargo-packager/AppImage
    mkdir -p "$d"
    [ -x "$d/AppRun-x86_64" ] || curl -fsSL -o "$d/AppRun-x86_64" \
      https://github.com/tauri-apps/binary-releases/releases/download/apprun-old/AppRun-x86_64
    echo "f30140a43a0a59e46db21bdefdf749b9e9f2c6946e92afabbacf98b8ae73fb4f  $d/AppRun-x86_64" | sha256sum -c -
    chmod 0755 "$d/AppRun-x86_64"
    # Packager.toml reads the binaries from target/release and writes to
    # target/packager; point both at the container build.
    sed -e "s|../../target/release|../../target-appimage/release|" \
        -e "s|../../target/packager|../../target-appimage/packager|" \
        packaging/linux/Packager.toml > packaging/linux/.Packager-appimage.toml
    trap "rm -f packaging/linux/.Packager-appimage.toml" EXIT
    cargo packager --release --formats appimage \
      --config packaging/linux/.Packager-appimage.toml
  '
ls -1 "$OUT"/packager/*.AppImage
