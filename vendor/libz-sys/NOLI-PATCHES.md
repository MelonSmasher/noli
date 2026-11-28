# Noli pinned stock-zlib build policy

Base: `libz-sys` **1.1.30**, archive `https://static.crates.io/crates/libz-sys/libz-sys-1.1.30.crate`, SHA-256 `f710a23e6dbf193214fd46ca56a9d6864e550abe86202184532ae7275e46de19`. Its bundled `src/zlib/zlib.h` identifies stock **zlib 1.3.2**, February 17, 2026. The compression engine source is unmodified.

`build.rs` always compiles that bundled stock source into a static archive using the upstream `build_zlib` routine. It requires Cargo `static` and `stock-zlib`, rejects alternate zlib-ng features, and accepts `LIBZ_SYS_STATIC` only when absent or exactly `1`. It does not inspect vcpkg/pkg-config, probe or fall back to installed libraries, or select the Android/Haiku/OpenHarmony host library. Missing source fails; no acquisition occurs. Upstream alternate selection/build routines made unreachable by this cutover were removed from build.rs. Their source remains in the unmodified archive payload, but no selected build path calls it.

Compiler/SDK/target flags are release-toolchain inputs and must be pinned by the release environment. Bundling source is not a promise that arbitrary host compilers, SDKs or Cargo feature graphs yield byte-identical executables. The gateway's `anthropic-transport-build.json` records the SHA-256 of the actual static zlib archive, alongside selected crypto archive/toolchain identities; retain it with the exact source revision, Cargo.lock and target compiler/SDK/container identity. A missing or incompatible compiler is a build failure, not permission to use host zlib.

`LICENSE-MIT` and `LICENSE-APACHE` cover the binding. Stock zlib's own copyright, grant and disclaimer are the opening comment of `src/zlib/zlib.h` (lines 1–29). Exact binary-distribution copies live in `../wreq/distribution/`; retain these notice files in the headless archive, not merely the source checkout.

## Later integrated regression commands (not executed here)

After source review, in the coordinator's offline/loopback-only build environment:

```sh
cargo test --offline --locked -p noli-gateway --test anthropic_transport_parity -- --test-threads=1
```

The actual transport test definitions, not this command alone, determine compression-level/multibyte/padding coverage. The release provenance must identify stock zlib 1.3.2, a static native archive hash and this local source correction. Exercise the negative build contract with an exclusive fresh target directory and `LIBZ_SYS_STATIC=0`: the build must fail specifically with `LIBZ_SYS_STATIC may only be absent or 1`, rather than selecting a dynamic library. Use a distinct fresh target directory with a forbidden `BORING_BSSL_SOURCE_PATH`/library/include/assume-patched spelling: native crypto must fail at its explicit override rejection. These are integration jobs, not author-time runs.

Cargo feature unification applies this stock C-zlib backend to other `flate2` consumers too. Qualify those consumers in the integrated binary; no isolated-per-module backend or universal compression-byte parity is claimed. Run required GNU/musl/macOS/Windows native builds and their symbol/linkage gates before claiming those targets qualified.
