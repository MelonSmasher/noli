#!/usr/bin/env python3
"""Audit the AppImage runtime and every extracted ELF without executing any of them."""

import argparse
import mmap
import os
from pathlib import Path
import pwd
import re
import shutil
import stat
import struct
import subprocess
import sys
import tempfile

GLIBC_FLOOR = (2, 35)
# Original Ubuntu 22.04 packages, not the build compiler's advertised version:
# https://archive.ubuntu.com/ubuntu/dists/jammy/main/binary-amd64/Packages.xz
# libstdc++6_12-20220319-1ubuntu1_amd64.deb SHA256:
# 035cfe195ddf3a091abbc0c323285772ccbdbb2fb75279e44a0915748b4e5726
# libgcc-s1_12-20220319-1ubuntu1_amd64.deb SHA256:
# c9a93721431be07557c810d7e1b24c3b3c51f398334ded104362a68a415b9e61
# Matching arm64 packages, SHA256 measured from these exact release bytes:
# https://ports.ubuntu.com/ubuntu-ports/pool/main/g/gcc-12/libstdc++6_12-20220319-1ubuntu1_arm64.deb
# d9903f1cf4e3c0a74e0bd2f7c65e673c104833cfaaab370d3f2114ffd06728f3
# https://ports.ubuntu.com/ubuntu-ports/pool/main/g/gcc-12/libgcc-s1_12-20220319-1ubuntu1_arm64.deb
# b6e9a39b0ef3302053734e3a5e52ef12151566bb42d625feab7a502b3071c13b
# Compiler ABI definitions are architecture-specific (not the host's ABI).
JAMMY_CXX_VERSIONS = (
    {"GLIBCXX_3.4"} | {f"GLIBCXX_3.4.{i}" for i in range(1, 31)}
    | {"CXXABI_1.3", "CXXABI_FLOAT128", "CXXABI_TM_1"}
    | {f"CXXABI_1.3.{i}" for i in range(1, 14)}
    | {"GCC_3.0", "GCC_3.3", "GCC_3.3.1", "GCC_3.4", "GCC_3.4.2",
       "GCC_3.4.4", "GCC_4.0.0", "GCC_4.2.0", "GCC_4.3.0", "GCC_4.7.0",
       "GCC_4.8.0", "GCC_7.0.0", "GCC_12.0.0"}
)
JAMMY_ARM64_CXX_VERSIONS = (
    JAMMY_CXX_VERSIONS - {"CXXABI_FLOAT128", "GCC_4.8.0", "GCC_12.0.0"}
    | {"GCC_4.5.0", "GCC_11.0"}
)


def command(args, **kwargs):
    result = subprocess.run(args, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                            text=True, env={**os.environ, "LC_ALL": "C"}, **kwargs)
    if result.returncode:
        raise ValueError(f"{args[0]} failed ({result.returncode}): {result.stderr.strip()}")
    return result.stdout


def required_versions(path):
    output = command(["readelf", "--version-info", "--wide", str(path)])
    needed = False
    versions = set()
    for line in output.splitlines():
        if line.startswith("Version needs section"):
            needed = True
        elif line.startswith("Version "):
            needed = False
        if needed:
            versions.update(re.findall(r"\bName:\s+(\S+)", line))
    # A readelf implementation/localization change must not silently skip needs.
    if "(VERNEED)" in output and not needed and not versions:
        raise ValueError(f"Unrecognized version-needs output for {path}")
    return versions


def audit(paths):
    count = 0
    greatest = (0,)
    failures = []
    for path in paths:
        with path.open("rb") as stream:
            header = stream.read(20)
        if header[:4] != b"\x7fELF":
            continue
        if len(header) != 20 or header[5] not in (1, 2):
            raise ValueError(f"Invalid ELF header: {path}")
        machine = int.from_bytes(header[18:20], "little" if header[5] == 1 else "big")
        if machine == 62:  # EM_X86_64
            compiler_versions = JAMMY_CXX_VERSIONS
        elif machine == 183:  # EM_AARCH64
            compiler_versions = JAMMY_ARM64_CXX_VERSIONS
        else:
            raise ValueError(f"Unsupported ELF machine {machine}: {path}")
        count += 1
        for name in sorted(required_versions(path)):
            if name.startswith("GLIBC_"):
                suffix = name.removeprefix("GLIBC_")
                if not re.fullmatch(r"\d+(?:\.\d+)+", suffix):
                    failures.append(f"{path}: unsupported glibc requirement {name}")
                    continue
                version = tuple(map(int, suffix.split(".")))
                greatest = max(greatest, version)
                if version > GLIBC_FLOOR:
                    failures.append(f"{path}: {name} exceeds GLIBC_2.35")
            elif name.startswith(("GLIBCXX_", "CXXABI_", "GCC_")) and name not in compiler_versions:
                failures.append(f"{path}: {name} is absent from original Ubuntu 22.04 compiler runtimes")
    if failures:
        raise ValueError("\n".join(failures))
    if not count:
        raise ValueError("No ELF payloads found; refusing a vacuous floor check")
    maximum = ".".join(map(str, greatest)) if greatest != (0,) else "none"
    print(f"ELF_FLOOR_OK count={count} max_GLIBC={maximum} floor=2.35 compiler_ABI=jammy")


def payload_files(root):
    # Do not follow directory symlinks; audit their in-tree targets once instead.
    root = root.resolve()
    for directory, dirs, files in os.walk(root, followlinks=False):
        for name in dirs + files:
            path = Path(directory) / name
            mode = path.lstat().st_mode
            if stat.S_ISLNK(mode):
                try:
                    target = path.resolve(strict=True)
                except (OSError, RuntimeError) as error:
                    raise ValueError(f"Broken or cyclic payload symlink: {path}") from error
                if not target.is_relative_to(root):
                    raise ValueError(f"Payload symlink escapes extraction root: {path}")
            elif stat.S_ISREG(mode):
                yield path
            elif not stat.S_ISDIR(mode):
                raise ValueError(f"Special file in payload: {path}")


def squashfs_offset(image):
    # Type-2 AppImages consist of an ELF runtime followed by SquashFS. Inspect
    # bytes, never --appimage-offset/--appimage-extract (both execute the image).
    with image.open("rb") as stream, mmap.mmap(stream.fileno(), 0, access=mmap.ACCESS_READ) as data:
        if data[:4] != b"\x7fELF" or data[8:11] != b"AI\x02":
            raise ValueError("Expected a type-2 ELF AppImage")
        if data[4] != 2 or data[5] != 1:
            raise ValueError("Expected a 64-bit little-endian Linux AppImage")
        phoff, shoff = struct.unpack_from("<QQ", data, 32)
        ehsize, phsize, phnum, shsize, shnum = struct.unpack_from("<HHHHH", data, 52)
        if phsize < 56 or (shnum and shsize < 64):
            raise ValueError("Invalid AppImage ELF header")
        end = max(ehsize, phoff + phsize * phnum, shoff + shsize * shnum)
        if end > len(data):
            raise ValueError("AppImage ELF tables exceed file size")
        for index in range(phnum):
            offset, size = struct.unpack_from("<Q16xQ", data, phoff + index * phsize + 8)
            end = max(end, offset + size)
        for index in range(shnum):
            base = shoff + index * shsize
            section_type = struct.unpack_from("<I", data, base + 4)[0]
            if section_type != 8:  # SHT_NOBITS occupies no file bytes.
                offset, size = struct.unpack_from("<QQ", data, base + 24)
                end = max(end, offset + size)
        position = data.find(b"hsqs", end)
        while position != -1:
            if position + 96 <= len(data):
                inodes, _, block_size = struct.unpack_from("<III", data, position + 4)
                compression, block_log = struct.unpack_from("<HH", data, position + 20)
                major, minor = struct.unpack_from("<HH", data, position + 28)
                used = struct.unpack_from("<Q", data, position + 40)[0]
                if (inodes and major == 4 and minor == 0 and 1 <= compression <= 6
                        and 12 <= block_log <= 20 and block_size == 1 << block_log
                        and 96 <= used <= len(data) - position):
                    return position
            position = data.find(b"hsqs", position + 4)
    raise ValueError("No valid appended SquashFS superblock found")


def audit_image(image):
    image = image.resolve(strict=True)
    offset = squashfs_offset(image)
    with tempfile.TemporaryDirectory(prefix="noli-elf-floor-") as temporary:
        destination = Path(temporary) / "payload"
        options = {}
        source = image
        # unsquashfs is the hardened archive reader; never give it root rights,
        # device-node creation or xattrs when CI invokes this script as root.
        if os.geteuid() == 0:
            account = pwd.getpwnam("nobody")
            os.chown(temporary, account.pw_uid, account.pw_gid)
            os.chmod(temporary, 0o700)
            # Pass an already-open fd: image ancestors may not be world-readable.
            options.update(user=account.pw_uid, group=account.pw_gid, extra_groups=[])
            if not image.stat().st_mode & stat.S_IROTH:
                # Reopening an inherited /proc fd still checks inode access.
                # Copy only this private-file case, never chmod the user's image.
                source = Path(temporary) / "source.AppImage"
                shutil.copyfile(image, source)
                source.chmod(0o644)
        with source.open("rb") as stream:
            fd_path = f"/proc/self/fd/{stream.fileno()}"
            command(["unsquashfs", "-no-xattrs", "-no-progress", "-processors", "1",
                     "-d", str(destination), "-o", str(offset), fd_path],
                    pass_fds=(stream.fileno(),), **options)
        audit([image, *payload_files(destination)])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("payload", type=Path, help="actual .AppImage (not a source/build version)")
    parser.add_argument("--directory", action="store_true", help="audit a staged SDK tree instead")
    args = parser.parse_args()
    for tool in (["readelf"] if args.directory else ["readelf", "unsquashfs"]):
        if not shutil.which(tool):
            parser.error(f"{tool} is required (Ubuntu packages: binutils squashfs-tools)")
    try:
        if args.directory:
            if not args.payload.is_dir():
                raise ValueError("Staged SDK directory does not exist")
            audit(payload_files(args.payload))
        else:
            audit_image(args.payload)
    except (OSError, ValueError, struct.error) as error:
        print(f"ELF_FLOOR_FAILED: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
