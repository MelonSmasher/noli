# Shared by build-ios.sh, build-android.sh and package-archives.sh. Source it.

crate="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
repo="$(cd "$crate/../.." && pwd)"
out_root="${NOLI_CLIENT_MOBILE_OUT:-$repo/dist/client-mobile}"
target_dir="${CARGO_TARGET_DIR:-$repo/target}"
# rustup's proxies, so rust-toolchain.toml selects the pinned toolchain even
# where another cargo (Homebrew) comes first on PATH.
export PATH="$HOME/.cargo/bin:$PATH"

# The Mesh Core symbols the facade calls: exactly the `extern "C"` block of
# src/mesh.rs (it declares nothing else).
mesh_imports() {
  grep -oE 'fn noli_mesh_[a-z_]+\(' "$crate/src/mesh.rs" | sed 's/^fn //; s/($//' | LC_ALL=C sort -u
}

# The UniFFI symbols the generated bindings call, from the generated C header.
binding_symbols() {
  grep -oE '\b(uniffi|ffi)_noli_client_mobile_[A-Za-z0-9_]+\b' "$crate/bindings/swift/NoliClientMobileFFI.h" | LC_ALL=C sort -u
}

# `<sha256>  <path>` per file. macOS's own sha256sum prints BSD-style lines,
# so only GNU coreutils' is used; otherwise shasum.
# linked_crates <target>: every crate compiled into the library for <target>,
# as `name vX.Y.Z[ (path)]|license|repository` (workspace crates carry their
# path). Normal edges only, without proc-macros: build scripts and macros
# run on the build host and ship nothing. This is the same per-package
# feature resolution as the build (`-p noli-client-mobile`).
linked_crates() {
  (cd "$repo" && cargo tree --locked -p noli-client-mobile --target "$1" -e normal,no-proc-macro --prefix none \
    --format '{p}|{l}|{r}') | sed 's/ (\*)$//' | LC_ALL=C sort -u
}

sha256() {
  if sha256sum --version 2>/dev/null | grep -q GNU; then sha256sum "$@"; else shasum -a 256 "$@"; fi
}

sha1() {
  if sha1sum --version 2>/dev/null | grep -q GNU; then sha1sum "$@"; else shasum -a 1 "$@"; fi
}

# check_symbols <defined symbols> <undefined symbols> <label>: the library
# defines every symbol the bindings call and no Mesh Core symbol (the core
# ships separately, linked once per app), and imports exactly the Mesh Core
# symbols src/mesh.rs declares. Leading underscores (Mach-O) are ignored.
check_symbols() {
  local defined undefined label missing core imports expected
  defined="$(sed 's/^_//' "$1" | LC_ALL=C sort -u)"
  undefined="$(sed 's/^_//' "$2" | LC_ALL=C sort -u)"
  label="$3"
  missing="$(LC_ALL=C comm -23 <(binding_symbols) <(printf '%s\n' "$defined"))"
  if [ -n "$missing" ]; then
    echo "$label: missing symbols the bindings call:" >&2; sed 's/^/  /' <<<"$missing" >&2; return 1
  fi
  core="$(grep '^noli_mesh_' <<<"$defined" || true)"
  if [ -n "$core" ]; then
    echo "$label: defines Mesh Core symbols (the core must not be bundled):" >&2; sed 's/^/  /' <<<"$core" >&2; return 1
  fi
  imports="$(grep '^noli_mesh_' <<<"$undefined" || true)"
  expected="$(mesh_imports)"
  if [ "$imports" != "$expected" ]; then
    echo "$label: imports Mesh Core symbols [$(tr '\n' ' ' <<<"$imports")], expected [$(tr '\n' ' ' <<<"$expected")]" >&2
    return 1
  fi
  echo "ok: $label defines all $(binding_symbols | wc -l | tr -d ' ') binding symbols and imports exactly: $(tr '\n' ' ' <<<"$expected")"
}

# zip_dir <dir> <zip>: a reproducible archive of <dir>'s contents (sorted
# entries, no extra attributes, timestamps set to the source commit) and a
# <zip>.contents file listing the SHA-256 of every archived file (and
# <zip>.sha1 their SHA-1, which SPDX 2.3 file entries require).
zip_dir() {
  local dir="$1" zip="$2" stamp
  stamp="$(cd "$repo" && TZ=UTC git log -1 --format=%cd --date=format-local:%Y%m%d%H%M.%S)"
  rm -f "$zip"
  (export TZ=UTC && cd "$dir" && find . -exec touch -h -t "$stamp" {} + \
    && find . -type f | sed 's|^\./||' | LC_ALL=C sort > "$zip.list" \
    && zip -X -q -D "$zip" -@ < "$zip.list" \
    && while read -r file; do sha256 "$file"; done < "$zip.list" | sed 's|  | |' > "$zip.contents" \
    && while read -r file; do sha1 "$file"; done < "$zip.list" | sed 's|  | |' > "$zip.sha1" \
    && rm "$zip.list")
}

# build_info <file> <platform> <extra json fields>: the toolchain that built
# this platform's artifacts.
build_info() {
  local file="$1" platform="$2" extra="$3"
  local rustc cargo uniffi
  rustc="$(cd "$repo" && rustc -vV | sed 's/\\/\\\\/g; s/"/\\"/g' | awk '{printf "%s\\n", $0}')"
  cargo="$(cd "$repo" && cargo -V)"
  uniffi="$(awk '/^name = "uniffi"$/ { getline; gsub(/"/, "", $3); print $3; exit }' "$repo/Cargo.lock")"
  cat > "$file" <<EOF
{
  "platform": "$platform",
  "commit": "$(cd "$repo" && git rev-parse HEAD)",
  "rustc": "$rustc",
  "cargo": "$cargo",
  "uniffi": "$uniffi",
  "profile": "mobile-release",
  "mobile_c_abi": $(tr -d '\n' < "$crate/MOBILE_C_ABI"),
  $extra
}
EOF
}
