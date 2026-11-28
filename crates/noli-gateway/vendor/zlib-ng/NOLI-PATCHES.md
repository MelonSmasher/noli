# Bundled zlib-ng 2.3.3

Public upstream: https://github.com/zlib-ng/zlib-ng/tree/12731092979c6d07f42da27da673a9f6c7b13586

Archive SHA256: `a0d2a5d122c84b56a793a1553a9c3327fb2eb7469bf7a86b79e3c7be5d92e8d6`. Original notices and `LICENSE.md` are retained.

This is an altered source distribution: Bun's public `clang-cl-arm64.patch` from commit `38afee6c84fcf48c0edb2466aa4b27d287a59c30` is applied to `arch/arm/neon_intrins.h`, `arch/arm/acle_intrins.h`, and the two corresponding probes in `cmake/detect-intrinsics.cmake`. Patch SHA256: `983be313d1a875ef9f328f9ae6cf5d8fae4e77337b400a947fd95fd4ccba5162`. It selects Clang ACLE/NEON headers instead of MSVC headers for clang-cl ARM64. No compression algorithm is changed.

The sibling `native-stream-gzip` CMake project selects a static zlib-compatible build with public/private symbol namespaces, quick/medium strategies, runtime CPU detection, strict inflate distances, and no IBM hardware DEFLATE. Source, runtime sequencing, allocation/cancellation limitations and pending qualification are documented in `../native-stream-gzip/PROVENANCE.md`. No recovered proprietary implementation or prompts are present in this vendor source.
