# Noli native dependency correction

This directory is the published `btls-sys` **0.5.6** source archive with narrow local corrections. It is not a replacement crypto implementation or a FIPS-qualified module.

## Immutable provenance and notices

- Archive: `https://static.crates.io/crates/btls-sys/btls-sys-0.5.6.crate`
- SHA-256: `9b1b8638a2e1c38a5ae4efa90ae57e643baec35a30d03fc5b399b893adc4954b`
- Published `.cargo_vcs_info.json`: btls revision `4edbf5d716ba014384569ac5c631cea83827abfc`.
- That revision's git tree identifies `btls-sys/deps/boringssl` as Google BoringSSL revision `91a66a59b6c1435120ff83e245d7719411294386`. The archive checksum, not a moving branch, fixes the bundled source and upstream patches.
- The binding license is `LICENSE-MIT`; BoringSSL's actual license is `deps/boringssl/LICENSE` (Apache-2.0, including its support-code appendix). The archive omitted BoringSSL `AUTHORS`, Fiat `LICENSE`/`AUTHORS`, and GoogleTest `LICENSE`; those exact files were restored from the pinned BoringSSL git tree. Fiat at this revision is **Apache-2.0**, not the older MIT variant. The notice manifest in `../wreq/distribution/manifest.json` records the immutable URLs, git blob identities and SHA-256s.
- `../wreq/distribution/` is the binary redistribution notice set. The old bindings-root `THIRD_PARTY` text is retained separately and conservatively, not used to override the actual current native/Fiat license.

## Local source changes

1. `patches/boringssl.patch` delegates extension ordering to the shared, allocation-free `deps/boringssl/ssl/noli_extension_order.h`. Unknown IDs and duplicates are ignored; specified supported entries keep order. Unspecified entries keep native table order when permutation is disabled. Enabled permutation uses rejection-sampled Fisher–Yates with the current position included, and performs no random read for remainder 0/1. Empty, partial and full lists follow the same algorithm. RNG failure aborts the handshake. No fixed randoms, keys, tickets, disabled chain validation or hostname bypass was introduced.
2. `build/prefix.rs` and `build/main.rs` use BoringSSL's own source-level symbol prefix support on ELF, Mach-O and COFF. A discovery build is scanned by bundled `util/read_symbols.go`; the final archives are rebuilt with `BORINGSSL_PREFIX=btls_sys`. C/C++ namespace, C APIs and supported assembly receive the same prefix, and binding link names match. This replaces the upstream post-link `objcopy` path and its Apple/Windows skip; isolation is not globally disabled. Native Go **>=1.24**, C/C++, CMake, libclang/bindgen and git are required. Prefixing does not require GNU `objcopy` or `nm`; the independent linkage oracle uses `llvm-nm`.
3. Build-time native source acquisition is forbidden. Missing bundled CMake source fails rather than updating a submodule. Every scoped spelling of `BORING_BSSL_*SOURCE_PATH`, `*_INCLUDE_PATH`, `*_PATH` (native library) and `*_ASSUME_PATCHED` is rejected. FIPS feature selection fails explicitly. Compiler/SDK/sysroot/toolchain selections remain explicit platform-build inputs, not source-replacement mechanisms. Go runs with `GOPROXY=off`, `GOSUMDB=off`, `GOTOOLCHAIN=local`, `GOENV=off`, empty `GOFLAGS` and `GOWORK=off`; no toolchain/module is acquired by the build.
4. The links metadata publishes the exact selected SSL/crypto archive paths and `noli-native-provenance.txt` (target, prefix, upstream archive identity, CMake compiler selections and compiler IDs/versions, Go version). The gateway build records SHA-256s of those actual archives. Release tooling must retain the record, exact Noli source revision, Cargo.lock and compiler/SDK/container provenance, rather than claiming an arbitrary host compiler is pinned.
5. Binding link names carry the target's C-symbol decoration. bindgen emits a callback-supplied link name verbatim (`\u{1}`-prefixed, unmangled by LLVM), while `read_symbols.go` strips the Mach-O `_` and reports undecorated names. On Mach-O (and 32-bit Windows) C symbols start with `_`, so `PrefixCallback` now returns `_btls_sys_<name>` there and `btls_sys_<name>` on ELF and x86-64 COFF. Without it the macOS arm64 link (the desktop build and the mobile host tests) failed with `Undefined symbols for architecture arm64: "btls_sys_BIO_clear_retry_flags"` and every other bound function: Rust referenced the undecorated name while the prefixed C sources compile to `_btls_sys_…`. Only binding link names change: the archives, the prefix set and the TLS code are identical. The accompanying `ld: warning: search path …/out/build/{lib,crypto,ssl} not found` lines are the upstream speculative search paths (the archives sit in `out/build`) and are harmless.
6. On COFF, `deps/boringssl/util/read_symbols.go` lists only definitions the linker must keep unique: an external symbol outside any COMDAT section or in a `NODUPLICATES` COMDAT (what `/Gy`, `/Gw` and `-ffunction-sections` produce for ordinary functions and data); an associative COMDAT follows its parent section. Select-any COMDATs (`ANY`, `SAME_SIZE`, `EXACT_MATCH`, `LARGEST`) hold inline functions and `selectany` data that any object including the defining header may emit; they stay unprefixed. That excludes the UCRT's inline printf/scanf family and the compiler's `__xmm@…`/`__real@…` constants by construction rather than by name. The Windows check failed on them one name at a time: first with `boringssl_prefix_symbols.h(3102,9): error C2008: '@': unexpected in macro definition` and, from `#define snprintf btls_sys_snprintf`, `ucrt\stdio.h(1914,1): error C1189`; then, after a per-name filter in `build/prefix.rs` (now removed), with `cstdio(47,25): error C2039` (`btls_sys_fprintf` is not a member of the global namespace) and C2873. The object file does not record whose header defined a select-any symbol, so BoringSSL's own C-linkage inline functions compiled as C++ (`OPENSSL_INLINE` and internal-header `inline` functions such as `sk_*`, `lh_*`, `CBS_len`, `CRYPTO_is_*_capable`; 323 weak names in the Linux x86-64 archives) also stay unprefixed on Windows, as C++ inline symbols already are on every format. Only another unprefixed select-any definition of the same name could merge with one of them. The only other BoringSSL-derived library in the Windows graph is `aws-lc-sys` 0.46.0 (aws-lc-rs/rustls, `ssl` feature off), whose linked crypto library is C, where `OPENSSL_INLINE` is `static inline`, and whose external symbols carry `aws_lc_0_46_0_`. ELF and Mach-O enumeration is unchanged: Linux `bindings.rs`, `libssl.a`, `libcrypto.a`, the symbol list and the prefix headers are byte-identical to those built before this change.

Build hosts therefore need CMake, Go >=1.24 (offline, `GOTOOLCHAIN=local`) and libclang; MSVC hosts also need NASM for BoringSSL's x86-64 assembly. The GitHub Actions workflows install pinned Go everywhere, `cmake libclang-dev` on the Ubuntu jobs (without libclang, bindgen fails with `Unable to find libclang`), and checksum-verified NASM plus the Build Tools' or a pinned wheel's `libclang.dll` on Windows. Building without assembly (`OPENSSL_NO_ASM`) is deliberately not used: it removes AES hardware detection, which reorders BoringSSL's default TLS 1.3 cipher preference.

The original upstream cryptographic capabilities and mandatory patches remain. Authorized recovered legacy offers are selected by Noli's transport profile; presence of a cipher in this library is not evidence of its offer or negotiation.

## Reviewed-source verification definitions (not results)

Original source authoring ran no build, sanitizer, test, formatter or linker qualification job. The later diagnostic-only executions described below do not qualify the native gate. Independent review of each exact integrated correction is required before a subsequent full invocation. Run jobs in enforced network-none/loopback isolation, a fresh synthetic HOME, no credentials/profiles and pre-staged dependencies/toolchains.

### Native ASan/UBSan + actual ClientHello

On a Linux host with Python 3, git, CMake, Ninja, clang/clang++ and sanitizer runtimes:

```sh
python3 vendor/btls-sys/regression/run_native.py --out /tmp/noli-native-sanitizers-exclusive --cc clang --cxx clang++
```

The output directory must not exist. The script compiles the *same production ordering helper* under address/undefined-behavior sanitizers (empty/full/partial/duplicate/unknown lists, remainder 0/1/2, ordered/no-RNG semantics, self-selection and RNG failure). It then copies the exact bundled source, applies all four selected upstream patches, explicitly passes sanitizer flags to CMake's C and C++ compilers, links the actual SSL/crypto archives into `client_hello.cc`, and parses emitted ClientHellos across list forms and both permutation modes. ClientHello randomness must differ. `NOLI_NATIVE_SANITIZERS_OK` is emitted only if every child exits zero; it is not negotiation/certificate proof.

#### Conditional-padding fixture correction

The first integrated native run built the sanitizer helper and all native archives,
but the real ClientHello regression failed its exact sorted-membership assertion.
A diagnostic-only relink against those retained archives captured the cause: the
default PQ ClientHello was 1495 wire bytes with extension IDs
`0,23,65281,10,11,35,13,51,45,43`; ordering `{0}` with remainder permutation emitted
`0,45,35,10,43,51,11,13,65281,23,21` at 1500 bytes. All original IDs remained;
the sole addition was extension **21**, with one zero payload byte, following the
empty extended-master-secret extension **23**. Padding was already excluded from
the requested-prefix assertion, but not from the erroneous membership invariant.

In the pinned `ssl_add_clienthello_tlsext`, `last_was_empty` is assigned from each
table callback's written length. When the final visited table entry emits an empty
body and there is no PSK, padding adds one byte outside the orderable table. The
separate RFC7685/F5 rule pads handshakes in the 256..511-byte window to at least
512 bytes. Thus large ClientHello padding membership need not be invariant under
permutation. This was a fixture assumption failure, not evidence of a dropped
orderable extension or an ordering-helper memory-safety defect. No production
padding, extension-order helper, native patch or transport profile was changed.

The matrix now explicitly selects X25519, as the pinned upstream small-padding
fixture does, to stay inside the F5 window. Every matrix result must be exactly
512 handshake bytes, contain non-empty final zero padding, and retain **exact**
baseline membership including padding; no arbitrary additional IDs are accepted.
Duplicate rejection, full/partial/unknown lists, requested-prefix order in both
permutation modes, and fresh ClientHello randomness remain required. Separate
large/default-PQ full-list controls place non-empty supported-versions **43** or
empty extended-master-secret **23** at the final table position. They require
respectively no padding or exactly one padding byte, and exact emitted extension
vectors in both modes. Padding payload, final position and uniqueness are parsed
and checked; it is not stripped from the observed wire vectors.

This is a bounded ordering/padding regression, not a general padding-algorithm
audit or exact native-profile parity proof. The preserved failed run and its
diagnostics remain failures; diagnostic vector capture is not a successful native
sanitizer gate. Independent review of this exact source delta must precede a
fresh full native sanitizer invocation. No post-repair execution was performed
by its author.

#### Linux sanitizer executable layout

A later reviewed full invocation stopped at the unchanged helper with SIGSEGV
and no sanitizer diagnostic, before native archive compilation began. This is
distinct from the earlier genuine ClientHello membership assertion above, and
does not erase the earlier successful helper run.

Bounded diagnostic-only tracing localized the failure both in a checkpointed
helper and in the **exact retained failed binary**, without rebuilding that
binary. Its SHA-256 was
`c7f15fb1e92b02092e9254fa94422068e450793dc44be21abe1fabbb5cc435ec`.
The ELF was a PIE. Initial mappings placed it at `0x600110796000`, with executable
pages starting at `0x6001107b7000`. Before reaching main, ASan's allocator reserved
`0x600000000000..0x640000002000` with no access, replacing those executable pages.
The exact fault PC `0x600110853391` (ELF offset `0xbd391`) was the instruction
immediately after the `mmap` syscall inside `__sanitizer::internal_mmap`.
Captured return addresses symbolize through `ReservedAddressRange::Init`,
`SizeClassAllocator64::Init`, `__asan::Allocator::InitLinkerInitialized` and
`__asan::AsanInitInternal`. The failing sanitizer log stops before `Init done`;
the main breakpoint was not reached. This establishes a fixed allocator
reservation colliding with randomized PIE placement, not a helper assertion or
an established helper memory-safety finding.

`run_native.py` therefore adds **Linux-only `-no-pie` at the two sanitizer
executable link steps** (helper and ClientHello). Native archive compilation and
production builds keep their existing flags. Other operating systems receive no
new linker flag. Address/undefined-behavior instrumentation, fresh cryptographic
randomness, `detect_leaks=1`, halt-on-error settings and all assertions remain
enabled. The runner neither changes system ASLR nor retries failed executions.

The diagnostic tracer restored its temporary breakpoint and detached before main
on launches that reached it, so leak detection was not run under a debugger.
Those diagnostic launches and the preserved SIGSEGV are not a successful native
qualification. No repaired-runner invocation was performed by its author;
independent review must precede the next single full sanitizer invocation.

### Target-native symbol isolation/linkage

After the independently reviewed target-native cargo build, use the *exact selected* paths from `DEP_BORINGSSL_NOLI_SSL_ARCHIVE`/`DEP_BORINGSSL_NOLI_CRYPTO_ARCHIVE` in that build-script record (not a stale cache glob):

```sh
python3 vendor/btls-sys/regression/check_prefix.py --ssl /exact/build/libssl.a --crypto /exact/build/libcrypto.a --out /tmp/noli-prefix-exclusive --nm llvm-nm --cxx clang++
```

On MSVC use the selected `ssl.lib`/`crypto.lib` and the target's LLVM C++ driver; `--link-arg` accepts required target runtime/link inputs. On macOS use its actual SDK-selected compiler. Execute natively on Linux GNU, Linux musl, macOS and supported Windows x86-64; archive inspection alone is not linkage proof and cross-compiled binaries must not be reported as run. The script checks representative public symbols for correct isolation, links a deliberate unprefixed `SSL_new` collision next to real prefixed context/SSL creation and runs it. Record compiler/SDK identity and the actual native archives' hashes. iOS/Android require their own native-link jobs before qualification; unsupported object formats fail explicitly rather than linking mismatched bindings.

All target qualification remains pending integrated execution. Source-level support is not a platform success claim.
