#!/bin/bash
# Smoke-test the Linux artifacts of tools/build-linux.sh on several
# distributions, each in a fresh podman container.
# Usage: tools/test-linux-packages.sh <dist-dir> <ffmpeg-bundle-dir> [image...]
#   dist-dir: target-linux/target/dist (tarball, .deb, .rpm, AppImage).
#   The bundle gives ffprobe (tools/ffprobe) for the clip checks.
# Per image and artifact: install it with its runtime libraries only, check
# that ldd -r finds every library and symbol, start `nyxov-daemon --synthetic --headless`,
# save a clip (h264 + opus tracks, > 5 s), shrink it to <= 3 MB and run
# `nyxov doctor`. Prints one RESULT line per run and a table at the end.
set -uo pipefail

# Container part: --inside <family> <artifact>.
if [ "${1:-}" = --inside ]; then
  fam=$2 art=$3
  fail() { echo "RESULT FAIL $*"; exit 1; }
  q() { "$@" > /tmp/install.log 2>&1 || { tail -20 /tmp/install.log; fail "install: $*"; }; }
  case $fam in
    apt)
      export DEBIAN_FRONTEND=noninteractive
      q apt-get update
      # Debian 13 and Ubuntu 24.04 renamed these (t64).
      pick() { for p; do apt-cache show "$p" > /dev/null 2>&1 && { echo "$p"; return; }; done; }
      LIBS=("$(pick libpipewire-0.3-0t64 libpipewire-0.3-0)" "$(pick libasound2t64 libasound2)"
        libxkbcommon0 libxkbcommon-x11-0 libxcb1 libva2 libva-drm2 libdrm2 zlib1g
        libfontconfig1 libfreetype6 libwayland-client0)
      inst() { q apt-get install -y --no-install-recommends "$@"; } ;;
    dnf)
      LIBS=(pipewire-libs alsa-lib libva libdrm 'libz.so.1()(64bit)' libxkbcommon
        libxkbcommon-x11 libxcb libwayland-client fontconfig freetype)
      inst() { q dnf install -y --setopt=install_weak_deps=False "$@"; } ;;
    pacman)
      q pacman -Sy --noconfirm
      LIBS=(libpipewire alsa-lib libva libdrm zlib libxkbcommon libxkbcommon-x11 libxcb
        wayland fontconfig freetype2)
      inst() { q pacman -S --noconfirm --needed "$@"; } ;;
  esac
  case $art in
    deb) inst /dist/*.deb; B=/usr/bin CLI=(/usr/bin/nyxov) ;;
    rpm) inst /dist/*.rpm; B=/usr/bin CLI=(/usr/bin/nyxov) ;;
    tar)
      inst "${LIBS[@]}"
      mkdir /t && tar -xzf /dist/*.tar.gz -C /t
      B=/t CLI=(/t/nyxov) ;;
    appimage)
      inst "${LIBS[@]}"
      # The CLI runs through the AppImage itself; the daemon from the
      # extracted tree (the UI starts it from its own folder the same way).
      CLI=(/dist/*.AppImage)
      cd /tmp || fail cd
      "${CLI[0]}" --appimage-extract > /dev/null || fail "extract"
      export APPIMAGE_EXTRACT_AND_RUN=1
      B=/tmp/squashfs-root/usr/bin ;;
  esac
  # -r also resolves every symbol, so a too old system library fails here.
  missing=$(ldd -r "$B/nyxov" "$B/nyxov-daemon" "$B/nyxov-ui" 2>&1 | grep -E 'not found|undefined symbol' | sort -u | tr -d '\t' | tr '\n' ' ')
  [ -z "$missing" ] || fail "ldd: $missing"
  # The window loads these at run time, so ldd does not see them.
  case $art in deb | rpm)
    for l in libvulkan.so.1 libEGL.so.1; do ldconfig -p | grep "$l" > /dev/null || fail "package does not pull in $l"; done ;;
  esac
  echo "libavcodec: $(ldd "$B/nyxov-daemon" | grep libavcodec | tr -d '\t')"

  export HOME=/tmp/home XDG_RUNTIME_DIR=/tmp/xdg
  mkdir -p "$HOME" "$XDG_RUNTIME_DIR" && chmod 700 "$XDG_RUNTIME_DIR"
  "$B/nyxov-daemon" --synthetic --headless --buffer-seconds 10 > /tmp/daemon.log 2>&1 &
  for _ in $(seq 30); do
    "${CLI[@]}" status 2> /dev/null | grep -q 'buffering: true' && break
    sleep 1
  done
  "${CLI[@]}" status 2> /dev/null | grep -q 'buffering: true' || { tail /tmp/daemon.log; fail "daemon not buffering"; }
  sleep 9
  clip=$("${CLI[@]}" clip 2>&1 | tail -1)
  [ -f "$clip" ] || { tail /tmp/daemon.log; fail "clip: $clip"; }
  probe() { /ffmpeg/tools/ffprobe -v error "$@" "$clip"; }
  codecs=$(probe -show_entries stream=codec_name -of csv=p=0 | sort | tr '\n' +)
  dur=$(probe -show_entries format=duration -of csv=p=0)
  # One video track, one or two audio tracks (desktop, microphone).
  [[ $codecs =~ ^h264\+(opus\+)+$ ]] || fail "codecs $codecs"
  awk "BEGIN { exit !($dur > 5) }" || fail "duration $dur"
  small=$(timeout 300 "${CLI[@]}" shrink "$clip" --target 3 2>&1 | tail -1)
  [ -f "$small" ] || { tail /tmp/daemon.log; fail "shrink: $small"; }
  size=$(stat -c %s "$small")
  [ "$size" -le 3000000 ] || fail "shrink size $size"
  timeout 60 "${CLI[@]}" doctor env > /tmp/doctor.txt 2>&1
  drc=$?
  if [ $drc -ge 124 ] || grep -q 'error while loading shared libraries' /tmp/doctor.txt; then
    tail /tmp/doctor.txt
    fail "doctor rc $drc"
  fi
  echo "RESULT PASS clip ${dur%.*}s $(stat -c %s "$clip")B $codecs shrink ${size}B doctor rc $drc"
  exit 0
fi

DIST=$(cd "$1" && pwd)
FF=$(cd "$2" && pwd)
shift 2
IMAGES=("$@")
[ ${#IMAGES[@]} -gt 0 ] || IMAGES=(docker.io/library/debian:12 docker.io/library/ubuntu:24.04
  docker.io/linuxmintd/mint22-amd64 registry.fedoraproject.org/fedora:40
  registry.fedoraproject.org/fedora:45 docker.io/library/archlinux
  docker.io/library/debian:testing)
SELF=$(cd "$(dirname "$0")" && pwd)/$(basename "$0")
TABLE=()
for img in "${IMAGES[@]}"; do
  case $img in
    *fedora*) fam=dnf arts=(rpm tar appimage) ;;
    *arch*) fam=pacman arts=(tar appimage) ;;
    *) fam=apt arts=(deb tar appimage) ;;
  esac
  for art in "${arts[@]}"; do
    echo "=== $img $art"
    out=$(podman run --rm -v "$DIST:/dist:ro,Z" -v "$FF:/ffmpeg:ro,Z" -v "$SELF:/test.sh:ro,Z" \
      "$img" bash /test.sh --inside "$fam" "$art" 2>&1)
    echo "$out"
    res=$(echo "$out" | grep '^RESULT' | tail -1)
    TABLE+=("$(printf '%-45s %-9s %s' "$img" "$art" "${res:-RESULT FAIL no result}")")
  done
done
echo
printf '%s\n' "${TABLE[@]}"
