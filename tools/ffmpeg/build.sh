#!/usr/bin/env bash
# Build the Nyxov FFmpeg bundle. Usage: build.sh linux|windows
# Run inside a debian:12 container (glibc 2.36). windows cross-builds with
# mingw-w64 and writes MSVC import libs (lib/*.lib) for ffmpeg-sys-next.
# Env overrides:
#   OUT   install dir   (default <repo>/target/rffmpeg)
#   WORK  scratch dir   (default /tmp/rffmpeg-work)
#   JOBS  make jobs     (default nproc)
set -euo pipefail

OS=${1:-}
case $OS in linux | windows) ;; *) echo "usage: $0 linux|windows" >&2; exit 2 ;; esac

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck disable=SC1091
. "$HERE/versions.env"
OUT=${OUT:-$HERE/../../target/rffmpeg-$OS}
WORK=${WORK:-/tmp/rffmpeg-work}
JOBS=${JOBS:-$(nproc)}
mkdir -p "$OUT" "$WORK"
OUT=$(cd "$OUT" && pwd)
DEPS=$WORK/deps # static deps install here; never shipped
mkdir -p "$DEPS" "$WORK/dl" "$WORK/src"
export PKG_CONFIG_PATH=$DEPS/lib/pkgconfig
export CFLAGS="-O2 -fPIC"

echo "== build deps"
# clang: --enable-cuda-llvm compiles the scale_cuda kernels to PTX.
PKGS=(build-essential ca-certificates clang cmake curl meson nasm ninja-build pkg-config xz-utils)
if [ "$OS" = linux ]; then
    PKGS+=(libdrm-dev libva-dev patchelf zlib1g-dev)
else
    PKGS+=(gcc-mingw-w64-x86-64-posix g++-mingw-w64-x86-64-posix binutils-mingw-w64-x86-64)
fi
apt-get update
DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "${PKGS[@]}"

# Cross settings for the static deps. Linux builds natively.
OPUS_CROSS=() MESON_CROSS=() CMAKE_CROSS=() X264_CROSS=()
if [ "$OS" = windows ]; then
    T=x86_64-w64-mingw32
    # The posix thread model: libvpl needs std::thread.
    update-alternatives --set $T-gcc /usr/bin/$T-gcc-posix
    update-alternatives --set $T-g++ /usr/bin/$T-g++-posix
    export PKG_CONFIG_LIBDIR=$PKG_CONFIG_PATH # no host .pc files
    cat > "$WORK/cross.meson" <<EOC
[binaries]
c = '$T-gcc'
cpp = '$T-g++'
ar = '$T-ar'
strip = '$T-strip'
windres = '$T-windres'
pkg-config = 'pkg-config'
[host_machine]
system = 'windows'
cpu_family = 'x86_64'
cpu = 'x86_64'
endian = 'little'
EOC
    # Opus adds _FORTIFY_SOURCE unless it is set; mingw would need libssp.
    OPUS_CROSS=(--host="$T" CFLAGS="$CFLAGS -D_FORTIFY_SOURCE=0")
    MESON_CROSS=(--cross-file "$WORK/cross.meson")
    CMAKE_CROSS=(-DCMAKE_SYSTEM_NAME=Windows -DCMAKE_SYSTEM_PROCESSOR=x86_64
        -DCMAKE_C_COMPILER="$T-gcc" -DCMAKE_CXX_COMPILER="$T-g++" -DCMAKE_RC_COMPILER="$T-windres"
        -DCMAKE_FIND_ROOT_PATH="$DEPS" -DCMAKE_FIND_ROOT_PATH_MODE_PROGRAM=NEVER)
    X264_CROSS=(--host="$T" --cross-prefix="$T-")
fi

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
    ./configure "${X264_CROSS[@]}" --prefix="$DEPS" --enable-static --enable-pic --disable-cli \
        --disable-opencl --disable-avs --disable-swscale --disable-lavf \
        --disable-ffms --disable-gpac --disable-lsmash &&
    make -j"$JOBS" && make install)

fetch DAV1D
meson setup "${MESON_CROSS[@]}" "$WORK/src/dav1d/b" "$WORK/src/dav1d" --prefix="$DEPS" --libdir=lib \
    --buildtype=release --default-library=static -Db_staticpic=true \
    -Denable_tools=false -Denable_tests=false -Denable_examples=false
ninja -C "$WORK/src/dav1d/b" install

fetch SVTAV1
cmake -S "$WORK/src/svtav1" -B "$WORK/src/svtav1/b" -G Ninja "${CMAKE_CROSS[@]}" \
    -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$DEPS" -DCMAKE_INSTALL_LIBDIR=lib \
    -DBUILD_SHARED_LIBS=OFF -DCMAKE_POSITION_INDEPENDENT_CODE=ON \
    -DBUILD_APPS=OFF -DBUILD_DEC=OFF -DBUILD_TESTING=OFF
ninja -C "$WORK/src/svtav1/b" install

fetch OPUS
(cd "$WORK/src/opus" &&
    ./configure "${OPUS_CROSS[@]}" --prefix="$DEPS" --disable-shared --enable-static --with-pic \
        --disable-doc --disable-extra-programs &&
    make -j"$JOBS" && make install)

if [ "$OS" = windows ]; then
    fetch AMF # headers only; the runtime comes with the AMD driver
    mkdir -p "$DEPS/include/AMF"
    cp -r "$WORK/src/amf/AMF/." "$DEPS/include/AMF/"
    fetch LIBVPL # static dispatcher; the runtime comes with the Intel driver
    cmake -S "$WORK/src/libvpl" -B "$WORK/src/libvpl/b" -G Ninja "${CMAKE_CROSS[@]}" \
        -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$DEPS" -DCMAKE_INSTALL_LIBDIR=lib \
        -DBUILD_SHARED_LIBS=OFF -DBUILD_TESTS=OFF -DBUILD_EXAMPLES=OFF -DINSTALL_EXAMPLES=OFF \
        -DBUILD_TOOLS=OFF
    ninja -C "$WORK/src/libvpl/b" install
    # The static dispatcher is C++, but vpl.pc does not say so.
    sed -i 's/^Libs.private:.*/Libs.private: -lstdc++/' "$DEPS/lib/pkgconfig/vpl.pc"
fi

echo "== configure ffmpeg"
csv() { local IFS=,; echo "$*"; }
ENCODERS=(libx264 libsvtav1 libopus aac h264_nvenc hevc_nvenc av1_nvenc)
DECODERS=(h264 hevc av1 libdav1d opus aac vp9)
HWACCELS=(h264_nvdec hevc_nvdec av1_nvdec)
PARSERS=(h264 hevc av1 opus aac vp9)
BSFS=(extract_extradata aac_adtstoasc vp9_superframe)
# testsrc2: test clips (`ffmpeg -filter_complex testsrc2=...`). scale_cuda:
# the player scales and converts NVDEC frames on the GPU.
FILTERS=(buffer buffersink format null scale aresample testsrc2 scale_cuda)
if [ "$OS" = linux ]; then
    ENCODERS+=(h264_vaapi hevc_vaapi av1_vaapi)
    HWACCELS+=(h264_vaapi hevc_vaapi av1_vaapi)
    FILTERS+=(hwmap scale_vaapi)
    # -nyxov: libavcodec-nyxov.so.63 never clashes with a distro FFmpeg of
    # the same major, not even in one process.
    OS_FLAGS=(--enable-vaapi --enable-libdrm --enable-zlib --extra-cflags=-fPIC
        --build-suffix=-nyxov)
else
    ENCODERS+=(h264_amf hevc_amf av1_amf h264_qsv hevc_qsv av1_qsv h264_mf)
    FILTERS+=(scale_d3d11)
    # The d3d11va2 hwaccels live in objects that only the d3d11va ones build.
    HWACCELS+=(h264_d3d11va h264_d3d11va2 hevc_d3d11va hevc_d3d11va2 av1_d3d11va av1_d3d11va2)
    # -static: libgcc, libstdc++ (libvpl) and winpthread go into the DLLs.
    OS_FLAGS=(--target-os=mingw32 --arch=x86_64 --cross-prefix="$T-" --pkg-config=pkg-config
        --enable-d3d11va --enable-amf --enable-libvpl --enable-mediafoundation
        --extra-cflags=-I"$DEPS/include" --extra-ldflags=-static)
fi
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
    --enable-ffnvcodec --enable-cuda --enable-nvenc --enable-nvdec --enable-cuda-llvm
    "${OS_FLAGS[@]}"
)
fetch FFMPEG
cd "$WORK/src/ffmpeg"
patch -p1 < "$HERE/nvenc-surfaces.patch"
patch -p1 < "$HERE/vaapi-amd-hevc.patch"
./configure "${CONFIGURE[@]}"
make -j"$JOBS"
rm -rf "${OUT:?}"/*
make install

echo "== package"
cd "$OUT"
mkdir -p licenses
if [ "$OS" = windows ]; then
    # ffmpeg.exe and ffprobe.exe stay in bin/ next to the DLLs they load.
    "$T-strip" --strip-unneeded bin/*.dll bin/*.exe
    rm -rf share lib/*.dll.a lib/*.def
    mv bin/*.lib lib/ # MSVC import libs: ffmpeg-sys-next reads FFMPEG_DIR/lib
else
mkdir -p tools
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
# Relative paths: the bundle works from any folder.
# shellcheck disable=SC2016
sed -i "s#$OUT#\${pcfiledir}/../..#g" lib/pkgconfig/*.pc
# ffmpeg-sys-next asks pkg-config for libavcodec, not libavcodec-nyxov.
for f in lib/pkgconfig/*-nyxov.pc; do ln -sf "$(basename "$f")" "${f%-nyxov.pc}.pc"; done
fi

cp "$WORK/src/ffmpeg/"COPYING.* "$WORK/src/ffmpeg/LICENSE.md" licenses/
LICS=(x264:COPYING dav1d:COPYING opus:COPYING svtav1:LICENSE.md svtav1:LICENSE-BSD2.md svtav1:PATENTS.md)
[ "$OS" = windows ] && LICS+=(libvpl:LICENSE)
for d in "${LICS[@]}"; do
    cp "$WORK/src/${d%%:*}/${d##*:}" "licenses/${d%%:*}-${d##*:}"
done
# nv-codec-headers ships no license file; the MIT text is the header comment.
sed -n '1,/\*\//p' "$WORK/src/nvcodec/include/ffnvcodec/dynlink_cuda.h" > licenses/nvcodec-MIT.txt
[ "$OS" = windows ] && sed -n '1,/\*\//p' "$WORK/src/amf/AMF/core/Version.h" > licenses/amf-MIT.txt

{
    echo "ffmpeg $FFMPEG_VERSION, x264 $X264_VERSION, dav1d $DAV1D_VERSION, SVT-AV1 $SVTAV1_VERSION," \
        "Opus $OPUS_VERSION, nv-codec-headers $NVCODEC_VERSION"
    [ "$OS" = windows ] && echo "AMF $AMF_VERSION, libvpl $LIBVPL_VERSION"
    echo "patched: nvenc-surfaces.patch, vaapi-amd-hevc.patch"
    echo "configure: ${CONFIGURE[*]}"
    if [ "$OS" = windows ]; then
        # No Windows host here to run ffmpeg.exe: list what configure enabled.
        echo; echo "== enabled components"
        grep -E '^#define CONFIG_[A-Z0-9_]+_(ENCODER|DECODER|HWACCEL|FILTER|MUXER|DEMUXER|PARSER|BSF) 1' \
            "$WORK/src/ffmpeg/config_components.h" | cut -d' ' -f2
    else
        for q in -buildconf -encoders -decoders -hwaccels -filters -muxers -demuxers; do
            echo; echo "== ffmpeg $q"
            tools/ffmpeg -hide_banner "$q" 2>&1
        done
    fi
} > BUILDINFO
echo "== done: $OUT"
du -sh lib bin 2>/dev/null || true
