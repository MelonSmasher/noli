#!/usr/bin/env bash
# Compiles the committed Swift and Kotlin bindings into minimal hosts (a
# macOS Swift executable and a JVM Kotlin application) and runs both against
# a real, disposable noli-server: hello/welcome over a paired-key mesh
# ingress connection, server.info, a shell stream batch and a typed error.
# The Mesh Core symbols come from tests/hosts/core.c (see there).
#
# Needs: macOS with Xcode's swiftc, JDK 21 (JAVA_HOME), Gradle, and the Rust
# toolchain from rust-toolchain.toml.
set -euo pipefail
# rustup's proxies first, so rust-toolchain.toml selects the pinned toolchain
# even where another cargo (Homebrew) comes first on PATH.
export PATH="$HOME/.cargo/bin:$PATH"
# The macOS SDK for every compile and link below (cc, swiftc, and rustc's
# cdylib link), explicitly rather than from the caller's environment.
SDKROOT="$(xcrun --sdk macosx --show-sdk-path)"
export SDKROOT

crate="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$crate/../.."
hosts="$crate/tests/hosts"
bindings="$crate/bindings"
target_dir="$(cargo metadata --locked --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')"
work="$(mktemp -d)"
server=""
cleanup() {
  if [ -n "$server" ]; then kill "$server" 2>/dev/null || true; wait "$server" 2>/dev/null || true; fi
  rm -rf "$work"
}
trap cleanup EXIT

# A disposable server: scratch state, file secret store, nothing shared.
cargo build --locked -p noli-server --bin noli-server
mkdir -p "$work/srv" "$work/data" "$work/home"
HOME="$work/home" NOLI_SERVER_DIR="$work/srv" NOLI_DATA_DIR="$work/data" NOLI_SECRET_STORE=file \
  "$target_dir/debug/noli-server" serve >"$work/server.log" 2>&1 &
server=$!
for _ in $(seq 1 600); do
  [ -S "$work/srv/mesh-ingress.sock" ] && break
  kill -0 "$server" 2>/dev/null || { cat "$work/server.log" >&2; exit 1; }
  sleep 0.1
done
[ -S "$work/srv/mesh-ingress.sock" ] || { echo "server never opened its mesh ingress" >&2; cat "$work/server.log" >&2; exit 1; }
export NOLI_TEST_INGRESS="$work/srv/mesh-ingress.sock"
export NOLI_TEST_INSTANCE="5c9fd5440000000000000000000000000000000000000000000000000000beef"

cc -c -O1 -Wall -Werror -DNOLI_TEST_MESH_ABI="$(cat "$crate/MOBILE_C_ABI")" "$hosts/core.c" -o "$work/core.o"
ar rcs "$work/libnolitestcore.a" "$work/core.o"

# Swift: the static library, as the iOS app links it.
cargo build --locked -p noli-client-mobile --lib
# --color never: CI sets CARGO_TERM_COLOR=always, which ends the printed
# note with an escape sequence ("-lm\e[0m" → "ld: library 'm' not found").
native="$(cargo rustc --locked --color never -p noli-client-mobile --lib --crate-type staticlib -- --print native-static-libs 2>&1 \
  | sed -n 's/.*native-static-libs: //p' | tail -n 1)"
[ -n "$native" ] || { echo "rustc printed no native-static-libs" >&2; exit 1; }
echo "swift host: SDK $SDKROOT; native libraries: $native"
swift_host() {
  # shellcheck disable=SC2086 # `native` is a list of linker flags.
  xcrun --sdk macosx swiftc -swift-version 5 -sdk "$SDKROOT" -module-name NoliHost \
    -Xcc -fmodule-map-file="$bindings/swift/NoliClientMobileFFI.modulemap" -I "$bindings/swift" \
    "$bindings/swift/NoliClientMobile.swift" "$hosts/swift/main.swift" \
    "$work/core.o" "$target_dir/debug/libnoli_client_mobile.a" $native \
    -o "$work/swift-host" "$@"
}
if ! swift_host; then
  # Show the driver's and linker's exact invocations, then fail.
  env | grep -E '^(SDKROOT|DEVELOPER_DIR|TOOLCHAINS|LIBRARY_PATH|MACOSX_DEPLOYMENT_TARGET|LDFLAGS|CPATH)=' >&2 || true
  swift_host -v >&2 || true
  exit 1
fi
"$work/swift-host"

# Kotlin: a shared library, as JNA loads it on Android, with the core
# symbols linked in.
mkdir -p "$work/kotlin-native"
cargo rustc --locked -p noli-client-mobile --lib --crate-type cdylib -- -L "native=$work" -l static=nolitestcore
cp "$target_dir/debug/libnoli_client_mobile.dylib" "$work/kotlin-native/"
gradle -p "$hosts/kotlin" --quiet --max-workers=4 run -PnativeDir="$work/kotlin-native"
