#!/usr/bin/env bash
set -euo pipefail

arch=$1
target=$2
root=$PWD
version=${GITHUB_REF_NAME#v}
old_version=0.0.0
bundle_dir="$root/target/release/bundle/appimage"
name="Noli_${version}_${arch}.AppImage"
images=("$bundle_dir"/*.AppImage)
if [[ ${#images[@]} != 1 || ${images[0]} != "$bundle_dir/$name" || ! -f "$bundle_dir/$name" ]]; then
  echo "Expected one AppImage named $name" >&2
  exit 1
fi
if [[ $version == "$old_version" ]]; then
  echo "The stable release must be newer than the qualification baseline $old_version" >&2
  exit 1
fi

baseline=same-source
stable_tag='^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$'
tags=$(git tag --list --sort=-version:refname 'v*')
while IFS= read -r tag; do
  [[ $tag =~ $stable_tag ]] || continue
  dpkg --compare-versions "${tag#v}" lt "$version" || continue
  if git grep -qF NOLI_UPDATE_QUALIFICATION_API "refs/tags/$tag" -- app/src-tauri/src/desktop_update/; then
    baseline=$tag
  else
    status=$?
    if (( status != 1 )); then exit "$status"; fi
  fi
  # Do not skip over an older stable release that lacked the updater.
  break
done <<< "$tags"
echo "Desktop update qualification baseline: $baseline"

DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends xdotool xclip
# Keep the exact production bytes out of the bundler's output directory during the baseline build.
work=$(mktemp -d "$root/.qualify-update.XXXXXXXX")
baseline_tree=
mv -- "$bundle_dir/$name" "$work/$name"
restore_payload() {
  mv -- "$work/$name" "$bundle_dir/$name" || return
  if [[ -n $baseline_tree ]]; then
    git -C "$root" worktree remove --force "$baseline_tree" || return
  fi
  rm -rf -- "$work"
}
trap restore_payload EXIT

export WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS=1
export NOLI_BENCHMARK_BUNDLE_SHA256
NOLI_BENCHMARK_BUNDLE_SHA256=$(bun -e 'const p=await Bun.file("dist/benchmarks/provenance.json").json();process.stdout.write(p.sha256)')
export NOLI_BENCHMARK_BUNDLE_PATH="$root/dist/benchmarks/$NOLI_BENCHMARK_BUNDLE_SHA256.models.json"
baseline_target="$root/target"
baseline_config=(--config "{\"version\":\"$old_version\"}")
if [[ $baseline != same-source ]]; then
  git worktree add --detach "$work/baseline" "refs/tags/$baseline"
  baseline_tree="$work/baseline"
  baseline_target="$work/target"
  baseline_config=()
  old_version=${baseline#v}
fi
(
  cd "${baseline_tree:-$root}/app"
  if [[ -n $baseline_tree ]]; then bun install --frozen-lockfile; fi
  export CARGO_TARGET_DIR="$baseline_target"
  bun run tauri build --bundles appimage --ci --features qualification \
    --config /usr/share/noli-webkit-runtime/tauri-appimage.conf.json \
    --config /usr/share/noli-webkit-runtime/tauri-notices.conf.json \
    "${baseline_config[@]}"
)
old_name="Noli_${old_version}_${arch}.AppImage"
mv -- "$baseline_target/release/bundle/appimage/$old_name" "$work/$old_name"
cd "$root/app"
bun scripts/qualify-desktop-update.ts --old "$work/$old_name" --new "$work/$name" \
  --version "$version" --target "$target" --report "$root/update-qualification.json"
