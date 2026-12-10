#!/usr/bin/env bash
set -euo pipefail

arch=$1
target=$2
root=$PWD
version=${GITHUB_REF_NAME#v}
old_version=0.0.0
case "$target" in
  linux-*-appimage)
    feature=NOLI_UPDATE_QUALIFICATION_API
    bundle_dir="$root/target/release/bundle/appimage"
    name="Noli_${version}_${arch}.AppImage"
    images=("$bundle_dir"/*.AppImage)
    if [[ ${#images[@]} != 1 || ${images[0]} != "$bundle_dir/$name" || ! -f "$bundle_dir/$name" ]]; then
      echo "Expected one AppImage named $name" >&2
      exit 1
    fi
    ;;
  darwin-aarch64-app|darwin-x86_64-app)
    feature=Package::MacApp
    bundle_dir="$root/target/release/bundle/macos"
    name="Noli_${version}_${arch}.app.tar.gz"
    ;;
  windows-x86_64-nsis)
    feature=Package::Nsis
    root=$(pwd -W) # Use a native path for Tauri, Node, and the PowerShell child.
    bundle_dir="$root/target/release/bundle/nsis"
    name="Noli_${version}_x64-setup.exe"
    ;;
  *) echo "Unknown desktop update target: $target" >&2; exit 1 ;;
esac
test -f "$bundle_dir/$name"
if [[ $version == "$old_version" ]]; then
  echo "The stable release must be newer than the qualification baseline $old_version" >&2
  exit 1
fi

baseline=same-source
stable_tag='^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$'
# Git sorts the stable tags by version. Compare each numeric component without
# dpkg, GNU sort, or integer overflow; stable tags have no leading zeros.
older() {
  local IFS=. i
  local -a left right
  read -ra left <<< "$1"
  read -ra right <<< "$2"
  for i in 0 1 2; do
    if (( ${#left[i]} != ${#right[i]} )); then
      (( ${#left[i]} < ${#right[i]} )); return
    fi
    if [[ ${left[i]} != "${right[i]}" ]]; then
      [[ ${left[i]} < ${right[i]} ]]; return
    fi
  done
  return 1
}
if ! [[ v$version =~ $stable_tag ]]; then
  echo "Invalid stable release version: $version" >&2
  exit 1
fi
tags=$(git tag --list --sort=-version:refname 'v*')
while IFS= read -r tag; do
  [[ $tag =~ $stable_tag ]] || continue
  older "${tag#v}" "$version" || continue
  if git grep -qF "$feature" "refs/tags/$tag" -- app/src-tauri/src/desktop_update/; then
    baseline=$tag
  else
    status=$?
    if (( status != 1 )); then exit "$status"; fi
  fi
  # Do not skip over an older stable release that lacked the updater.
  break
done <<< "$tags"
echo "Desktop update qualification baseline: $baseline"

if [[ $target != linux-*-appimage ]]; then
  work=$(mktemp -d "$root/.qualify-update.XXXXXXXX")
  baseline_tree=
  # Reuse the build cache, but keep the complete production bundle directory
  # outside the bundler's output. The macOS DMG is in a separate directory.
  mv -- "$bundle_dir" "$work/production"
  restore_native_payload() {
    rm -rf -- "$bundle_dir" || return
    mv -- "$work/production" "$bundle_dir" || return
    if [[ -n $baseline_tree ]]; then
      git -C "$root" worktree remove --force "$baseline_tree" || return
    fi
    rm -rf -- "$work"
  }
  # An EXIT trap's own status is ignored; fail the step if the production
  # payload could not be put back, keeping any earlier failure status.
  trap 'status=$?; restore_native_payload || { echo "Could not restore the production payload" >&2; (( status )) || status=1; }; exit $status' EXIT

  export NOLI_BENCHMARK_BUNDLE_SHA256
  NOLI_BENCHMARK_BUNDLE_SHA256=$(bun -e 'const p=await Bun.file("dist/benchmarks/provenance.json").json();process.stdout.write(p.sha256)')
  export NOLI_BENCHMARK_BUNDLE_PATH="$root/dist/benchmarks/$NOLI_BENCHMARK_BUNDLE_SHA256.models.json"
  platform_config=(--config "{\"version\":\"$old_version\"}")
  if [[ $baseline != same-source ]]; then
    git worktree add --detach "$work/baseline" "refs/tags/$baseline"
    baseline_tree="$work/baseline"
    old_version=${baseline#v}
    platform_config=()
  fi
  case "$target" in
    darwin-*)
      bundles=app
      baseline_path="$bundle_dir/Noli.app"
      if [[ $target == darwin-x86_64-app ]]; then
        platform_config+=(--config src-tauri/tauri.macos-x86_64.conf.json)
      fi
      # Only the production bundle needs the release Developer ID.
      export APPLE_SIGNING_IDENTITY=-
      ulimit -Sn 4096
      ;;
    windows-*)
      bundles=nsis
      baseline_path="$bundle_dir/Noli_${old_version}_x64-setup.exe"
      platform_config+=(--config '{"bundle":{"windows":{"webviewInstallMode":{"type":"skip"}}}}')
      export MSYS2_ARG_CONV_EXCL='*'
      ;;
  esac
  (
    cd "${baseline_tree:-$root}/app"
    if [[ -n $baseline_tree ]]; then bun install --frozen-lockfile; fi
    export CARGO_TARGET_DIR="$root/target"
    # macOS ships Bash 3.2, where nounset also applies to empty arrays.
    bun run tauri build --bundles "$bundles" --ci --features qualification ${platform_config[@]+"${platform_config[@]}"}
  )
  cd "$root/app"
  bun scripts/qualify-native-desktop-update.ts --old "$baseline_path" --new "$work/production/$name" \
    --version "$version" --target "$target" --report "$root/update-qualification.json"
  exit
fi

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
