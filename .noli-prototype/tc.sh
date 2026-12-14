#!/usr/bin/env bash
# Usage: tc.sh <package dir> [max error lines]. Prints error census for one package.
ROOT=$(cd "$(dirname "$0")/.." && pwd)
source "$ROOT/.noli-prototype/env.sh"
name=$(echo "$1" | tr '/' '_')
log="$ROOT/.noli-prototype/tc/$name.log"
cd "$ROOT/$1" && pnpm exec effect-tsgo tsrs --noEmit > "$log" 2>&1
grep -E 'error TS' "$log" > "$log.errors"
echo "== $1: $(wc -l < "$log.errors") errors in $(sed -E 's/\([0-9]+,[0-9]+\).*//' "$log.errors" | sort -u | wc -l) files"
sed -E 's/\([0-9]+,[0-9]+\).*//' "$log.errors" | sort | uniq -c | sort -rn | head -${3:-30}
echo "-- first ${2:-0} errors"
head -${2:-0} "$log.errors" | cut -c1-300
