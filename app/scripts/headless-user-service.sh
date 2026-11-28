#!/bin/sh
set -eu
if [ "$(id -u)" -eq 0 ]; then
  printf '%s\n' 'Run this as your normal user, without sudo.' >&2
  exit 1
fi
if [ "$#" -ne 1 ]; then
  printf '%s\n' 'Usage: setup-user-service.sh --user|--system' >&2
  exit 1
fi
case "$1" in
  --system) executable=/usr/bin/noli-server; installed_executable=$executable ;;
  --user) executable='%h/.local/bin/noli-server'; installed_executable="$HOME/.local/bin/noli-server" ;;
  *) printf '%s\n' 'Usage: setup-user-service.sh --user|--system' >&2; exit 1 ;;
esac
if [ ! -x "$installed_executable" ]; then
  printf 'Noli executable is not installed: %s\n' "$installed_executable" >&2
  exit 1
fi
if ! command -v systemctl >/dev/null 2>&1; then
  printf '%s\n' 'A systemd user session is required to set up the service.' >&2
  exit 1
fi
unit_dir="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
unit="$unit_dir/noli-server.service"
marker='# Managed by Noli setup-user-service.sh'
if [ -L "$unit" ]; then
  printf 'Refusing to replace unrelated symlink %s\n' "$unit" >&2
  exit 1
elif [ -e "$unit" ]; then
  first_line=
  if [ ! -f "$unit" ] || ! IFS= read -r first_line < "$unit" || [ "$first_line" != "$marker" ]; then
    printf 'Refusing to replace unmanaged unit %s\n' "$unit" >&2
    exit 1
  fi
fi
mkdir -p "$unit_dir"
temporary=$(mktemp "$unit_dir/.noli-server.service.XXXXXX")
trap 'rm -f -- "$temporary"' 0
trap 'exit 1' HUP INT TERM
# Deliberately use %h rather than embedding a home path in systemd syntax.
cat > "$temporary" <<EOF
$marker
[Unit]
Description=Noli headless agent server
After=network.target

[Service]
Type=simple
WorkingDirectory=%h
ExecStart="$executable" serve
Environment="PATH=%h/.local/bin:%h/.local/share/mise/shims:%h/.bun/bin:/usr/local/bin:/usr/bin:/bin"
Restart=on-failure
RestartSec=5

[Install]
WantedBy=default.target
EOF
chmod 644 "$temporary"
mv -f -- "$temporary" "$unit"
systemctl --user daemon-reload
systemctl --user enable noli-server.service
# Restart also activates an inactive service and makes upgrades use the new binary.
systemctl --user restart noli-server.service
printf '%s\n' 'Noli user service enabled. Inspect it with: systemctl --user status noli-server' 'To run without a login session, ask your administrator about loginctl enable-linger.'
