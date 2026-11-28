#!/usr/bin/env python3
"""Exercise real scoped Mesh/Rust IPC from public, commit-pinned Mesh source, without enrollment."""
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import urllib.request

ROOT = Path(__file__).resolve().parents[2]


def main():
    lock = json.loads((ROOT / "mesh-core.lock.json").read_text())
    revision = lock["source_commit"]
    if len(revision) != 40 or any(c not in "0123456789abcdef" for c in revision):
        raise RuntimeError("invalid pinned Mesh revision")
    endpoint = f"https://codeload.github.com/MelonSmasher/noli-mesh-core/tar.gz/{revision}"
    with urllib.request.urlopen(endpoint, timeout=60) as response:
        data = response.read(64 * 1024 * 1024 + 1)
    if len(data) > 64 * 1024 * 1024:
        raise RuntimeError("pinned qualification source exceeds bound")
    with tempfile.TemporaryDirectory(prefix="noli-context-", dir="/tmp") as name:
        scratch = Path(name)
        scratch.chmod(0o700)
        core = scratch / "core"
        core.mkdir(mode=0o700)
        with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as source:
            members = source.getmembers()
            if len({m.name.split('/')[0] for m in members}) != 1:
                raise RuntimeError("unexpected source archive layout")
            for member in members:
                parts = member.name.rstrip('/').split('/')[1:]
                if not parts:
                    continue
                if member.name.startswith('/') or any(part in ('', '..', '.') for part in parts):
                    raise RuntimeError("unsafe source archive path")
                target = core.joinpath(*parts)
                if member.isdir():
                    target.mkdir(mode=0o700, parents=True, exist_ok=True)
                elif member.isfile():
                    target.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
                    with source.extractfile(member) as incoming, target.open('xb') as outgoing:
                        shutil.copyfileobj(incoming, outgoing)
                    target.chmod(0o700 if member.mode & 0o111 else 0o600)
                else:
                    raise RuntimeError("unsupported source archive member")
        helper = scratch / "mesh.test"
        subprocess.run(["go", "test", "-c", "./mesh", "-o", str(helper)], cwd=core, check=True)
        # Same package selection as the qualification's workspace tests, so
        # Cargo reuses their build instead of compiling another feature set.
        test = ["cargo", "test", "--locked", "--workspace", "--exclude", "noli-app", "--lib", "native_two_server_scoped_reference_smoke"]
        subprocess.run([*test, "--no-run"], cwd=ROOT, check=True)
        env = dict(os.environ, NOLI_CONTEXT_SMOKE_SOURCE_INGRESS=str(scratch / 's'), NOLI_CONTEXT_SMOKE_DEST_INGRESS=str(scratch / 'd'), NOLI_CONTEXT_SMOKE_READY=str(scratch / 'ready.json'), NOLI_CONTEXT_SMOKE_DONE=str(scratch / 'done'))
        fixture = subprocess.Popen([str(helper), "-test.run=^TestNativeContextTwoServerSmoke$", "-test.count=1", "-test.v"], cwd=core, env=env)
        try:
            subprocess.run([*test, "--", "--nocapture"], cwd=ROOT, env=env, check=True, timeout=150)
            if fixture.wait(timeout=30) != 0:
                raise RuntimeError("canonical Mesh fixture failed")
            if (scratch / 'done').read_bytes() != b"NATIVE_TWO_SERVER_SCOPED_REFERENCE_OK\n":
                raise RuntimeError("native completion evidence missing")
        finally:
            if fixture.poll() is None:
                fixture.terminate()
                try:
                    fixture.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    fixture.kill()
                    fixture.wait()
    print("PINNED_NATIVE_CONTEXT_SMOKE_OK")


if __name__ == "__main__":
    try:
        main()
    except Exception:
        raise SystemExit("Pinned native context smoke failed; details withheld")
