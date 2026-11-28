#!/usr/bin/env bash
# Package upstream notices separately: changing notices never recompiles WebKit.
set -euo pipefail
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
bash "$here/../build-webkit-runtime.sh" --verify-only
source "$here/sources.env"
cache=${NOLI_WEBKIT_RUNTIME_CACHE_DIR:-/var/cache/noli-webkit-runtime}
mkdir -p -- "$cache/sources"
work=$(mktemp -d /tmp/noli-webkit-notices.XXXXXXXX)
trap 'rm -rf -- "$work"' EXIT
fetch() {
    local name=$1 url=$2 checksum=$3
    local archive=$cache/sources/$name-$checksum.tar
    if [[ ! -f $archive ]]; then
        curl --fail --location --silent --show-error --retry 2 \
            --proto '=https' --proto-redir '=https' "$url" -o "$work/source.tar"
        printf '%s  %s\n' "$checksum" "$work/source.tar" | sha256sum --check --strict -
        mv -- "$work/source.tar" "$archive"
    fi
    printf '%s  %s\n' "$checksum" "$archive" | sha256sum --check --strict -
    python3 - "$archive" "$work/notices/$name" <<'PY'
import pathlib, re, sys, tarfile
root = pathlib.Path(sys.argv[2])
count = 0
with tarfile.open(sys.argv[1]) as archive:
    for member in archive:
        relative = pathlib.PurePosixPath(member.name)
        if (not member.isfile() or len(relative.parts) < 2
                or not re.match(r'^(LICENSE|LICENCE|COPYING|COPYRIGHT|NOTICE|PATENTS)([._-].*)?$', relative.name, re.I)):
            continue
        if relative.is_absolute() or '..' in relative.parts or member.size > 2 * 1024 * 1024:
            raise ValueError('Unsafe or oversized upstream notice: ' + member.name)
        target = root.joinpath(*relative.parts[1:])
        target.parent.mkdir(parents=True, exist_ok=True)
        source = archive.extractfile(member)
        if source is None:
            raise ValueError('Missing upstream notice bytes: ' + member.name)
        target.write_bytes(source.read())
        count += 1
if not count:
    raise ValueError('No upstream license notices found')
print(f'UPSTREAM_NOTICES {root.name} files={count}')
PY
}
fetch webkitgtk "$WEBKIT_URL" "$WEBKIT_SHA256"
fetch jpegxl "$JPEGXL_URL" "$JPEGXL_SHA256"
fetch highway "$HIGHWAY_URL" "$HIGHWAY_SHA256"
cp -- "$here/sources.env" "$here/gbm-shm-fallback.patch" "$work/notices/"
mkdir -p /usr/share/doc/noli-webkit-runtime
cp -a "$work/notices/." /usr/share/doc/noli-webkit-runtime/
python3 - <<'PY'
import json, pathlib
path = pathlib.Path('/usr/share/noli-webkit-runtime/tauri-notices.conf.json')
path.write_text(json.dumps({'bundle': {'linux': {'appimage': {'files': {
    '/usr/share/doc/noli-webkit-runtime': '/usr/share/doc/noli-webkit-runtime'
}}}}}, indent=2) + '\n')
PY
printf 'NOLI_WEBKIT_NOTICES_READY\n'
