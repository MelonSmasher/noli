#!/usr/bin/env bash
# Fails if a desktop-only crate or feature enters noli-client-mobile's
# dependency graph for any mobile target (noli#24).
#
#   check-graph.sh                      check the mobile graph
#   check-graph.sh --negative-control   also prove the check fails when
#                                       noli-client's `desktop` feature is
#                                       switched back on for the facade
#   check-graph.sh -- <cargo args>      check with extra `cargo tree` args
#
# Only normal and build edges count: dev-dependencies (the in-process test
# server) never link into the mobile library.
set -euo pipefail

cd "$(dirname "$0")/../../.."

TARGETS=(aarch64-apple-ios aarch64-apple-ios-sim aarch64-linux-android x86_64-linux-android)
# Crates of the desktop modules (mesh helper client, process/SSH/Flatpak/
# AppImage system calls, the desktop OS layer) and of the desktop app and server.
CRATES='noli-mesh|noli-platform|nix|tauri[a-z0-9_-]*|noli-app|noli-server|noli-host|noli-core|noli-forge|noli-gateway|noli-diagnostics|noli-sqlite'
# Features that only desktop modules need.
FEATURES='noli-client feature "(desktop|default|test-support)"|tokio feature "(process|fs|signal)"|hyper feature "server"'

check() {
  local failed=0 target tree
  for target in "${TARGETS[@]}"; do
    tree="$(cargo tree --locked -p noli-client-mobile --target "$target" -e normal,build,features --prefix none "$@")"
    if offenders="$(grep -E "^(${CRATES}) v|^(${FEATURES})" <<<"$tree" | sort -u)" && [ -n "$offenders" ]; then
      echo "mobile graph for $target contains desktop-only dependencies:" >&2
      sed 's/^/  /' <<<"$offenders" >&2
      failed=1
    else
      echo "ok: $target ($(grep -cE ' v[0-9]' <<<"$tree") crate edges, none desktop-only)"
    fi
  done
  return "$failed"
}

case "${1:-}" in
  --negative-control)
    if check --features noli-client/desktop >/dev/null 2>&1; then
      echo "negative control failed: enabling noli-client/desktop passed the check" >&2
      exit 1
    fi
    echo "ok: negative control (noli-client/desktop) is rejected"
    check
    ;;
  --)
    shift
    check "$@"
    ;;
  "")
    check
    ;;
  *)
    echo "usage: $0 [--negative-control | -- <cargo tree args>]" >&2
    exit 2
    ;;
esac
