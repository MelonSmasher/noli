#!/usr/bin/env bash
# Builds the iOS release artifact of noli-client-mobile on macOS:
#   dist/client-mobile/ios/NoliClientMobile.xcframework.zip
#     NoliClientMobile.xcframework/{ios-arm64,ios-arm64-simulator}/
#       libnoli_client_mobile.a + Headers/{NoliClientMobileFFI.h,module.modulemap}
# plus <zip>.contents (per-file SHA-256), build.json (toolchain) and the
# crates linked for each target with their redistribution notices
# (notices-<target>/, scripts/notices.py).
#
# The static libraries leave the Mesh Core symbols undefined: the app links
# them next to Mesh Core's XCFramework (one Go runtime per process). Checks,
# each failing the build: no LLVM bitcode remains and Xcode's nm reads every
# member; each library defines every symbol the committed bindings call and
# imports exactly the core symbols src/mesh.rs declares; and each slice links
# with the Swift bindings using Xcode's compiler and linker.
set -euo pipefail
source "$(dirname "$0")/lib.sh"

[ "$(uname -s)" = Darwin ] || { echo "build-ios.sh needs macOS (xcodebuild)" >&2; exit 2; }
out="$out_root/ios"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
rm -rf "$out" && mkdir -p "$out"
cd "$repo"

headers="$work/headers"
mkdir -p "$headers"
cp "$crate/bindings/swift/NoliClientMobileFFI.h" "$headers/"
cp "$crate/bindings/swift/NoliClientMobileFFI.modulemap" "$headers/module.modulemap"

# rust-objcopy (shipped with the pinned toolchain) loads the toolchain's libLLVM.
toolchain_lib="$(rustc --print sysroot)/lib"
objcopy="$toolchain_lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin/rust-objcopy"

args=()
for target in aarch64-apple-ios aarch64-apple-ios-sim; do
  # Without LTO, rustc embeds no LLVM bitcode in this crate's objects or its
  # dependencies'. The prebuilt standard library still carries
  # `__LLVM,__bitcode` sections: from a newer LLVM than Xcode's, so Xcode's
  # tools cannot read them, and Apple no longer accepts bitcode. They are
  # removed below; the machine code is untouched.
  cargo build --locked -j "${CARGO_JOBS:-4}" --config profile.mobile-release.lto=false \
    --profile mobile-release --target "$target" -p noli-client-mobile --lib
  mkdir -p "$work/$target"
  library="$work/$target/libnoli_client_mobile.a"
  DYLD_LIBRARY_PATH="$toolchain_lib" "$objcopy" --remove-section=__LLVM,__bitcode --remove-section=__LLVM,__cmdline \
    "$target_dir/$target/mobile-release/libnoli_client_mobile.a" "$library"
  ranlib "$library"
  sections="$(otool -l "$library" | grep -c 'sectname __bitcode' || true)"
  [ "$sections" = 0 ] || { echo "$target: $sections bitcode sections remain" >&2; exit 1; }
  # Xcode's nm must read every member; any error fails the build.
  nm -g -U -j "$library" > "$work/$target.defined" 2> "$work/$target.nm-errors"
  nm -g -u -j "$library" > "$work/$target.undefined" 2>> "$work/$target.nm-errors"
  if grep -q 'error' "$work/$target.nm-errors"; then cat "$work/$target.nm-errors" >&2; exit 1; fi
  check_symbols "$work/$target.defined" "$work/$target.undefined" "$target"
  linked_crates "$target" > "$out/crates-$target.txt"
  python3 "$crate/scripts/notices.py" "$target" "$out/crates-$target.txt" "$out/notices-$target"
  args+=(-library "$library" -headers "$headers")
done

xcodebuild -create-xcframework "${args[@]}" -output "$work/xc/NoliClientMobile.xcframework" >/dev/null
for slice in ios-arm64 ios-arm64-simulator; do
  [ -f "$work/xc/NoliClientMobile.xcframework/$slice/libnoli_client_mobile.a" ] \
    || { echo "XCFramework lacks the $slice slice" >&2; exit 1; }
done
# Xcode's Swift compiler and linker accept each slice: the committed Swift
# bindings compile against the shipped header and module map and link with
# the library and a stand-in for the three Mesh Core symbols
# (tests/hosts/core.c), as an app links them with Mesh Core's XCFramework.
for slice in ios-arm64:iphoneos:arm64-apple-ios16.0 ios-arm64-simulator:iphonesimulator:arm64-apple-ios16.0-simulator; do
  IFS=: read -r name sdk triple <<<"$slice"
  root="$work/xc/NoliClientMobile.xcframework/$name"
  xcrun --sdk "$sdk" clang -c -target "$triple" -DNOLI_TEST_MESH_ABI="$(tr -d '\n' < "$crate/MOBILE_C_ABI")" \
    "$crate/tests/hosts/core.c" -o "$work/$name-core.o"
  xcrun --sdk "$sdk" swiftc -swift-version 5 -target "$triple" -I "$root/Headers" \
    "$crate/bindings/swift/NoliClientMobile.swift" "$crate/tests/hosts/swift/main.swift" \
    "$work/$name-core.o" "$root/libnoli_client_mobile.a" -o "$work/$name-host"
  platform="$(xcrun vtool -show-build "$work/$name-host" | awk '/platform/ { print $2; exit }')"
  echo "ok: $name links with the Swift bindings (platform $platform, $(lipo -archs "$work/$name-host"))"
done
zip_dir "$work/xc" "$out/NoliClientMobile.xcframework.zip"

xcode="$(xcodebuild -version | tr '\n' ' ' | sed 's/ *$//')"
sdk="$(xcrun --sdk iphoneos --show-sdk-version)"
build_info "$out/build.json" ios "\"xcode\": \"$xcode\",
  \"ios_sdk\": \"$sdk\",
  \"targets\": [\"aarch64-apple-ios\", \"aarch64-apple-ios-sim\"],
  \"slices\": [\"ios-arm64\", \"ios-arm64-simulator\"],
  \"lto\": false,
  \"links_with\": \"Mesh Core NoliMesh.xcframework (mobile_c_abi $(tr -d '\n' < "$crate/MOBILE_C_ABI"))\""
echo "ok: $(du -h "$out/NoliClientMobile.xcframework.zip" | cut -f1) $out/NoliClientMobile.xcframework.zip"
