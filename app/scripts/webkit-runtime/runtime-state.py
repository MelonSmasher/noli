#!/usr/bin/env python3
"""Content/provenance checks for the disposable Jammy SDK's complete staged /usr."""

import argparse
import ctypes
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import platform
import stat
import subprocess
import sys
import tarfile

HERE = Path(__file__).resolve().parent
STATE = Path("usr/share/noli-webkit-runtime")
VERSION = "2.52.6"
MULTIARCH = {"x86_64": "x86_64-linux-gnu", "aarch64": "aarch64-linux-gnu"}[platform.machine()]


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest() if hasattr(hashlib, "file_digest") else streaming_digest(stream)


def streaming_digest(stream):
    result = hashlib.sha256()
    for block in iter(lambda: stream.read(1024 * 1024), b""):
        result.update(block)
    return result.hexdigest()


def definition():
    result = hashlib.sha256()
    paths = [HERE.parent / "build-webkit-runtime.sh", *sorted(HERE.glob("*.py")), *sorted(HERE.glob("*.env")), *sorted(HERE.glob("*.patch"))]
    for path in paths:
        result.update(path.name.encode() + b"\0" + path.read_bytes() + b"\0")
    return result.hexdigest()


def packages():
    output = subprocess.check_output(
        ["dpkg-query", "-W", "-f=${binary:Package}\t${Version}\t${db:Status-Status}\n"], text=True
    )
    return dict(sorted((name, version) for name, version, status in
                       (line.split("\t") for line in output.splitlines()) if status == "installed"))


def provenance():
    return {"format": 1, "engine": VERSION, "definition": definition(),
            "machine": platform.machine(), "glibc": os.confstr("CS_GNU_LIBC_VERSION"),
            "os_release": Path("/etc/os-release").read_text(), "packages": packages()}


def key():
    return hashlib.sha256(json.dumps(provenance(), sort_keys=True).encode()).hexdigest()


def inventory(root):
    result = {}
    for directory, dirs, files in os.walk(root, followlinks=False):
        for name in sorted(dirs + files):
            path = Path(directory) / name
            relative = path.relative_to(root).as_posix()
            if relative in {str(STATE / "provenance.json"), str(STATE / "manifest.json")}:
                continue
            mode = path.lstat().st_mode
            if stat.S_ISDIR(mode):
                continue
            entry = {"mode": stat.S_IMODE(mode)}
            if stat.S_ISLNK(mode):
                target = os.readlink(path)
                if Path(target).is_absolute() or not path.resolve().is_relative_to(root.resolve()):
                    raise ValueError(f"Nonlocal SDK symlink: {relative} -> {target}")
                entry["link"] = target
            elif stat.S_ISREG(mode):
                entry["sha256"] = digest(path)
            else:
                raise ValueError(f"Special file in SDK: {relative}")
            result[relative] = entry
    return dict(sorted(result.items()))


def record(root):
    state = root / STATE
    state.mkdir(parents=True, exist_ok=True)
    (state / "provenance.json").write_text(json.dumps(provenance(), sort_keys=True, indent=2) + "\n")
    (state / "manifest.json").write_text(json.dumps(inventory(root), sort_keys=True, indent=2) + "\n")


def verify(root, installed=False):
    state = root / STATE
    saved = json.loads((state / "provenance.json").read_text())
    current = provenance()
    for field in ("format", "engine", "definition", "machine", "glibc", "os_release"):
        if saved.get(field) != current[field]:
            raise ValueError(f"SDK provenance mismatch: {field}")
    # Additional later CI packages (e.g. Chrome) are harmless, but upgrading or
    # removing any build dependency invalidates the cached/installed SDK.
    for name, version in saved["packages"].items():
        if current["packages"].get(name) != version:
            raise ValueError(f"SDK package provenance mismatch: {name} expected {version}")
    manifest = json.loads((state / "manifest.json").read_text())
    if not manifest:
        raise ValueError("Empty SDK manifest")
    if not installed and inventory(root) != manifest:
        raise ValueError("Staged SDK content differs from its complete manifest")
    for relative, expected in manifest.items():
        posix = PurePosixPath(relative)
        if posix.is_absolute() or ".." in posix.parts or posix.parts[0] != "usr":
            raise ValueError(f"Unsafe manifest path: {relative}")
        path = root / relative
        if stat.S_IMODE(path.lstat().st_mode) != expected["mode"]:
            raise ValueError(f"SDK mode mismatch: {relative}")
        if "link" in expected:
            if not path.is_symlink() or os.readlink(path) != expected["link"]:
                raise ValueError(f"SDK symlink mismatch: {relative}")
        elif path.is_symlink() or digest(path) != expected["sha256"]:
            raise ValueError(f"SDK content mismatch: {relative}")
    if installed:
        verify_engine()
        print(f"NOLI_WEBKIT_RUNTIME_READY {VERSION}")


def verify_engine():
    # Load actual installed libraries by absolute path and call their exported
    # runtime functions. A .pc version or completion marker cannot satisfy this.
    directory = Path("/usr/lib") / MULTIARCH
    for filename, prefix in [("libjavascriptcoregtk-4.1.so.0", "jsc"),
                             ("libwebkit2gtk-4.1.so.0", "webkit")]:
        library = ctypes.CDLL(str(directory / filename), mode=ctypes.RTLD_GLOBAL)
        actual = []
        for component in ("major", "minor", "micro"):
            function = getattr(library, f"{prefix}_get_{component}_version")
            function.argtypes = []
            function.restype = ctypes.c_uint
            actual.append(str(function()))
        if ".".join(actual) != VERSION:
            raise ValueError(f"Installed {filename} reports {'.'.join(actual)}, expected {VERSION}")
    for name in ("WebKitWebProcess", "WebKitNetworkProcess", "WebKitGPUProcess"):
        path = Path("/usr/lib") / MULTIARCH / "webkit2gtk-4.1" / name
        if not path.is_file() or not os.access(path, os.X_OK):
            raise ValueError(f"Missing installed engine helper: {path}")
    for package in ("webkit2gtk-4.1", "javascriptcoregtk-4.1"):
        actual = subprocess.check_output(["pkg-config", "--modversion", package], text=True).strip()
        if actual != VERSION:
            raise ValueError(f"SDK development metadata mismatch: {package} reports {actual}")


def extract(archive, root):
    # Caches are data, not commands. Validate every member before creating any;
    # do not permit tar hardlinks, devices, absolute paths or symlink traversal.
    with tarfile.open(archive, "r:gz") as source:
        members = source.getmembers()
        names = set()
        links = set()
        for member in members:
            path = PurePosixPath(member.name)
            if (path.is_absolute() or ".." in path.parts or not path.parts
                    or path.parts[0] != "usr" or member.name in names):
                raise ValueError(f"Unsafe/duplicate cache member: {member.name}")
            names.add(member.name)
            if member.issym():
                target = PurePosixPath(member.linkname)
                if target.is_absolute():
                    raise ValueError(f"Absolute cache symlink: {member.name}")
                resolved = (root / member.name).parent.joinpath(member.linkname).resolve()
                if not resolved.is_relative_to(root.resolve()):
                    raise ValueError(f"Escaping cache symlink: {member.name}")
                links.add(path)
            elif not (member.isfile() or member.isdir()):
                raise ValueError(f"Unsupported cache member: {member.name}")
        for member in members:
            if any(parent in links for parent in PurePosixPath(member.name).parents):
                raise ValueError(f"Cache member descends through symlink: {member.name}")
        for member in members:
            member.uid = member.gid = 0
            member.uname = member.gname = "root"
            member.mode &= 0o777  # No privileged mode bits from a cache.
            source.extract(member, root)


def bundle_config(root):
    helpers = f"/usr/lib/{MULTIARCH}/webkit2gtk-4.1"
    files = {helpers: helpers}
    # Tauri's built-in helper list omits WebKitGPUProcess. Include the complete
    # standard helper directory, preserving upstream's enabled GPU process.
    # Tauri 2's map is package destination -> absolute filesystem source; merge
    # this overlay with --config, leaving the production platform config intact.
    state = root / STATE
    state.mkdir(parents=True, exist_ok=True)
    (state / "tauri-appimage.conf.json").write_text(json.dumps(
        {"bundle": {"linux": {"appimage": {"files": files}}}}, indent=2) + "\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("key", "record", "verify", "verify-installed", "extract", "bundle-config"))
    parser.add_argument("root", nargs="?", type=Path, default=Path("/"))
    parser.add_argument("--archive", type=Path)
    args = parser.parse_args()
    try:
        if args.action == "key":
            print(key())
        elif args.action == "record":
            record(args.root)
        elif args.action == "extract":
            if args.archive is None:
                parser.error("extract requires --archive")
            extract(args.archive, args.root)
        elif args.action == "bundle-config":
            bundle_config(args.root)
        else:
            verify(args.root, args.action == "verify-installed")
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError, tarfile.TarError) as error:
        print(f"WEBKIT_SDK_FAILED: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
