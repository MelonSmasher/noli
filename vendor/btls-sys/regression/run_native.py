#!/usr/bin/env python3
"""Offline native regressions. Run only after independent source review.

Requires Python 3, git, CMake, Ninja, clang/clang++, and the sanitizer runtimes.
Creates an exclusive output directory; never mutates vendored source or fetches.
"""
import argparse
import os
from pathlib import Path
import shutil
import subprocess
import sys

parser = argparse.ArgumentParser()
parser.add_argument("--out", type=Path, required=True)
parser.add_argument("--cc", default="clang")
parser.add_argument("--cxx", default="clang++")
args = parser.parse_args()
root = Path(__file__).resolve().parents[1]
out = args.out.resolve()
out.mkdir(parents=True, exist_ok=False)
env = dict(os.environ)
env.update(GOPROXY="off", GOSUMDB="off", GOTOOLCHAIN="local", GOENV="off", GOWORK="off",
           ASAN_OPTIONS="detect_leaks=1:halt_on_error=1", UBSAN_OPTIONS="halt_on_error=1:print_stacktrace=1",
           GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)

def run(*command, cwd=out):
    print("+", *map(str, command), flush=True)
    subprocess.run(list(map(str, command)), cwd=cwd, env=env, check=True)

flags = ["-fsanitize=address,undefined", "-fno-omit-frame-pointer", "-g", "-O1"]
# Linux PIE placement can overlap this toolchain's fixed ASan allocator range.
# Only these two regression executables use a fixed layout; native archive
# compilation and production build flags are unchanged.
executable_link_flags = ["-no-pie"] if sys.platform.startswith("linux") else []
run(args.cxx, "-std=c++17", *flags, *executable_link_flags,
    root / "regression/extension_order.cc", "-o", out / "extension_order")
run(out / "extension_order")
source = out / "boringssl"
shutil.copytree(root / "deps/boringssl", source)
run("git", "init", "--quiet", cwd=source)
for patch in ["boring-pq.patch", "boringssl.patch", "boringssl-loongarch.patch", "boringssl-windows.patch"]:
    run("git", "apply", "--whitespace=nowarn", root / "patches" / patch, cwd=source)
run("cmake", "-S", source, "-B", out / "build", "-G", "Ninja",
    "-DCMAKE_BUILD_TYPE=Debug", "-DBUILD_TESTING=OFF",
    f"-DCMAKE_C_COMPILER={args.cc}", f"-DCMAKE_CXX_COMPILER={args.cxx}",
    "-DCMAKE_C_FLAGS=" + " ".join(flags), "-DCMAKE_CXX_FLAGS=" + " ".join(flags))
run("cmake", "--build", out / "build", "--target", "ssl", "crypto", "--parallel", "2")
run(args.cxx, "-std=c++17", *flags, *executable_link_flags,
    "-I", source / "include", root / "regression/client_hello.cc",
    out / "build/libssl.a", out / "build/libcrypto.a", "-lpthread", "-ldl", "-o", out / "client_hello")
run(out / "client_hello")
print("NOLI_NATIVE_SANITIZERS_OK", flush=True)
