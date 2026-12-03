#!/usr/bin/env bash
# Build only in a disposable root Ubuntu 22.04 container. Never run on a host.
# Cache complete staged installs, not build directories or success markers.
set -euo pipefail

fail() { printf 'WEBKIT_SDK_FAILED: %s\n' "$*" >&2; exit 1; }
[[ $# -eq 0 || ( $# -eq 1 && $1 == --verify-only ) ]] || fail 'Usage: bash build-webkit-runtime.sh [--verify-only]'
[[ $(id -u) -eq 0 ]] || fail 'Requires root in a disposable Ubuntu 22.04 container, not the host.'
[[ -f /.dockerenv || -f /run/.containerenv ]] || fail 'No Docker/Podman container marker; refusing to modify this system.'
# shellcheck disable=SC1091
source /etc/os-release
[[ $ID == ubuntu && $VERSION_ID == 22.04 ]] || fail 'Only Ubuntu 22.04 containers are supported.'
case $(uname -m) in
    x86_64) multiarch=x86_64-linux-gnu; cpu_flags='-march=x86-64 -mtune=generic' ;;
    aarch64) multiarch=aarch64-linux-gnu; cpu_flags='-march=armv8-a -mtune=generic' ;;
    *) fail 'This SDK definition targets Linux x86_64 and aarch64.' ;;
esac
[[ $(getconf GNU_LIBC_VERSION) == 'glibc 2.35' ]] || fail 'Requires the real Jammy glibc 2.35 build baseline.'

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
runtime_dir=$script_dir/webkit-runtime
# shellcheck disable=SC1091
source "$runtime_dir/sources.env"
# Never inherit native-CPU flags, an unrelated SDK, or injected loader paths.
unset CFLAGS CXXFLAGS CPPFLAGS LDFLAGS CMAKE_PREFIX_PATH PKG_CONFIG_PATH PKG_CONFIG_LIBDIR LD_LIBRARY_PATH LD_PRELOAD
export LC_ALL=C

if [[ ${1:-} == --verify-only ]]; then
    # No apt, network, build, installation, ldconfig, or marker-only shortcut.
    exec python3 "$runtime_dir/runtime-state.py" verify-installed
fi

if [[ ${NOLI_WEBKIT_BUILD_JOBS+set} == set ]]; then
    jobs=$NOLI_WEBKIT_BUILD_JOBS
else
    # Unified WebKit translation units need headroom beyond 4 GiB per job.
    memory_kib=$(awk '$1 == "MemTotal:" { print $2 }' /proc/meminfo)
    jobs=$((memory_kib / (5 * 1024 * 1024)))
    cpu_count=$(nproc)
    [[ $jobs -le $cpu_count ]] || jobs=$cpu_count
    [[ $jobs -ge 1 ]] || jobs=1
fi
[[ $jobs =~ ^[1-9][0-9]*$ ]] || fail 'NOLI_WEBKIT_BUILD_JOBS must be a positive integer.'
cache=${NOLI_WEBKIT_RUNTIME_CACHE_DIR:-/var/cache/noli-webkit-runtime}
mkdir -p -- "$cache"
cache=$(realpath -- "$cache")
[[ $cache != / && $cache != /usr && $cache != /usr/* ]] || fail 'SDK cache must be separate from /usr.'
export DEBIAN_FRONTEND=noninteractive
apt-get update
# Actual 2.52.6 minima: GLib 2.70, GStreamer 1.18.4 (MediaRecorder 1.20),
# ICU 70.1, GTK3 3.22, CMake 3.20, GCC 12.2. Jammy meets every library
# requirement except JPEG XL. Do not replace GLib/GStreamer with a newer ABI.
apt-get install -y --no-install-recommends \
    build-essential "gcc-12=$GCC_PACKAGE_VERSION" "g++-12=$GCC_PACKAGE_VERSION" \
    cmake ninja-build lld pkg-config bison flex gperf ruby perl python3 python3-setuptools patch \
    curl ca-certificates xz-utils binutils squashfs-tools gettext unifdef \
    gobject-introspection libgirepository1.0-dev \
    libglib2.0-dev libgtk-3-dev libsoup-3.0-dev libgcrypt20-dev libtasn1-6-dev \
    libharfbuzz-dev libicu-dev libjpeg-dev libpng-dev libwebp-dev libxml2-dev \
    libxslt1-dev libsqlite3-dev zlib1g-dev libepoxy-dev libdrm-dev libgbm-dev \
    libwayland-dev wayland-protocols libseccomp-dev bubblewrap xdg-dbus-proxy \
    libsecret-1-dev libhyphen-dev libenchant-2-dev libmanette-0.2-dev libavif-dev \
    libwoff-dev liblcms2-dev libbrotli-dev libsystemd-dev libsysprof-4-dev flite1-dev \
    libatk-bridge2.0-dev libatspi2.0-dev libxt-dev libx11-dev libxcomposite-dev \
    libxdamage-dev libxrandr-dev libxrender-dev libegl1-mesa-dev libgles2-mesa-dev \
    libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev libgstreamer-plugins-bad1.0-dev

export CC=/usr/bin/gcc-12 CXX=/usr/bin/g++-12
pkg-config --atleast-version=2.70 glib-2.0 || fail 'GLib 2.70 or newer is required.'
pkg-config --atleast-version=1.20 gstreamer-1.0 || fail 'GStreamer 1.20 or newer is required for MediaRecorder.'
pkg-config --atleast-version=70.1 icu-uc || fail 'ICU 70.1 or newer is required.'
dpkg --compare-versions "$(gcc-12 -dumpfullversion)" ge 12.2 || fail 'GCC 12.2 or newer is required.'

# Definition hash includes this script, runtime tools, source pins and patches;
# identity additionally binds exact installed apt versions, OS, architecture and
# glibc. A cache from another ABI/dependency set can never be selected by name.
key=$(python3 "$runtime_dir/runtime-state.py" key)
archive=$cache/sdk-$key.tar.gz
work=$(mktemp -d /tmp/noli-webkit-sdk.XXXXXXXX)
trap 'rm -rf -- "$work"' EXIT
stage=$work/stage
mkdir -p "$stage"

if [[ -f $archive && -f $archive.sha256 ]]; then
    expected=$(cat -- "$archive.sha256")
    [[ $expected =~ ^[a-f0-9]{64}$ ]] || fail 'Malformed SDK cache checksum.'
    printf '%s  %s\n' "$expected" "$archive" | sha256sum --check --strict -
    python3 "$runtime_dir/runtime-state.py" extract "$stage" --archive "$archive"
    python3 "$runtime_dir/runtime-state.py" verify "$stage"
    python3 "$runtime_dir/verify-elf-floor.py" --directory "$stage"
    cp -a "$stage/usr/." /usr/
    ldconfig
    python3 "$runtime_dir/runtime-state.py" verify-installed
    exit 0
fi

fetch() {
    local name=$1 url=$2 checksum=$3
    local destination=$work/$name.tar
    curl --fail --location --silent --show-error --retry 2 \
        --proto '=https' --proto-redir '=https' "$url" -o "$destination"
    printf '%s  %s\n' "$checksum" "$destination" | sha256sum --check --strict -
    mkdir -p "$work/$name"
    tar --extract --file "$destination" --directory "$work/$name" \
        --strip-components=1 --no-same-owner --no-same-permissions
}

fetch jpegxl "$JPEGXL_URL" "$JPEGXL_SHA256"
fetch highway "$HIGHWAY_URL" "$HIGHWAY_SHA256"
# Use libjxl's exact pinned Highway sources; never invoke deps.sh or allow it
# to fetch unverified submodules. Brotli and LCMS2 come from native Jammy apt.
cp -a "$work/highway/." "$work/jpegxl/third_party/highway/"
common=(-G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=/usr
        -DCMAKE_INSTALL_LIBDIR=lib/$multiarch -DCMAKE_INSTALL_LIBEXECDIR=lib/$multiarch
        -DCMAKE_C_COMPILER="$CC" -DCMAKE_CXX_COMPILER="$CXX"
        -DCMAKE_EXE_LINKER_FLAGS=-fuse-ld=lld -DCMAKE_SHARED_LINKER_FLAGS=-fuse-ld=lld
        -DCMAKE_MODULE_LINKER_FLAGS=-fuse-ld=lld
        "-DCMAKE_C_FLAGS_RELEASE=-O2 -DNDEBUG $cpu_flags"
        "-DCMAKE_CXX_FLAGS_RELEASE=-O2 -DNDEBUG $cpu_flags")
cmake -S "$work/jpegxl" -B "$work/jpegxl-build" "${common[@]}" \
    -DBUILD_TESTING=OFF -DBUILD_SHARED_LIBS=ON \
    -DJPEGXL_FORCE_SYSTEM_BROTLI=ON -DJPEGXL_FORCE_SYSTEM_LCMS2=ON \
    -DJPEGXL_ENABLE_SKCMS=OFF -DJPEGXL_ENABLE_SJPEG=OFF \
    -DJPEGXL_ENABLE_JPEGLI=OFF -DJPEGXL_ENABLE_TOOLS=OFF \
    -DJPEGXL_ENABLE_DEVTOOLS=OFF -DJPEGXL_ENABLE_BENCHMARK=OFF \
    -DJPEGXL_ENABLE_EXAMPLES=OFF -DJPEGXL_ENABLE_JNI=OFF \
    -DJPEGXL_ENABLE_DOXYGEN=OFF -DJPEGXL_ENABLE_MANPAGES=OFF \
    -DJPEGXL_ENABLE_OPENEXR=OFF -DJPEGXL_ENABLE_FUZZERS=OFF \
    -DJPEGXL_ENABLE_TCMALLOC=OFF
cmake --build "$work/jpegxl-build" --parallel "$jobs"
DESTDIR=$stage cmake --install "$work/jpegxl-build" --strip
# WebKit's configure/link needs the newly built decoder in the standard layout.
cp -a "$stage/usr/." /usr/
ldconfig
pkg-config --exact-version="$JPEGXL_VERSION" libjxl || fail 'Installed JPEG XL version differs from pin.'

fetch webkit "$WEBKIT_URL" "$WEBKIT_SHA256"
patch --batch --fuzz=0 --directory "$work/webkit" --strip=1 \
    --input "$runtime_dir/gbm-shm-fallback.patch"
backtrace_library=$($CC -print-file-name=libbacktrace.a)
backtrace_include=$($CC -print-file-name=include)
[[ -f $backtrace_library && -f $backtrace_include/backtrace.h ]] || fail 'GCC libbacktrace development files are missing.'
export WEBKIT_NINJA_LINK_MAX=1 WEBKIT_NINJA_COMPILE_MAX="$jobs"
cmake -S "$work/webkit" -B "$work/webkit-build" "${common[@]}" \
    -DPORT=GTK -DUSE_GTK4=OFF -DENABLE_DOCUMENTATION=OFF \
    -DLIBBACKTRACE_LIBRARY="$backtrace_library" -DLIBBACKTRACE_INCLUDE_DIR="$backtrace_include"
# Keep upstream WebKit runtime defaults: Skia/GPU, sandbox, X11/Wayland,
# IndexedDB, WebAudio/video/MediaRecorder, speech, gamepad, JPEGXL/AVIF,
# accessibility, secret storage, WebDriver and introspection all remain enabled.
cmake --build "$work/webkit-build" --parallel "$jobs"
DESTDIR=$stage cmake --install "$work/webkit-build" --strip
python3 "$runtime_dir/runtime-state.py" bundle-config "$stage"
python3 "$runtime_dir/runtime-state.py" record "$stage"
python3 "$runtime_dir/runtime-state.py" verify "$stage"
python3 "$runtime_dir/verify-elf-floor.py" --directory "$stage"
cp -a "$stage/usr/." /usr/
ldconfig
python3 "$runtime_dir/runtime-state.py" verify-installed

# Publish only a complete verified install; interrupted builds cannot produce a
# usable cache. The checksum is outside the archive so corruption is caught
# before extraction; inside, every installed file/link has its own manifest.
partial=$work/sdk.tar.gz
tar -C "$stage" -czf "$partial" usr
sha256sum "$partial" | cut -d' ' -f1 > "$work/sdk.sha256"
# Drop archives for other runtime identities so a saved cache holds one SDK.
find "$cache" -maxdepth 1 -type f -name 'sdk-*.tar.gz*' ! -name "sdk-$key.tar.gz*" -delete
mv -f -- "$partial" "$archive"
mv -f -- "$work/sdk.sha256" "$archive.sha256"
printf 'NOLI_WEBKIT_RUNTIME_CACHE %s\n' "$archive"
