#!/usr/bin/env bash
# Build the Revry FFmpeg bundle. Usage: build.sh linux
# Run inside a debian:12 container (glibc 2.36). Env overrides:
#   OUT   install dir   (default <repo>/target/rffmpeg)
#   WORK  scratch dir   (default /tmp/rffmpeg-work)
#   JOBS  make jobs     (default nproc)
set -euo pipefail

[ "${1:-}" = linux ] || { echo "usage: $0 linux" >&2; exit 2; }

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck disable=SC1091
. "$HERE/versions.env"
OUT=${OUT:-$HERE/../../target/rffmpeg}
WORK=${WORK:-/tmp/rffmpeg-work}
JOBS=${JOBS:-$(nproc)}
mkdir -p "$OUT" "$WORK"
OUT=$(cd "$OUT" && pwd)
DEPS=$WORK/deps # static deps install here; never shipped
mkdir -p "$DEPS" "$WORK/dl" "$WORK/src"
export PKG_CONFIG_PATH=$DEPS/lib/pkgconfig
export CFLAGS="-O2 -fPIC"

echo "== build deps"
apt-get update
DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    build-essential ca-certificates cmake curl libdrm-dev libva-dev meson nasm \
    ninja-build patchelf pkg-config xz-utils zlib1g-dev

# fetch NAME: download ${NAME}_URL, verify ${NAME}_SHA256, unpack to $WORK/src/<name>.
fetch() {
    local url=${1}_URL sum=${1}_SHA256 name file
    name=$(echo "$1" | tr '[:upper:]' '[:lower:]')
    file=$WORK/dl/$(basename "${!url}")
    [ -f "$file" ] || curl -fsSL -o "$file" "${!url}"
    echo "${!sum}  $file" | sha256sum -c - >&2
    rm -rf "${WORK:?}/src/$name"
    mkdir "$WORK/src/$name"
    tar -xf "$file" -C "$WORK/src/$name" --strip-components=1
}

fetch NVCODEC
make -C "$WORK/src/nvcodec" PREFIX="$DEPS" install

fetch X264
(cd "$WORK/src/x264" &&
    ./configure --prefix="$DEPS" --enable-static --enable-pic --disable-cli \
        --disable-opencl --disable-avs --disable-swscale --disable-lavf \
        --disable-ffms --disable-gpac --disable-lsmash &&
    make -j"$JOBS" && make install)

fetch DAV1D
meson setup "$WORK/src/dav1d/b" "$WORK/src/dav1d" --prefix="$DEPS" --libdir=lib \
    --buildtype=release --default-library=static -Db_staticpic=true \
    -Denable_tools=false -Denable_tests=false -Denable_examples=false
ninja -C "$WORK/src/dav1d/b" install

fetch SVTAV1
cmake -S "$WORK/src/svtav1" -B "$WORK/src/svtav1/b" -G Ninja \
    -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$DEPS" -DCMAKE_INSTALL_LIBDIR=lib \
    -DBUILD_SHARED_LIBS=OFF -DCMAKE_POSITION_INDEPENDENT_CODE=ON \
    -DBUILD_APPS=OFF -DBUILD_DEC=OFF -DBUILD_TESTING=OFF
ninja -C "$WORK/src/svtav1/b" install

fetch OPUS
(cd "$WORK/src/opus" &&
    ./configure --prefix="$DEPS" --disable-shared --enable-static --with-pic \
        --disable-doc --disable-extra-programs &&
    make -j"$JOBS" && make install)

echo "== configure ffmpeg"
csv() { local IFS=,; echo "$*"; }
ENCODERS=(libx264 libsvtav1 libopus h264_nvenc hevc_nvenc av1_nvenc h264_vaapi hevc_vaapi av1_vaapi)
DECODERS=(h264 hevc av1 libdav1d opus aac vp9)
HWACCELS=(h264_nvdec hevc_nvdec av1_nvdec h264_vaapi hevc_vaapi av1_vaapi)
PARSERS=(h264 hevc av1 opus aac vp9)
BSFS=(extract_extradata aac_adtstoasc vp9_superframe)
FILTERS=(buffer buffersink format null scale hwmap scale_vaapi aresample)
# shellcheck disable=SC2054 # commas belong to configure options
CONFIGURE=(
    --prefix="$OUT" --pkg-config-flags=--static
    --disable-everything --disable-autodetect --disable-doc --disable-debug
    --enable-gpl --disable-nonfree
    --enable-shared --disable-static --disable-network
    --enable-ffmpeg --enable-ffprobe --disable-ffplay
    --enable-avfilter --enable-swscale --enable-swresample --disable-avdevice
    --enable-protocol=file
    --enable-demuxer=matroska,mov --enable-muxer=matroska,webm,mp4,mov
    --enable-parser="$(csv "${PARSERS[@]}")"
    --enable-decoder="$(csv "${DECODERS[@]}")"
    --enable-encoder="$(csv "${ENCODERS[@]}")"
    --enable-hwaccel="$(csv "${HWACCELS[@]}")"
    --enable-bsf="$(csv "${BSFS[@]}")"
    --enable-filter="$(csv "${FILTERS[@]}")"
    --enable-libx264 --enable-libdav1d --enable-libsvtav1 --enable-libopus
    --enable-ffnvcodec --enable-cuda --enable-nvenc --enable-nvdec
    --enable-vaapi --enable-libdrm --enable-zlib
    --extra-cflags=-fPIC
)
fetch FFMPEG
cd "$WORK/src/ffmpeg"
./configure "${CONFIGURE[@]}"
make -j"$JOBS"
rm -rf "${OUT:?}"/*
make install

echo "== package"
cd "$OUT"
mkdir -p tools licenses
mv bin/ffmpeg bin/ffprobe tools/
rm -rf bin share
# RUNPATH (not RPATH): patchelf writes DT_RUNPATH. $ORIGIN stays literal.
# shellcheck disable=SC2016
for f in lib/*.so.*.*.*; do
    strip --strip-unneeded "$f"
    patchelf --set-rpath '$ORIGIN' "$f"
done
# shellcheck disable=SC2016
for f in tools/*; do
    strip --strip-unneeded "$f"
    patchelf --set-rpath '$ORIGIN/../lib' "$f"
done

cp "$WORK/src/ffmpeg/"COPYING.* "$WORK/src/ffmpeg/LICENSE.md" licenses/
for d in x264:COPYING dav1d:COPYING opus:COPYING svtav1:LICENSE.md svtav1:LICENSE-BSD2.md svtav1:PATENTS.md; do
    cp "$WORK/src/${d%%:*}/${d##*:}" "licenses/${d%%:*}-${d##*:}"
done
# nv-codec-headers ships no license file; the MIT text is the header comment.
sed -n '1,/\*\//p' "$WORK/src/nvcodec/include/ffnvcodec/dynlink_cuda.h" > licenses/nvcodec-MIT.txt

{
    echo "ffmpeg $FFMPEG_VERSION, x264 $X264_VERSION, dav1d $DAV1D_VERSION, SVT-AV1 $SVTAV1_VERSION," \
        "Opus $OPUS_VERSION, nv-codec-headers $NVCODEC_VERSION"
    echo "configure: ${CONFIGURE[*]}"
    for q in -buildconf -encoders -decoders -hwaccels -filters -muxers -demuxers; do
        echo; echo "== ffmpeg $q"
        tools/ffmpeg -hide_banner "$q" 2>&1
    done
} > BUILDINFO
echo "== done: $OUT"
du -sh lib
