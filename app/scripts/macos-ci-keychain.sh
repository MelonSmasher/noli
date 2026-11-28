#!/bin/sh
# CI only. `create` imports the protected APPLE_CERTIFICATE (base64 .p12) into a
# per-job keychain and puts it first in the user's keychain search list, so
# prepare-server can sign the bundled noli-server/noli-mesh and Tauri can sign
# the app with the same identity. `delete` (an always-run final Actions step)
# removes it and restores the remaining search list unchanged.
# The arm64 runner runs as a real user: never drop or rewrite their keychains.
set -eu
keychain="$HOME/Library/Keychains/noli-ci-${GITHUB_RUN_ID:?}-${GITHUB_RUN_ATTEMPT:?}.keychain-db"

# The user search list, one unquoted path per line.
search_list() {
  security list-keychains -d user | sed -e 's/^[[:space:]]*"//' -e 's/"[[:space:]]*$//'
}
# Sets the user search list from stdin, one path per line; paths may contain spaces.
set_search_list() {
  set --
  while IFS= read -r path; do
    if [ -n "$path" ]; then set -- "$@" "$path"; fi
  done
  security list-keychains -d user -s "$@"
}
without_job_keychain() {
  search_list | { grep -vxF "$keychain" || true; }
}

case "${1:-}" in
  create)
    test -n "${APPLE_CERTIFICATE:-}" && test -n "${APPLE_CERTIFICATE_PASSWORD:-}"
    password=$(/usr/bin/openssl rand -hex 24)
    certificate=$(mktemp)
    trap 'rm -f "$certificate"' EXIT
    printf '%s' "$APPLE_CERTIFICATE" | /usr/bin/openssl base64 -d -A > "$certificate"
    security create-keychain -p "$password" "$keychain"
    # Never lock on sleep (-l): the password exists only in this script, so a
    # locked keychain turns every later codesign into a GUI password prompt.
    security set-keychain-settings -ut 21600 "$keychain"
    security unlock-keychain -p "$password" "$keychain"
    # The temporary file has no .p12 extension to infer the format from.
    security import "$certificate" -f pkcs12 -k "$keychain" -P "$APPLE_CERTIFICATE_PASSWORD" -T /usr/bin/codesign >/dev/null
    security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$password" "$keychain" >/dev/null
    { printf '%s\n' "$keychain"; without_job_keychain; } | set_search_list
    security find-identity -v -p codesigning "$keychain"
    ;;
  delete)
    if [ -e "$keychain" ]; then
      without_job_keychain | set_search_list
      security delete-keychain "$keychain"
    fi
    ;;
  *)
    printf '%s\n' "Usage: macos-ci-keychain.sh create|delete" >&2
    exit 64
    ;;
esac
