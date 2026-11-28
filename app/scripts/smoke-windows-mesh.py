"""Windows smoke for the bundled Mesh Core helper (noli#303); standard library only.

  python app/scripts/smoke-windows-mesh.py DIRECTORY

DIRECTORY holds noli-server and the verified noli-mesh helper as a build ships
them: the desktop staging tree (noli-server-windows-x86_64.exe beside
noli-mesh-windows-x86_64.exe) or an extracted headless package (noli-server.exe
beside noli-mesh.exe). With scratch state the smoke starts `noli-server serve`,
which supervises the helper; asks for `mesh status` through Noli's own client
(noli_mesh::MeshClient over the helper's control pipe); requires that pipe to be
owned by and grant only the current user; then stops the server and requires the
helper to be gone with its key file removed. Noli's client refusing a pipe that
another account owns is tested by noli-platform's
`ipc::tests::a_pipe_owned_by_another_sid_is_refused`, in the same CI job.

The server and helper refuse an elevated token. Hosted CI runs this entire
smoke as a disposable real standard user via windows-mesh-smoke.ps1, so the
server, helper and pipe client all use that user's SID. Restricted copies of
an administrator token cannot reliably initialize the Go helper on Windows.
"""

import ctypes
from ctypes import wintypes
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time

GENERIC_READ, GENERIC_WRITE = 0x80000000, 0x40000000
FILE_SHARE_ALL, OPEN_EXISTING = 0x7, 3
SECURITY_SQOS_PRESENT, SECURITY_IDENTIFICATION = 0x00100000, 1 << 16
SE_KERNEL_OBJECT, OWNER_SECURITY_INFORMATION, DACL_SECURITY_INFORMATION = 6, 0x1, 0x4
TOKEN_QUERY, TOKEN_USER, TOKEN_ELEVATION = 0x8, 1, 20
INHERIT_ONLY_ACE, ACCESS_ALLOWED_ACE_TYPE = 0x8, 0
CREATE_NO_WINDOW = 0x08000000
INVALID_HANDLE_VALUE = wintypes.HANDLE(-1).value

kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
advapi32 = ctypes.WinDLL("advapi32", use_last_error=True)


class ACL(ctypes.Structure):
    _fields_ = [("AclRevision", wintypes.BYTE), ("Sbz1", wintypes.BYTE), ("AclSize", wintypes.WORD),
                ("AceCount", wintypes.WORD), ("Sbz2", wintypes.WORD)]


class ACEHeader(ctypes.Structure):
    _fields_ = [("AceType", wintypes.BYTE), ("AceFlags", wintypes.BYTE), ("AceSize", wintypes.WORD)]


kernel32.CreateFileW.restype = wintypes.HANDLE
kernel32.CreateFileW.argtypes = [wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD, ctypes.c_void_p,
                                 wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE]
kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
kernel32.LocalFree.argtypes = [ctypes.c_void_p]
kernel32.GetCurrentProcess.restype = wintypes.HANDLE
advapi32.OpenProcessToken.argtypes = [wintypes.HANDLE, wintypes.DWORD, ctypes.POINTER(wintypes.HANDLE)]
advapi32.GetTokenInformation.argtypes = [wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD,
                                         ctypes.POINTER(wintypes.DWORD)]
advapi32.ConvertSidToStringSidW.argtypes = [ctypes.c_void_p, ctypes.POINTER(wintypes.LPWSTR)]
advapi32.GetSecurityInfo.restype = wintypes.DWORD
advapi32.GetSecurityInfo.argtypes = [wintypes.HANDLE, ctypes.c_int, wintypes.DWORD] + [ctypes.POINTER(ctypes.c_void_p)] * 5
advapi32.GetAce.argtypes = [ctypes.c_void_p, wintypes.DWORD, ctypes.POINTER(ctypes.c_void_p)]


class SmokeError(Exception):
    pass


def check(ok):
    if not ok:
        raise ctypes.WinError(ctypes.get_last_error())


def sid_string(sid):
    text = wintypes.LPWSTR()
    check(advapi32.ConvertSidToStringSidW(sid, ctypes.byref(text)))
    try:
        return text.value
    finally:
        kernel32.LocalFree(text)


def process_token(access=TOKEN_QUERY):
    token = wintypes.HANDLE()
    check(advapi32.OpenProcessToken(kernel32.GetCurrentProcess(), access, ctypes.byref(token)))
    return token


def token_dword(token, kind):
    value, size = wintypes.DWORD(), wintypes.DWORD()
    check(advapi32.GetTokenInformation(token, kind, ctypes.byref(value), ctypes.sizeof(value), ctypes.byref(size)))
    return value.value


def current_user_sid():
    token = process_token()
    try:
        size = wintypes.DWORD()
        advapi32.GetTokenInformation(token, TOKEN_USER, None, 0, ctypes.byref(size))
        buffer = ctypes.create_string_buffer(size.value)
        check(advapi32.GetTokenInformation(token, TOKEN_USER, buffer, size, ctypes.byref(size)))
        return sid_string(ctypes.cast(buffer, ctypes.POINTER(ctypes.c_void_p))[0])
    finally:
        kernel32.CloseHandle(token)


class Server:
    """`noli-server serve`, with the real standard user's unchanged token."""

    def __init__(self, argv):
        token = process_token()
        try:
            if token_dword(token, TOKEN_ELEVATION):
                raise SmokeError("run the entire smoke as a standard user via windows-mesh-smoke.ps1")
        finally:
            kernel32.CloseHandle(token)
        self.how = "this standard user's token"
        self._popen = subprocess.Popen(argv, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                       stderr=subprocess.DEVNULL, creationflags=CREATE_NO_WINDOW)

    def running(self):
        return self._popen.poll() is None

    def kill(self):
        if self.running():
            self._popen.kill()
        self._popen.wait(timeout=30)


def pipe_security(name):
    """(owner SID, SIDs the DACL lets in, or None for a NULL DACL) of pipe name,
    opened identification-only so its server can't impersonate this process."""
    handle = kernel32.CreateFileW(name, GENERIC_READ | GENERIC_WRITE, FILE_SHARE_ALL, None, OPEN_EXISTING,
                                  SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION, None)
    if handle == INVALID_HANDLE_VALUE:
        raise ctypes.WinError(ctypes.get_last_error())
    owner, dacl, descriptor = ctypes.c_void_p(), ctypes.c_void_p(), ctypes.c_void_p()
    try:
        status = advapi32.GetSecurityInfo(handle, SE_KERNEL_OBJECT, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                                          ctypes.byref(owner), None, ctypes.byref(dacl), None, ctypes.byref(descriptor))
        if status:
            raise ctypes.WinError(status)
        if not dacl.value:
            return sid_string(owner), None
        allowed = []
        for index in range(ACL.from_address(dacl.value).AceCount):
            ace = ctypes.c_void_p()
            check(advapi32.GetAce(dacl, index, ctypes.byref(ace)))
            header = ACEHeader.from_address(ace.value)
            if header.AceFlags & INHERIT_ONLY_ACE:
                continue
            # ACCESS_ALLOWED_ACE: header (4 bytes), mask (4 bytes), then the SID.
            allowed.append(sid_string(ace.value + 8) if header.AceType == ACCESS_ALLOWED_ACE_TYPE else "other")
        return sid_string(owner), allowed
    finally:
        kernel32.LocalFree(descriptor)
        kernel32.CloseHandle(handle)


def run(argv, env, timeout=15):
    return subprocess.run(argv, env=env, capture_output=True, text=True, timeout=timeout,
                          creationflags=CREATE_NO_WINDOW)


def helper_processes(helper):
    """IDs of running processes whose image is this helper."""
    listed = run(["tasklist", "/FO", "CSV", "/NH", "/FI", "IMAGENAME eq " + helper.name], None).stdout
    return [line for line in listed.splitlines() if line.startswith('"' + helper.name + '"')]


def main():
    if len(sys.argv) != 2:
        raise SmokeError("Usage: smoke-windows-mesh.py DIRECTORY")
    directory = Path(sys.argv[1]).resolve()
    layouts = [("noli-server-windows-x86_64.exe", "noli-mesh-windows-x86_64.exe", "desktop staging"),
               ("noli-server.exe", "noli-mesh.exe", "headless package")]
    found = [(directory / s, directory / m, kind) for s, m, kind in layouts if (directory / s).is_file()]
    if len(found) != 1 or not found[0][1].is_file():
        raise SmokeError("expected exactly one server with its noli-mesh helper beside it in " + str(directory))
    server_exe, helper, kind = found[0]
    if not (directory / "resources/mesh-notices/LICENSE").is_file() or not (directory / "resources/mesh-notices/sbom.spdx.json").is_file():
        raise SmokeError("the helper's release LICENSE and SBOM are not staged beside it")
    version = run([str(helper), "--version"], None)
    if version.returncode != 0 or not re.fullmatch(r"noli-mesh \S+", version.stdout.strip()):
        raise SmokeError("the helper does not report its version")
    if helper_processes(helper):
        raise SmokeError("a " + helper.name + " is already running")
    user = current_user_sid()
    evidence = [kind, version.stdout.strip()]
    with tempfile.TemporaryDirectory(prefix="noli-mesh-smoke-") as scratch:
        env = dict(os.environ, NOLI_SERVER_DIR=str(Path(scratch) / "server"), NOLI_DATA_DIR=str(Path(scratch) / "data"))
        env.pop("NOLI_MESH_BINARY", None)
        os.environ.update(env)
        os.environ.pop("NOLI_MESH_BINARY", None)
        server = Server([str(server_exe), "serve", "--secret-store", "file"])
        evidence.append("server started with " + server.how)
        try:
            deadline, status = time.monotonic() + 90, None
            while time.monotonic() < deadline:
                if not server.running():
                    raise SmokeError("noli-server exited before its helper answered")
                probe = run([str(server_exe), "mesh", "status"], env)
                if probe.returncode == 0:
                    status = json.loads(probe.stdout)
                    break
                time.sleep(0.5)
            if status is None:
                raise SmokeError("mesh status never succeeded through the helper's control pipe")
            if status.get("enabled") is not False or status.get("state") != "disabled" \
                    or not re.fullmatch(r"[0-9a-f]{64}", str(status.get("instance_id"))):
                raise SmokeError("a fresh helper must be disabled with an instance identity")
            evidence.append("mesh status over the control pipe: state disabled, instance " + status["instance_id"][:12] + "...")
            key_file = Path(env["NOLI_SERVER_DIR"]) / "mesh.sock"
            key = key_file.read_text(encoding="ascii").strip()
            if not re.fullmatch(r"[0-9a-f]{32}", key):
                raise SmokeError("the control endpoint's key file holds no pipe key")
            name = "\\\\.\\pipe\\noli-" + hashlib.sha256(str(key_file).encode("utf-8")).hexdigest() + "-" + key
            owner, allowed = pipe_security(name)
            if owner != user or allowed != [user]:
                raise SmokeError("the control pipe is owned by %s and lets in %s, not only %s" % (owner, allowed, user))
            evidence.append("control pipe owned by and granting only " + user)
            # The client-side negative control (Noli's own client refusing a
            # control pipe that another account owns) is
            # noli-platform's `ipc::tests::a_pipe_owned_by_another_sid_is_refused`.
            # It drives the production `pipes::open_verified` and requires the
            # "served by another user" error, and it runs in this same
            # check:windows job (`cargo test -p noli-platform`). Comparing
            # owners here in Python would pass even if that client check
            # regressed, so this smoke doesn't claim it.
            stop = run([str(server_exe), "stop"], env, timeout=60)
            if stop.returncode != 0:
                raise SmokeError("noli-server stop failed: " + stop.stderr.strip()[:300])
            deadline = time.monotonic() + 30
            while (server.running() or helper_processes(helper) or key_file.exists()) and time.monotonic() < deadline:
                time.sleep(0.25)
            if server.running() or helper_processes(helper):
                raise SmokeError("the server or its helper outlived noli-server stop")
            if key_file.exists():
                raise SmokeError("the helper left its control key file behind")
            evidence.append("stop ended the server and the helper and removed the key file")
        finally:
            server.kill()
    print("Windows Mesh helper smoke passed: " + "; ".join(evidence))


if __name__ == "__main__":
    try:
        main()
    except (SmokeError, OSError, subprocess.SubprocessError, ValueError) as error:
        print("Windows Mesh helper smoke failed: " + str(error), file=sys.stderr)
        sys.exit(1)
