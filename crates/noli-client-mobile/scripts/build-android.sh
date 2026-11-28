#!/usr/bin/env bash
# Builds the Android release artifact of noli-client-mobile with the pinned
# NDK (Linux CI or macOS):
#   dist/client-mobile/android/noli-client-mobile-android.zip
#     jniLibs/{arm64-v8a,x86_64}/libnoli_client_mobile.so
# plus <zip>.contents (per-file SHA-256), build.json (toolchain) and the
# crates linked for each target with their redistribution notices
# (notices-<target>/, scripts/notices.py).
#
# Each library is what UniFFI's Kotlin bindings load through JNA. It is
# linked against a link-time stub of Mesh Core (nolimesh-link-stub.c) so it
# records `NEEDED libnolimesh.so`; the app packages Mesh Core's real
# libnolimesh.so beside it. Checks, each failing the build:
#   - every PT_LOAD segment is 16 KiB aligned (Android 15+ 16 KiB pages);
#     --negative-control also proves a 4 KiB-aligned library is rejected;
#   - NEEDED is libnolimesh.so plus Android system libraries only;
#   - it exports every symbol the committed bindings call, defines no Mesh
#     Core symbol and imports exactly the ones src/mesh.rs declares.
#
# NDK: $ANDROID_NDK, else $ANDROID_HOME/ndk/$NDK_VERSION; its
# source.properties must report exactly NDK_VERSION.
set -euo pipefail
source "$(dirname "$0")/lib.sh"

NDK_VERSION="${NDK_VERSION:-30.0.16248370}"
ANDROID_API="${ANDROID_API:-26}"
ANDROID_NDK="${ANDROID_NDK:-${ANDROID_HOME:-/opt/homebrew/share/android-commandlinetools}/ndk/$NDK_VERSION}"
revision="$(sed -n 's/^Pkg.Revision *= *//p' "$ANDROID_NDK/source.properties" 2>/dev/null || true)"
[ "$revision" = "$NDK_VERSION" ] || { echo "NDK at $ANDROID_NDK is '$revision', expected $NDK_VERSION" >&2; exit 2; }
host="$(uname -s | tr '[:upper:]' '[:lower:]')-x86_64" # the NDK ships universal binaries here on Apple silicon
bin="$ANDROID_NDK/toolchains/llvm/prebuilt/$host/bin"
SYSTEM_LIBS='libc.so|libm.so|libdl.so|liblog.so'

out="$out_root/android"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# check_16k <library>: every loadable segment aligned to at least 16 KiB.
check_16k() {
  local aligns
  aligns="$("$bin/llvm-readelf" -lW "$1" | awk '$1 == "LOAD" { print $NF }')"
  [ -n "$aligns" ] || { echo "$1: no PT_LOAD segments" >&2; return 1; }
  while read -r align; do
    if (( align < 0x4000 )); then echo "$1: PT_LOAD aligned to $align, need 0x4000" >&2; return 1; fi
  done <<<"$aligns"
}

abi_of() { case "$1" in aarch64-linux-android) echo arm64-v8a ;; x86_64-linux-android) echo x86_64 ;; esac; }

if [ "${1:-}" = "--negative-control" ]; then
  "$bin/aarch64-linux-android$ANDROID_API-clang" -shared -fPIC -Wl,-z,max-page-size=4096 \
    -o "$work/four-k.so" "$crate/scripts/nolimesh-link-stub.c"
  if check_16k "$work/four-k.so" 2>/dev/null; then
    echo "negative control failed: a 4 KiB-aligned library passed the 16 KiB check" >&2; exit 1
  fi
  echo "ok: negative control (a 4 KiB-aligned library) is rejected"
fi

rm -rf "$out" && mkdir -p "$out/jni/jniLibs"
cd "$repo"
for target in aarch64-linux-android x86_64-linux-android; do
  abi="$(abi_of "$target")"
  clang="$bin/$target$ANDROID_API-clang"
  mkdir -p "$work/stub/$abi" "$out/jni/jniLibs/$abi"
  "$clang" -shared -fPIC -Wl,-soname,libnolimesh.so -Wl,-z,max-page-size=16384 \
    -o "$work/stub/$abi/libnolimesh.so" "$crate/scripts/nolimesh-link-stub.c"
  upper="$(tr '[:lower:]-' '[:upper:]_' <<<"$target")"
  env "CARGO_TARGET_${upper}_LINKER=$clang" "CC_${target//-/_}=$clang" "AR_${target//-/_}=$bin/llvm-ar" \
    cargo rustc --locked -j "${CARGO_JOBS:-4}" --profile mobile-release --target "$target" -p noli-client-mobile \
      --lib --crate-type cdylib -- \
      -L "native=$work/stub/$abi" -l dylib=nolimesh -C link-arg=-Wl,-z,max-page-size=16384
  library="$out/jni/jniLibs/$abi/libnoli_client_mobile.so"
  cp "$target_dir/$target/mobile-release/libnoli_client_mobile.so" "$library"

  check_16k "$library"
  needed="$("$bin/llvm-readelf" -dW "$library" | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p' | LC_ALL=C sort)"
  grep -qx 'libnolimesh.so' <<<"$needed" || { echo "$abi: libnolimesh.so is not NEEDED" >&2; exit 1; }
  other="$(grep -vxE "libnolimesh.so|$SYSTEM_LIBS" <<<"$needed" || true)"
  [ -z "$other" ] || { echo "$abi: unexpected NEEDED libraries: $other" >&2; exit 1; }
  "$bin/llvm-nm" -D --defined-only -j "$library" > "$work/$abi.defined"
  "$bin/llvm-nm" -D --undefined-only -j "$library" > "$work/$abi.undefined"
  check_symbols "$work/$abi.defined" "$work/$abi.undefined" "$abi"
  echo "ok: $abi 16 KiB aligned, NEEDED [$(tr '\n' ' ' <<<"$needed" | sed 's/ $//')]"
  linked_crates "$target" > "$out/crates-$target.txt"
  python3 "$crate/scripts/notices.py" "$target" "$out/crates-$target.txt" "$out/notices-$target"
done

zip_dir "$out/jni" "$out/noli-client-mobile-android.zip"
rm -rf "$out/jni"
build_info "$out/build.json" android "\"ndk\": \"$NDK_VERSION\",
  \"android_api\": $ANDROID_API,
  \"targets\": [\"aarch64-linux-android\", \"x86_64-linux-android\"],
  \"abis\": [\"arm64-v8a\", \"x86_64\"],
  \"page_size\": 16384,
  \"needed\": \"libnolimesh.so\",
  \"links_with\": \"Mesh Core libnolimesh.so (mobile_c_abi $(tr -d '\n' < "$crate/MOBILE_C_ABI"))\""
echo "ok: $(du -h "$out/noli-client-mobile-android.zip" | cut -f1) $out/noli-client-mobile-android.zip"
