#!/usr/bin/env bash
# Runs every workspace package's test script once, sequentially; one log per package.
source "$(dirname "$0")/env.sh"
cd "$1" || exit 2
# Tests must not see the user's own git setup (global hooks, signing, aliases): CI runners have none.
export GIT_CONFIG_NOSYSTEM=1
export GIT_CONFIG_GLOBAL="$HOME/.cache/noli-t3-prototype/promotion/gitconfig"
mkdir -p "$(dirname "$GIT_CONFIG_GLOBAL")"
printf '[user]\n\tname = Noli Promotion\n\temail = promotion@noli.invalid\n' > "$GIT_CONFIG_GLOBAL"
# Test databases fsync constantly; on tmpfs a suite takes minutes instead of hours.
export TMPDIR="/dev/shm/noli-tests-$$"
mkdir -p "$TMPDIR"
trap 'rm -rf "$TMPDIR"' EXIT
OUT="$HOME/.cache/noli-t3-prototype/promotion/$(git rev-parse --short HEAD)"
mkdir -p "$OUT"
# Chrome aborts every in-flight request, loopback included, whenever any host interface changes
# address (ERR_NETWORK_CHANGED); this host's containers add and remove veths several times a second.
# Packages that drive Chromium test in their own network namespace: loopback only, same uid, no caps.
own_netns() {
  unshare --user --map-current-user --net --keep-caps -- sh -c 'ip link set lo up && exec setpriv --inh-caps=-all --ambient-caps=-all --bounding-set=-all -- "$@"' sh "$@"
}
skipped=$(node .noli-prototype/checks/unqualified-suites.mjs)
for pkg in $(node -e 'const fs=require("fs");const y=fs.readFileSync("pnpm-workspace.yaml","utf8");const globs=[...y.split(/^packages:/m)[1].split("\n\n")[0].matchAll(/- (\S+)/g)].map(m=>m[1]);const out=[];for(const g of globs){if(g.endsWith("/*")){const d=g.slice(0,-2);for(const e of fs.readdirSync(d)){if(fs.existsSync(d+"/"+e+"/package.json"))out.push(d+"/"+e)}}else if(fs.existsSync(g+"/package.json"))out.push(g)};console.log(out.join("\n"))'); do
  grep -q '"test"' "$pkg/package.json" || continue
  if grep -qx "$pkg" <<< "$skipped"; then
    echo "$pkg skipped: unqualified driver" | tee -a "$OUT/summary.txt"
    continue
  fi
  name=$(echo "$pkg" | tr '/' '_')
  start=$(date +%s)
  isolate=()
  grep -qs 'playwright(' "$pkg/vite.config.ts" && isolate=(own_netns)
  (cd "$pkg" && "${isolate[@]}" timeout 3600 pnpm run test > "$OUT/$name.log" 2>&1)
  code=$?
  # A browser test file that still fails under the suite's own parallelism (one Chromium, many
  # iframes) is rerun once, alone; one that fails again keeps the package red. Every rerun file is
  # listed in summary.txt, so a flake stays visible.
  if [ "$code" -ne 0 ]; then
    failed=$(sed -E 's/\x1b\[[0-9;]*m//g' "$OUT/$name.log" | grep -oE '^ FAIL +\|browser[^|]*\| +[^ >]+\.browser\.test\.tsx?' | awk '{print $NF}' | sort -u)
    other=$(sed -E 's/\x1b\[[0-9;]*m//g' "$OUT/$name.log" | grep -E '^ FAIL ' | grep -vc '|browser')
    if [ -n "$failed" ] && [ "$other" -eq 0 ]; then
      code=0
      for file in $failed; do
        (cd "$pkg" && "${isolate[@]}" timeout 600 pnpm exec vp test run --project browser "$file" >> "$OUT/$name.rerun.log" 2>&1) || code=1
      done
      echo "$pkg browser files rerun alone ($([ "$code" -eq 0 ] && echo "all passed" || echo "some failed again")): $(echo $failed | tr '\n' ' ')" | tee -a "$OUT/summary.txt"
    fi
  fi
  echo "$pkg exit=$code $(( $(date +%s) - start ))s $(grep -E "Tests? +[0-9]+ (failed|passed)|Test Files" "$OUT/$name.log" | tail -2 | tr '\n' ' ')" | tee -a "$OUT/summary.txt"
done
echo DONE >> "$OUT/summary.txt"
