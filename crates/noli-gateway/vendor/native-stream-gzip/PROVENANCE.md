# Native streaming gzip

This private safe Rust crate replaces only the gateway's stock-zlib streaming fallback. Compact libdeflate, prepared blocks, padding, policy, levels, resends, admission and worker ownership remain owned by their existing gateway implementations. The crate contains Noli-owned ABI glue, not recovered proprietary implementation.

## Public sources and license

- zlib-ng **2.3.3**, commit [`12731092979c6d07f42da27da673a9f6c7b13586`](https://github.com/zlib-ng/zlib-ng/tree/12731092979c6d07f42da27da673a9f6c7b13586), bundled in `../zlib-ng` under its retained `LICENSE.md` (zlib license).
- [Archive](https://codeload.github.com/zlib-ng/zlib-ng/tar.gz/12731092979c6d07f42da27da673a9f6c7b13586) SHA256: `a0d2a5d122c84b56a793a1553a9c3327fb2eb7469bf7a86b79e3c7be5d92e8d6`.
- [Public Bun dependency recipe](https://github.com/oven-sh/bun/blob/38afee6c84fcf48c0edb2466aa4b27d287a59c30/scripts/build/deps/zlib.ts) pins this commit, enables zlib-compatible ABI and the quick/medium strategies, and lists only the [clang-cl ARM64 header/probe patch](https://github.com/oven-sh/bun/blob/38afee6c84fcf48c0edb2466aa4b27d287a59c30/patches/zlib/clang-cl-arm64.patch). That patch is applied to the bundled source; SHA256 `983be313d1a875ef9f328f9ae6cf5d8fae4e77337b400a947fd95fd4ccba5162`. It does not alter Linux compression algorithms.

The pinned supplied Linux ELF's embedded dependency table independently contains this exact commit. Static REA establishes its request parameters, streaming loop and quick/medium/slow strategy table. That evidence is kept outside this repository; public recipe contents alone are not proof of shipped behavior. No claim about unseen platform binaries or absence of all possible proprietary patches is made.

## Build and isolation

`cmake = 0.1.58` builds only bundled source, statically, with runtime CPU dispatch and portable compiler feature probes. No host zlib discovery, source download, native-CPU-only compilation, test executable or provider access occurs. Quick/medium strategies remain enabled; IBM hardware DEFLATE is disabled to avoid another output algorithm. The public ARM64 portability patch is retained. Linux, macOS and Windows use the upstream CMake target/toolchain machinery; cross-target compile and runtime qualification are the parent integration gate, not established by source inspection.

On Windows hosts the CMake tree and install prefix live in `nsg\<FNV-1a of OUT_DIR>` under the nearest Cargo `CACHEDIR.TAG` directory (the target directory or its per-target subdirectory) instead of OUT_DIR: MSBuild rejects paths of 260 characters or more, and CMake's try-compile projects nest 114 characters below a cross-target OUT_DIR that is already 140 on CI. Archives and `DEP_*` metadata point there; sources and compiler flags are unchanged. Other hosts keep OUT_DIR.

`ZLIB_SYMBOL_PREFIX=noli_stream_z_` isolates the public ABI; `private-symbols.h` also namespaces internal dispatch kernels, allocation helpers and tables. The three adapter functions are `noli_stream_gzip_*`. The gateway does not relax `unsafe_code=forbid`. Parent qualification must inspect actual archive global symbols; source mappings are not a linked-artifact guarantee.

The build publishes `DEP_NOLI_NATIVE_STREAM_GZIP_ARCHIVE`, `DEP_NOLI_NATIVE_STREAM_GZIP_SHIM_ARCHIVE` and `DEP_NOLI_NATIVE_STREAM_GZIP_CMAKE_CACHE` for the gateway's transport provenance record. Retain both static archive digests, the cache/compiler/target records, Cargo.lock and this source notice with release evidence.

## Runtime contract

Each encoder owns one opaque C stream and one output vector. Input is borrowed, immutable and never copied. Method 8, windowBits 31, memLevel 8, strategy 0 and caller level 1–9 are passed to `deflateInit2`. The gateway resolves omitted/invalid public levels to 6 before construction. Linux uses the native default gzip-header branch. Other build platforms configure the selected Linux wire profile (OS=3, time=0, no optional fields) using `deflateSetHeader` before compression; this is not a compressed-byte patch and requires platform qualification.

Every step passes all remaining input up to `u32::MAX`; flush is `Z_FINISH` when the remaining length fits, otherwise `Z_NO_FLUSH`. Output begins at 65536 bytes and doubles only when full. The logical capacity is explicit, so allocator over-allocation cannot change the offered output length. Only `Z_OK` with progress or complete `Z_STREAM_END` succeeds. A failed stream cannot be resumed; partial output is never published. Drop always frees the native stream, including cancellation and allocation failure. C clears borrowed input/output pointers after each call. The safe Rust wrapper publishes only the initialized output prefix, checks arithmetic and uses fallible vector reservation.

Cancellation is checked around actual native calls. A native call is **not interruptible** and can process an entire admitted highly compressible body. The async caller can return at its existing cancellation/deadline while the blocking worker retains its lane, memory reservation and buffers until native return. There is no detached replacement worker, new retry or new cache. Existing worker tests now place their second-output-step barrier on the real native encoder rather than a fake write sink.

The local output-allocation cap is `2 * (input_length + floor(input_length / 8) + 256) + 65536`, covering default-strategy expansion and geometric growth within the gateway's existing conservative reservation. No worst-case vector is allocated up front. Native state allocation is bounded by fixed window/memory parameters. SIMD dispatch and the extra bundled library have build-size/CPU tradeoffs; no performance, cache-hit, backend acceptance or cost savings are claimed.

**Qualification remains open:** neither this crate nor gateway changes were built or executed by the authoring leaf. The parent must rebuild the actual production probe, run the original default/levels1–9 matrix, cancellation/compact-failure recovery tests, and platform/symbol checks. Semantic gzip roundtrip is not entity-byte parity.
