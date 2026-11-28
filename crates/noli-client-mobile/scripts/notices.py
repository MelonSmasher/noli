#!/usr/bin/env python3
"""Collects the redistribution notices of everything linked into one target's
library: notices.py <target> <crates-list> <out-dir>.

<crates-list> is the target's `cargo tree -e normal,no-proc-macro` list that
build-*.sh writes (`name vX.Y.Z[ (path)]|license|repository`). For each crate
the licence, copyright, notice and authors files at the top of its package
(`cargo metadata` manifest directory) are copied to
<out-dir>/<name>@<version>/. Workspace crates get the repository LICENSE.
A crate that ships none uses its reviewed entry in notices/overrides.json; a
linked crate with neither fails. The Rust standard library, also linked, gets
the toolchain's COPYRIGHT-library.html (with a plain-text rendering) as
rust-std@<release>/.

<out-dir>/crates.json records, per crate, its licence expression, repository,
whether it is a workspace crate, the notice files (with SHA-256) and, for an
override, the reason. Stdlib only; no network.
"""

import hashlib
import html
import json
import os
import re
import subprocess
import sys
from pathlib import Path

NOTICE = re.compile(r"^(licen[cs]e|copying|copyright|notice|authors)([._-].*)?$", re.I)
LINE = re.compile(r"^(\S+) v(\S+)( \((.+)\))?\|(.*)\|(.*)$")
CRATE = Path(__file__).resolve().parent.parent
REPO = CRATE.parent.parent


class NoticeError(Exception):
    pass


def text_of(data, origin):
    if not data.strip():
        raise NoticeError(f"{origin} is empty")
    try:
        data.decode("utf-8")
    except UnicodeDecodeError as error:
        raise NoticeError(f"{origin} is not UTF-8") from error
    return data


def package_dirs(target):
    """Manifest directory of every package, by (name, version)."""
    metadata = json.loads(subprocess.run(
        ["cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", target],
        cwd=REPO, check=True, capture_output=True).stdout)
    return {(p["name"], p["version"]): Path(p["manifest_path"]).parent for p in metadata["packages"]}


def rust_std():
    sysroot = Path(subprocess.run(["rustc", "--print", "sysroot"], check=True, capture_output=True, text=True).stdout.strip())
    release = re.search(r"^release: (\S+)$", subprocess.run(["rustc", "-vV"], check=True, capture_output=True, text=True).stdout, re.M)
    source = sysroot / "share/doc/rust/COPYRIGHT-library.html"
    if not release or not source.is_file():
        raise NoticeError(f"the toolchain has no {source}")
    data = text_of(source.read_bytes(), str(source))
    plain = re.sub(r"<(script|style)[^>]*>.*?</\1>", "", data.decode("utf-8"), flags=re.S | re.I)
    plain = html.unescape(re.sub(r"<[^>]+>", "", plain))
    plain = "\n".join(line.rstrip() for line in plain.splitlines())
    plain = re.sub(r"\n{3,}", "\n\n", plain).strip() + "\n"
    return release.group(1), {"COPYRIGHT-library.html": data, "COPYRIGHT-library.txt": plain.encode("utf-8")}


def collect(target, crates_list, out):
    overrides = json.loads((CRATE / "notices/overrides.json").read_text())["crates"]
    dirs = package_dirs(target)
    out.mkdir(parents=True, exist_ok=True)
    crates = {}
    used_overrides = set()

    def write(key, files, entry):
        directory = out / key
        directory.mkdir(parents=True, exist_ok=True)
        entry["files"] = []
        for name, data in sorted(files.items()):
            (directory / name).write_bytes(data)
            entry["files"].append({"path": f"{key}/{name}", "sha256": hashlib.sha256(data).hexdigest()})
        crates[key] = entry

    for line in Path(crates_list).read_text().splitlines():
        if not line:
            continue
        match = LINE.match(line)
        if not match:
            raise NoticeError(f"unrecognised crate line: {line}")
        name, version, _, path, license_expression, repository = match.groups()
        key = f"{name}@{version}"
        if key in crates:
            continue
        if not license_expression:
            raise NoticeError(f"{key} declares no licence")
        entry = {"name": name, "version": version, "license": license_expression,
                 "repository": repository or None, "workspace": path is not None}
        files = {}
        if path is not None:
            files["LICENSE"] = text_of((REPO / "LICENSE").read_bytes(), "the repository LICENSE")
        else:
            root = dirs.get((name, version))
            if root is None:
                raise NoticeError(f"cargo metadata has no package {key}")
            for source in sorted(root.iterdir()):
                if not NOTICE.fullmatch(source.name) or not source.is_file():
                    continue
                if not source.resolve().is_relative_to(root.resolve()):
                    raise NoticeError(f"{key}: {source.name} points outside the package")
                files[source.name] = text_of(source.read_bytes(), f"{key}/{source.name}")
            if not files:
                override = overrides.get(key)
                if override is None:
                    raise NoticeError(f"{key} ({license_expression}) ships no licence file and has no reviewed entry in notices/overrides.json")
                for file in override["files"]:
                    files[file] = text_of((CRATE / "notices" / file).read_bytes(), f"notices/{file}")
                files["SOURCE.txt"] = (override["source"] + "\n").encode("utf-8")
                entry["override"] = override["reason"]
                used_overrides.add(key)
        write(key, files, entry)

    release, files = rust_std()
    write(f"rust-std@{release}", files, {
        "name": "rust-std", "version": release, "license": "Apache-2.0 OR MIT",
        "repository": "https://github.com/rust-lang/rust", "workspace": False,
        "note": "The Rust standard library (core, alloc, std and their dependencies) linked into the library; "
                "COPYRIGHT-library.html from the toolchain lists every component's licence and notices."})
    (out / "crates.json").write_text(json.dumps([crates[k] for k in sorted(crates)], indent=2) + "\n")
    stale = sorted(set(overrides) - used_overrides)
    return len(crates), stale


def main():
    if len(sys.argv) != 4:
        print(__doc__, file=sys.stderr)
        return 2
    try:
        count, stale = collect(sys.argv[1], sys.argv[2], Path(sys.argv[3]))
    except NoticeError as error:
        print(f"notices: {error}", file=sys.stderr)
        return 1
    note = f"; overrides not needed for this target: {', '.join(stale)}" if stale else ""
    print(f"ok: {sys.argv[1]} notices for {count} components{note}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
