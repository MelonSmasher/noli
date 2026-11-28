#!/usr/bin/env bash
# Archives what every platform shares, after build-ios.sh and build-android.sh:
#   dist/client-mobile/bindings/noli-client-mobile-bindings.zip
#     the committed generated bindings (swift/, kotlin/); generate-bindings.sh
#     --check proves they match the library built from the same commit.
#   dist/client-mobile/notices/noli-client-mobile-notices.zip
#     <name>@<version>/...   the notices of every component linked into any
#                            target (scripts/notices.py), merged; the same
#                            component must have identical files everywhere
#     <target>.crates.json   per target: components, licences, notice files
# Each with a per-file SHA-256 list (<zip>.contents).
set -euo pipefail
source "$(dirname "$0")/lib.sh"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

out="$out_root/bindings"
rm -rf "$out" && mkdir -p "$out" "$work/bindings"
cp -R "$crate/bindings/swift" "$crate/bindings/kotlin" "$work/bindings/"
zip_dir "$work/bindings" "$out/noli-client-mobile-bindings.zip"
echo "ok: $out/noli-client-mobile-bindings.zip ($(wc -l < "$out/noli-client-mobile-bindings.zip.contents" | tr -d ' ') files)"

out="$out_root/notices"
rm -rf "$out" && mkdir -p "$out" "$work/notices"
targets=0
for platform in ios android; do
  for notices in "$out_root/$platform"/notices-*; do
    [ -d "$notices" ] || continue
    target="${notices##*/notices-}"
    targets=$((targets + 1))
    cp "$notices/crates.json" "$work/notices/$target.crates.json"
    for component in "$notices"/*/; do
      key="$(basename "$component")"
      if [ -d "$work/notices/$key" ]; then
        diff -r "$component" "$work/notices/$key" >/dev/null \
          || { echo "$key has different notices for $target than for an earlier target" >&2; exit 1; }
      else
        cp -R "$component" "$work/notices/$key"
      fi
    done
  done
done
[ "$targets" = 4 ] || { echo "expected notices for 4 targets, found $targets" >&2; exit 1; }
zip_dir "$work/notices" "$out/noli-client-mobile-notices.zip"
echo "ok: $out/noli-client-mobile-notices.zip ($(find "$work/notices" -mindepth 1 -maxdepth 1 -type d | wc -l | tr -d ' ') components, $targets targets)"
