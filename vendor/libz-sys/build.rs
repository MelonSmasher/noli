use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=LIBZ_SYS_STATIC");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/zlib");
    assert!(cfg!(feature = "static") && cfg!(feature = "stock-zlib"),
            "Noli requires the static and stock-zlib features");
    assert!(!cfg!(any(feature = "zlib-ng", feature = "zlib-ng-no-cmake-experimental-community-maintained")),
            "alternate zlib-ng sources are outside the pinned Noli build contract");
    if let Some(value) = env::var_os("LIBZ_SYS_STATIC") {
        assert!(value == "1", "LIBZ_SYS_STATIC may only be absent or 1; dynamic host zlib is forbidden");
    }
    let target = env::var("TARGET").unwrap();
    assert!(PathBuf::from("src/zlib/deflate.c").is_file(),
            "bundled stock zlib is missing; source acquisition is forbidden");
    // No vcpkg, pkg-config, platform-system or installed-library branch.
    // Compiler/SDK selection remains an explicit release toolchain input.
    build_zlib(&mut cc::Build::new(), &target);
}

fn build_zlib(cfg: &mut cc::Build, target: &str) {
    let dst = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let lib = dst.join("lib");

    cfg.warnings(false).out_dir(&lib).include("src/zlib");

    cfg.file("src/zlib/adler32.c")
        .file("src/zlib/compress.c")
        .file("src/zlib/crc32.c")
        .file("src/zlib/deflate.c")
        .file("src/zlib/infback.c")
        .file("src/zlib/inffast.c")
        .file("src/zlib/inflate.c")
        .file("src/zlib/inftrees.c")
        .file("src/zlib/trees.c")
        .file("src/zlib/uncompr.c")
        .file("src/zlib/zutil.c");

    // Z_SOLO is zlib's "no C library at all" mode: it removes the default
    // zalloc/zfree (so the one-shot compress()/uncompress() helpers return
    // Z_STREAM_ERROR unless the caller wires up allocators by hand) and the
    // gz* file API. Of the wasm32 targets only wasm32-unknown-unknown has no
    // libc; the wasi targets (wasi-libc) and emscripten ship a complete C
    // library, so they get the standard build.
    if target == "wasm32-unknown-unknown" {
        cfg.define("Z_SOLO", None);
        // zlib 1.3.2 uses `NULL` directly in compress.c/uncompr.c, but the
        // Z_SOLO config path doesn't pull in headers that always define it.
        cfg.define("NULL", Some("0"));
    } else {
        cfg.file("src/zlib/gzclose.c")
            .file("src/zlib/gzlib.c")
            .file("src/zlib/gzread.c")
            .file("src/zlib/gzwrite.c");
    }

    // zlib's zconf.h gates standard headers on `STDC` (not `__STDC__`), and
    // 1.3.2 uses `NULL` directly in compress.c/uncompr.c.
    cfg.define("STDC", None);

    if !target.contains("windows") {
        cfg.define("_LARGEFILE64_SOURCE", None);
        cfg.flag("-fvisibility=hidden");
    }

    // Forward target features to the C compiler.
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let features = env::var("CARGO_CFG_TARGET_FEATURE").unwrap_or_default();
    let target_features: std::collections::HashSet<&str> = features.split(',').collect();

    // Using the crc32x instruction gives a 10X speedup on crc32.
    if arch == "aarch64" && target_features.contains("crc") {
        // NOTE: the msvc C compiler does not support this flag.
        cfg.flag_if_supported("-march=armv8-a+crc");
    }

    cfg.compile("z");

    fs::create_dir_all(dst.join("include")).unwrap();
    fs::copy("src/zlib/zlib.h", dst.join("include/zlib.h")).unwrap();
    fs::copy("src/zlib/zconf.h", dst.join("include/zconf.h")).unwrap();

    fs::create_dir_all(lib.join("pkgconfig")).unwrap();
    let zlib_h = fs::read_to_string(dst.join("include/zlib.h")).unwrap();
    let version = zlib_h
        .lines()
        .find(|l| l.contains("ZLIB_VERSION"))
        .unwrap()
        .split("\"")
        .nth(1)
        .unwrap();
    fs::write(
        lib.join("pkgconfig/zlib.pc"),
        fs::read_to_string("src/zlib/zlib.pc.in")
            .unwrap()
            .replace("@prefix@", dst.to_str().unwrap())
            .replace("@includedir@", "${prefix}/include")
            .replace("@libdir@", "${prefix}/lib")
            .replace("@VERSION@", version),
    )
    .unwrap();

    println!("cargo:root={}", dst.to_str().unwrap());
    println!("cargo:rustc-link-search=native={}", lib.to_str().unwrap());
    println!("cargo:include={}/include", dst.to_str().unwrap());
}

