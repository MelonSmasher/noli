#!/bin/sh
set -eu
if [ "$(id -u)" -eq 0 ]; then
  printf '%s\n' 'Run this as your normal user, without sudo.' >&2
  exit 1
fi
source_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
install_dir="$HOME/.local/lib/noli-server"
link="$HOME/.local/bin/noli-server"
# Allow only the symlink created by this installer, including on upgrades.
# Test -L as well as -e so a broken unrelated symlink is never replaced.
if [ -L "$link" ]; then
  if [ "$(readlink -- "$link")" != "$install_dir/noli-server" ]; then
    printf 'Refusing to replace unrelated symlink %s\n' "$link" >&2
    exit 1
  fi
elif [ -e "$link" ]; then
  printf 'Refusing to replace unrelated path %s\n' "$link" >&2
  exit 1
fi
mkdir -p "$install_dir/resources" "$HOME/.local/bin"
# install replaces binaries rather than truncating a running executable.
install -m 755 "$source_dir/noli-server" "$source_dir/noli-mesh" "$source_dir/setup-user-service.sh" "$install_dir/"
install -m 644 "$source_dir/LICENSE" "$source_dir/README.txt" "$install_dir/"
# Merge contents, not the directory itself: repeat installs must not nest resources.
# Do not remove the destination tree, which may contain unrelated user files.
cp -RP "$source_dir/resources/." "$install_dir/resources/"
if [ ! -L "$link" ]; then
  ln -s "$install_dir/noli-server" "$link"
fi
"$install_dir/setup-user-service.sh" --user
