#!/usr/bin/env python3
"""Check actual linked archives, then link a deliberate unprefixed collision.
Run on the target host after its reviewed cargo build, not as a cross-run.
Pass the exact ssl/crypto archive paths from the btls-sys build output.
"""
import argparse
import os
from pathlib import Path
import subprocess
import sys

p = argparse.ArgumentParser()
p.add_argument("--ssl", type=Path, required=True)
p.add_argument("--crypto", type=Path, required=True)
p.add_argument("--out", type=Path, required=True)
p.add_argument("--nm", default="llvm-nm")
p.add_argument("--cxx", default="clang++")
p.add_argument("--link-arg", action="append", default=[])
a = p.parse_args()
a.out.mkdir(parents=True, exist_ok=False)
text = subprocess.check_output([a.nm, "--defined-only", "--extern-only", str(a.ssl), str(a.crypto)], text=True)
# Mach-O and 32-bit COFF may decorate C names with one leading underscore.
symbols = {line.split()[-1].removeprefix("_")
           for line in text.splitlines() if len(line.split()) >= 2}
for name in ["SSL_new", "SSL_free", "SSL_CTX_new", "SSL_CTX_free", "TLS_client_method", "OPENSSL_malloc"]:
    assert "btls_sys_" + name in symbols, f"missing prefixed {name}"
    assert name not in symbols, f"unisolated {name}"
source = a.out / "collision.cc"
source.write_text('''#include <cassert>
extern "C" {
struct ssl_ctx_st; struct ssl_st; struct ssl_method_st;
const ssl_method_st *btls_sys_TLS_client_method();
ssl_ctx_st *btls_sys_SSL_CTX_new(const ssl_method_st *);
ssl_st *btls_sys_SSL_new(ssl_ctx_st *);
void btls_sys_SSL_free(ssl_st *);
void btls_sys_SSL_CTX_free(ssl_ctx_st *);
// A second TLS implementation is allowed to own this unprefixed API.
void *SSL_new(void *) { return reinterpret_cast<void *>(0x1234); }
}
int main() {
  assert(SSL_new(nullptr) == reinterpret_cast<void *>(0x1234));
  auto *ctx = btls_sys_SSL_CTX_new(btls_sys_TLS_client_method()); assert(ctx);
  auto *ssl = btls_sys_SSL_new(ctx); assert(ssl);
  btls_sys_SSL_free(ssl); btls_sys_SSL_CTX_free(ctx);
}
''')
binary = a.out / ("collision.exe" if os.name == "nt" else "collision")
links = ["-ladvapi32", "-lws2_32"] if os.name == "nt" else (["-lpthread"] if sys.platform == "darwin" else ["-lpthread", "-ldl"])
subprocess.run([a.cxx, "-std=c++17", str(source), str(a.ssl), str(a.crypto), *links, *a.link_arg, "-o", str(binary)], check=True)
subprocess.run([str(binary)], check=True)
print("NOLI_PREFIX_LINKAGE_OK")
