#!/bin/sh
# Installs this extracted Noli for the current user, without sudo:
#   ~/.local/lib/noli/<version>/   a copy of this folder
#   ~/.local/lib/noli/current      -> <version>, switched atomically
#   ~/.local/bin/noli              -> ../lib/noli/current/noli
# then registers the user service with `noli service install`.
# One previous version stays for rollback; older ones are removed.
# NOLI_INSTALL_SKIP_SERVICE=1 skips the service step.
set -eu

fail() {
  printf '%s\n' "$*" >&2
  exit 1
}

[ "$(id -u)" -ne 0 ] || fail 'Run this as your normal user, without sudo.'
[ -n "${HOME:-}" ] || fail 'HOME is not set.'

source_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd -P)
[ -x "$source_dir/noli" ] || fail "No noli executable in $source_dir."

# Running it also proves the executable works on this machine before anything changes.
reported=$("$source_dir/noli" --version) || fail "$source_dir/noli --version failed."
case $reported in
  "noli v"*) version=${reported#noli v} ;;
  *) fail "Unexpected version output: $reported" ;;
esac
case $version in
  '' | .* | *[!0-9A-Za-z.+-]*) fail "Unexpected version: $version" ;;
esac

lib_dir="$HOME/.local/lib/noli"
version_dir="$lib_dir/$version"
current="$lib_dir/current"
bin_dir="$HOME/.local/bin"
bin_link="$bin_dir/noli"
bin_target="../lib/noli/current/noli"

is_version_name() {
  case $1 in
    '' | .* | *[!0-9A-Za-z.+-]*) return 1 ;;
    *) return 0 ;;
  esac
}

# A version folder this installer wrote, never an unrelated folder that merely sits here.
is_installed_version() {
  is_version_name "$1" && [ ! -L "$lib_dir/$1" ] && [ -d "$lib_dir/$1" ] &&
    [ -f "$lib_dir/$1/noli" ] && [ -f "$lib_dir/$1/install.sh" ]
}

# Test -L as well as -e so a broken unrelated symlink is never replaced.
if [ -L "$bin_link" ]; then
  [ "$(readlink -- "$bin_link")" = "$bin_target" ] ||
    fail "Refusing to replace unrelated symlink $bin_link."
elif [ -e "$bin_link" ]; then
  fail "Refusing to replace unrelated path $bin_link."
fi

if [ -L "$lib_dir" ] || { [ -e "$lib_dir" ] && [ ! -d "$lib_dir" ]; }; then
  fail "Refusing to use $lib_dir: it is not a plain folder."
fi

previous=
if [ -L "$current" ]; then
  previous=$(readlink -- "$current")
  is_version_name "$previous" || fail "Refusing to replace unrelated symlink $current."
elif [ -e "$current" ]; then
  fail "Refusing to replace unrelated path $current."
fi

if [ -L "$version_dir" ] || { [ -e "$version_dir" ] && ! is_installed_version "$version"; }; then
  fail "Refusing to replace unrelated path $version_dir."
fi

mkdir -p "$lib_dir" "$bin_dir"

# Running the installed copy's own install.sh reinstalls in place without copying onto itself.
if [ "$source_dir" != "$(CDPATH='' cd -- "$lib_dir" && pwd -P)/$version" ]; then
  staging="$lib_dir/.install-$version.$$"
  rm -rf -- "$staging"
  trap 'rm -rf -- "$staging"' EXIT
  mkdir -- "$staging"
  cp -RP -- "$source_dir/." "$staging/"
  if [ -d "$version_dir" ]; then
    # A running service keeps executing the files it already opened.
    replaced="$lib_dir/.replaced-$version.$$"
    mv -- "$version_dir" "$replaced"
    mv -- "$staging" "$version_dir"
    rm -rf -- "$replaced"
  else
    mv -- "$staging" "$version_dir"
  fi
  trap - EXIT
fi

# rename(2) swaps the link in one step; plain `mv` would move into the folder it points at.
next_link="$lib_dir/.current.$$"
rm -f -- "$next_link"
ln -s -- "$version" "$next_link"
# GNU mv (Linux, or coreutils ahead of /bin on a Mac) takes -T; BSD mv (macOS) takes -h.
if mv --version >/dev/null 2>&1; then
  mv -fT -- "$next_link" "$current"
else
  mv -fh -- "$next_link" "$current"
fi

[ -L "$bin_link" ] || ln -s -- "$bin_target" "$bin_link"

if [ -n "$previous" ] && [ "$previous" != "$version" ]; then
  for entry in "$lib_dir"/*; do
    name=${entry##*/}
    if [ "$name" != "$version" ] && [ "$name" != "$previous" ] && is_installed_version "$name"; then
      rm -rf -- "$entry"
    fi
  done
fi

printf 'Installed Noli %s in %s.\n' "$version" "$version_dir"
case :${PATH:-}: in
  *":$bin_dir:"*) ;;
  *) printf 'Add %s to your PATH to run noli.\n' "$bin_dir" ;;
esac

if [ "${NOLI_INSTALL_SKIP_SERVICE:-}" = 1 ]; then
  printf '%s\n' 'Skipped the service (NOLI_INSTALL_SKIP_SERVICE=1). Run: noli service install'
else
  "$current/noli" service install
fi
