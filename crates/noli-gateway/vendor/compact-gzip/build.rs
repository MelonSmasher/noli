use std::{env, path::PathBuf};

fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest directory"));
    let source = root.join("../libdeflate");
    println!("cargo:rerun-if-changed={}", source.display());
    let mut build = cc::Build::new();
    build.include(&source).std("c11").warnings(false);
    // Strict C11 hides POSIX `O_CLOEXEC` in glibc and Bionic headers; the ARM
    // CPU probe opens `/proc/self/auxv` with it on Linux and Android.
    if matches!(env::var("CARGO_CFG_TARGET_OS").as_deref(), Ok("linux" | "android")) {
        build.define("_GNU_SOURCE", None);
    }
    for file in ["lib/utils.c", "lib/arm/cpu_features.c", "lib/x86/cpu_features.c", "lib/deflate_compress.c", "lib/crc32.c", "lib/gzip_compress.c"] {
        build.file(source.join(file));
    }
    // Prefix every external symbol emitted by this compression-only subset;
    // never interpose on another dependency's libdeflate or allocator state.
    for symbol in [
        "alloc_compressor", "alloc_compressor_ex", "free_compressor",
        "deflate_compress", "deflate_compress_bound", "get_compression_level",
        "gzip_compress", "gzip_compress_bound", "crc32",
        "aligned_malloc", "aligned_free", "set_memory_allocator",
        "default_malloc_func", "default_free_func", "assertion_failed",
        "get_x86_cpu_features", "init_x86_cpu_features", "x86_cpu_features",
        "get_arm_cpu_features", "init_arm_cpu_features", "arm_cpu_features",
    ] {
        build.define(&format!("libdeflate_{symbol}"), format!("noli_compact_{symbol}").as_str());
    }
    // No system discovery/source override/native-CPU flags. Upstream chooses
    // portable target-specific CRC and matchfinder implementations itself.
    build.compile("noli_compact_gzip");
    let archive = PathBuf::from(env::var_os("OUT_DIR").expect("build output"))
        .join(if env::var("TARGET").expect("target").ends_with("-msvc") { "noli_compact_gzip.lib" } else { "libnoli_compact_gzip.a" });
    println!("cargo:archive={}", archive.display());
}
