#!/bin/bash
# Build the Linux release artifacts against the Nyxov FFmpeg bundle in a
# debian:12 container (glibc 2.36: the oldest glibc the artifacts need).
# Usage: tools/build-linux.sh [bundle-dir]
#   bundle-dir: output of `tools/ffmpeg/build.sh linux` (lib/, include/,
#   lib/pkgconfig/, tools/, licenses/, BUILDINFO). Default: $NYXOV_FFMPEG,
#   else target/rffmpeg-linux.
# Output in target-linux/target/dist (OUT overrides target-linux):
#   nyxov-<ver>-x86_64-linux.tar.gz, nyxov_<ver>_amd64.deb,
#   nyxov-<ver>-1.x86_64.rpm, Nyxov-<ver>-x86_64.AppImage.
# target-linux/ keeps the cargo home and the build, so the next run is
# incremental. The binaries find the bundle through RUNPATH:
# $ORIGIN/../lib/nyxov (.deb, .rpm) and $ORIGIN/lib (tarball).
set -euo pipefail
REPO=$(cd "$(dirname "$0")/.." && pwd)

# Container part: the host part below runs this script again in the image.
# release.yml runs it straight in its debian:12 job (FF: the bundle).
if [ "${1:-}" = --inside ]; then
  export PATH=$HOME/.cargo/bin:$PATH APPIMAGE_EXTRACT_AND_RUN=1
  FF=${FF:-/ffmpeg}
  cd "$REPO"
  if ! command -v rustup > /dev/null; then
    curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none
  fi
  command -v cargo-packager > /dev/null || cargo install --locked --version 0.11.8 cargo-packager
  command -v cargo-generate-rpm > /dev/null || cargo install --locked --version 0.21.1 cargo-generate-rpm

  # ffmpeg-sys-next finds the bundle with pkg-config (libavcodec.pc aliases
  # libavcodec-nyxov.pc).
  export PKG_CONFIG_PATH=$FF/lib/pkgconfig
  # shellcheck disable=SC2016 # $ORIGIN is for the dynamic loader
  export RUSTFLAGS='-C link-arg=-Wl,-rpath,$ORIGIN/../lib/nyxov:$ORIGIN/lib -C link-arg=-Wl,--enable-new-dtags'
  cargo build --release --locked -p nyxov-cli -p nyxov-daemon -p nyxov-ui
  # The helper of direct capture runs with a special right: no RUNPATH.
  RUSTFLAGS='' cargo build --release --locked -p nyxov-kms

  # Stage the bundle next to the binaries: target/release/lib holds each
  # library under its soname (no symlinks, so no format copies one twice);
  # target/release/ffmpeg holds its licences and BUILDINFO. Packager.toml
  # and rpm.toml read both.
  rel=target/release
  rm -rf target/release/lib target/release/ffmpeg
  mkdir -p "$rel/lib" "$rel/ffmpeg"
  for f in "$FF"/lib/*.so.*.*.*; do
    soname=$(readelf -d "$f" | sed -n 's/.*(SONAME).*\[\(.*\)\]/\1/p')
    install -m 0755 "$f" "$rel/lib/$soname"
  done
  cp -r "$FF/licenses" "$FF/BUILDINFO" "$rel/ffmpeg/"

  # Symbol audit: nothing may need a glibc newer than debian:12's 2.36.
  bad=0
  for f in "$rel"/nyxov "$rel"/nyxov-daemon "$rel"/nyxov-ui "$rel"/nyxov-kms "$rel"/lib/*; do
    v=$(objdump -T "$f" | grep -o 'GLIBC_[0-9.]*' | sed 's/GLIBC_//' | sort -uV | tail -1)
    echo "glibc $v $f"
    if [ "$(printf '%s\n2.36\n' "$v" | sort -V | tail -1)" != 2.36 ]; then bad=1; fi
  done
  if readelf -d "$rel/nyxov-kms" | grep -qE 'RPATH|RUNPATH'; then
    echo "nyxov-kms has a RUNPATH" >&2; exit 1
  fi
  [ "$bad" = 0 ] || { echo "a file needs glibc > 2.36" >&2; exit 1; }
  # The pipewire headers are newer than bookworm's library: every pw_*
  # function the binaries call must exist in bookworm's libpipewire.
  nm -D --defined-only /opt/pw-bookworm/libpipewire-0.3.so.0 | awk '{print $3}' | sort -u > /tmp/pw-old
  nm -D --defined-only /usr/lib/x86_64-linux-gnu/libpipewire-0.3.so.0 | awk '{print $3}' | sort -u > /tmp/pw-new
  for f in "$rel"/nyxov "$rel"/nyxov-daemon "$rel"/nyxov-ui; do
    new=$(nm -D --undefined-only "$f" | awk '{print $2}' | sort -u | comm -12 - /tmp/pw-new | comm -23 - /tmp/pw-old)
    [ -z "$new" ] || { echo "$f needs pipewire symbols newer than 0.3.65: $new" >&2; exit 1; }
  done

  ver=$(sed -n 's/^version = "\(.*\)"/\1/p' packaging/linux/Packager.toml)
  rm -rf target/dist target/packager target/generate-rpm
  mkdir -p target/dist

  # Tarball. The in-app updater expects the binaries at the archive root.
  t=target/dist/nyxov-$ver-x86_64-linux
  mkdir -p "$t/licenses"
  cp "$rel"/nyxov "$rel"/nyxov-daemon "$rel"/nyxov-ui "$rel"/nyxov-kms packaging/linux/nyxov.desktop \
    packaging/linux/nyxov-daemon.service "$t/"
  cp -r "$rel/lib" "$t/lib"
  cp -r assets/icons "$t/icons"
  cp LICENSE THIRD-PARTY-LICENSES.txt crates/nyxov-ui/assets/fonts/*.txt \
    crates/nyxov-ui/assets/icons/*.txt "$t/licenses/"
  cp -r "$rel/ffmpeg" "$t/licenses/ffmpeg"
  cp packaging/linux/FFmpeg-SOURCE.txt "$t/licenses/ffmpeg/SOURCE.txt"
  tar -C "$t" -czf "$t.tar.gz" .
  rm -rf "$t"

  # cargo-packager 0.11 writes its AppRun with mode 0764, and appimagetool
  # refuses it. A file that exists is kept, so seed it with mode 0755.
  d=${XDG_CACHE_HOME:-$HOME/.cache}/.cargo-packager/AppImage
  mkdir -p "$d"
  [ -x "$d/AppRun-x86_64" ] || curl -fsSL -o "$d/AppRun-x86_64" \
    https://github.com/tauri-apps/binary-releases/releases/download/apprun-old/AppRun-x86_64
  echo "f30140a43a0a59e46db21bdefdf749b9e9f2c6946e92afabbacf98b8ae73fb4f  $d/AppRun-x86_64" | sha256sum -c -
  chmod 0755 "$d/AppRun-x86_64"
  # linuxdeploy follows LD_LIBRARY_PATH: it copies the bundle into usr/lib.
  LD_LIBRARY_PATH=$PWD/$rel/lib cargo packager --release --config packaging/linux/Packager.toml
  cp target/packager/*.deb target/dist/
  cp target/packager/*.AppImage "target/dist/Nyxov-$ver-x86_64.AppImage"

  # rpm rejects "-" in a version; "~" also sorts 0.2.0~rc.1 before 0.2.0.
  # GitHub renames "~" to "." on upload, so the file gets "." now.
  cargo generate-rpm -p crates/nyxov-cli \
    --metadata-overwrite packaging/linux/rpm.toml#package.metadata.generate-rpm \
    --set-metadata "version = \"$(echo "$ver" | tr - '~')\""
  for f in target/generate-rpm/*.rpm; do cp "$f" "target/dist/$(basename "$f" | tr '~' .)"; done
  ls -l target/dist
  exit 0
fi

FF=$(cd "${1:-${NYXOV_FFMPEG:-$REPO/target/rffmpeg-linux}}" && pwd)
[ -f "$FF/lib/pkgconfig/libavcodec.pc" ] || { echo "no FFmpeg bundle at $FF" >&2; exit 1; }
OUT=${OUT:-$REPO/target-linux}

# The build image: debian:12 with the packages of ci.yml minus FFmpeg.
# The `v0_3_65` feature of the pipewire crates needs SPA constants (opus)
# that bookworm's 0.3.65 headers lack: the headers come from
# bookworm-backports. /opt/pw-bookworm keeps bookworm's libpipewire for the
# symbol audit. The tag follows this text, so an edit builds a new image.
CONTAINERFILE='FROM docker.io/library/debian:12@sha256:33fc44453a598baa52b37ff6508fda79efcf6a2accca7c211eb59251ced5c300
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      ca-certificates curl git build-essential pkg-config clang libclang-dev \
      file xz-utils zstd libssl-dev desktop-file-utils \
      libpipewire-0.3-dev libspa-0.2-dev libdbus-1-dev libdrm-dev \
      libasound2-dev libx11-dev libxcb1-dev libxcb-shm0-dev libxcb-randr0-dev \
      libfontconfig-dev libfreetype-dev libxkbcommon-dev libxkbcommon-x11-dev \
      libwayland-dev libx11-xcb-dev libxcb-xkb-dev libva-dev \
    && mkdir /opt/pw-bookworm \
    && cp -L /usr/lib/x86_64-linux-gnu/libpipewire-0.3.so.0 /opt/pw-bookworm/ \
    && echo "deb http://deb.debian.org/debian bookworm-backports main" > /etc/apt/sources.list.d/backports.list \
    && apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      -t bookworm-backports libpipewire-0.3-dev libspa-0.2-dev \
    && rm -rf /var/lib/apt/lists/*'
IMAGE=localhost/nyxov-deb12-build:$(echo "$CONTAINERFILE" | sha256sum | cut -c1-12)
podman image exists "$IMAGE" || echo "$CONTAINERFILE" | podman build -t "$IMAGE" -

mkdir -p "$OUT/home" "$OUT/target"
# target-linux/target is mounted over the repo's target/, so the packaging
# files read their usual target/release paths and a host build is untouched.
podman run --rm \
  -v "$REPO:/src:Z" -v "$OUT/target:/src/target:Z" -v "$OUT/home:/root:Z" \
  -v "$FF:/ffmpeg:ro,Z" \
  -w /src "$IMAGE" bash /src/tools/build-linux.sh --inside
