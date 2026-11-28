#!/usr/bin/env bash
# Generates the Swift and Kotlin bindings of noli-client-mobile into
# crates/noli-client-mobile/bindings with the pinned UniFFI bindgen (library
# mode, unformatted so the output is the same on every machine).
#
#   generate-bindings.sh           regenerate the committed bindings
#   generate-bindings.sh --check   fail if the committed bindings are stale
set -euo pipefail

crate="$(cd "$(dirname "$0")/.." && pwd)"
cd "$crate/../.."

target_dir="$(cargo metadata --locked --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')"
cargo build --locked -p noli-client-mobile --lib
cargo build --locked -p noli-uniffi-bindgen
library="$target_dir/debug/libnoli_client_mobile.a"

out="$crate/bindings"
if [ "${1:-}" = "--check" ]; then
  out="$(mktemp -d)"
  trap 'rm -rf "$out"' EXIT
fi

for language in swift kotlin; do
  rm -rf "${out:?}/$language"
  "$target_dir/debug/uniffi-bindgen" generate --no-format --library "$library" --language "$language" --out-dir "$out/$language"
done

if [ "${1:-}" = "--check" ]; then
  if ! diff -r "$crate/bindings" "$out"; then
    echo "crates/noli-client-mobile/bindings is stale; run scripts/generate-bindings.sh and review the diff" >&2
    exit 1
  fi
  echo "ok: committed bindings match the library"
fi
