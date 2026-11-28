use std::{env, fs, io::Read, path::PathBuf};
use sha2::{Digest, Sha256};

fn main() {
    println!("cargo:rerun-if-env-changed=NOLI_BENCHMARK_BUNDLE_PATH");
    println!("cargo:rerun-if-env-changed=NOLI_BENCHMARK_BUNDLE_SHA256");
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest directory"));
    // Release packaging retains this record together with Cargo.lock, the
    // vendor notices and btls-sys's CMakeCache/toolchain records. Archive hashes
    // identify the exact upstream bundles before the documented local patches.
    let mut transport = serde_json::json!({
        "schema": 1,
        "target": env::var("TARGET").expect("target"),
        "profile": env::var("PROFILE").expect("profile"),
        "wreq": { "version": "0.16.1", "archive_sha256": "16454175c8cb23d4a7285bab53b72460686195f5aef655d1abad70ab97ef46d4", "patches": "vendor/wreq/NOLI-PATCHES.md" },
        "btls_sys": { "version": "0.5.6", "archive_sha256": "9b1b8638a2e1c38a5ae4efa90ae57e643baec35a30d03fc5b399b893adc4954b", "patches": "vendor/btls-sys/NOLI-PATCHES.md", "symbol_prefix": "btls_sys", "source": "bundled-only" },
        "libz_sys": { "version": "1.1.30", "archive_sha256": "f710a23e6dbf193214fd46ca56a9d6864e550abe86202184532ae7275e46de19", "patches": "vendor/libz-sys/NOLI-PATCHES.md", "source": "bundled-stock-zlib-1.3.2", "link": "static" },
        "libdeflate": { "version": "1.26", "commit": "92e6a0db9fa848d742f9eb286c92afc60f2c3dda", "archive_sha256": "af56498149827f5a5e3f1ffb653c79c8c75557f3dc2caf6002cac38a59b844b7", "source": "gateway/vendor/libdeflate", "patches": "vendor/libdeflate/NOLI-PATCHES.md", "link": "static" },
        "zlib_ng": { "commit": "12731092979c6d07f42da27da673a9f6c7b13586", "archive_sha256": "a0d2a5d122c84b56a793a1553a9c3327fb2eb7469bf7a86b79e3c7be5d92e8d6", "source": "gateway/vendor/zlib-ng", "patches": "vendor/zlib-ng/NOLI-PATCHES.md", "symbol_prefix": "noli_stream_z_", "link": "static" },
        "qualification": "source contract only; retain exact revision and independent runtime evidence separately"
    });
    let native_record = PathBuf::from(env::var_os("DEP_BORINGSSL_NOLI_PROVENANCE")
        .expect("pinned btls-sys must publish native build provenance"));
    let native = fs::read_to_string(native_record).expect("native toolchain record");
    assert!(native.len() <= 64 * 1024, "native provenance exceeds bounds");
    transport["native_toolchain"] = native.into();
    for (name, variable) in [("ssl", "DEP_BORINGSSL_NOLI_SSL_ARCHIVE"), ("crypto", "DEP_BORINGSSL_NOLI_CRYPTO_ARCHIVE")] {
        let path = PathBuf::from(env::var_os(variable).expect("pinned native archive metadata"));
        transport["native_archives"][name] = archive_provenance(&path);
    }
    let zlib_root = PathBuf::from(env::var_os("DEP_Z_ROOT").expect("bundled static zlib root"));
    let zlib_name = if env::var("TARGET").expect("target").ends_with("-msvc") { "z.lib" } else { "libz.a" };
    transport["native_archives"]["zlib"] = archive_provenance(&zlib_root.join("lib").join(zlib_name));
    let compact_archive = PathBuf::from(env::var_os("DEP_NOLI_COMPACT_GZIP_ARCHIVE")
        .expect("bundled compact compressor archive metadata"));
    transport["native_archives"]["libdeflate"] = archive_provenance(&compact_archive);
    for (name, variable) in [
        ("streaming_zlib", "DEP_NOLI_NATIVE_STREAM_GZIP_ARCHIVE"),
        ("streaming_shim", "DEP_NOLI_NATIVE_STREAM_GZIP_SHIM_ARCHIVE"),
    ] {
        let path = PathBuf::from(env::var_os(variable).expect("bundled streaming compressor archive metadata"));
        transport["native_archives"][name] = archive_provenance(&path);
    }
    let cache = PathBuf::from(env::var_os("DEP_NOLI_NATIVE_STREAM_GZIP_CMAKE_CACHE")
        .expect("streaming compressor toolchain record"));
    let cache = fs::read_to_string(cache).expect("streaming CMake cache");
    assert!(cache.len() <= 256 * 1024, "streaming CMake cache exceeds bounds");
    transport["streaming_cmake_cache"] = cache.into();
    let transport_path = PathBuf::from(env::var_os("OUT_DIR").expect("build output"))
        .join("anthropic-transport-build.json");
    fs::write(&transport_path, serde_json::to_vec_pretty(&transport).expect("transport provenance"))
        .expect("write transport provenance");
    println!("cargo:rustc-env=NOLI_TRANSPORT_BUILD_PROVENANCE={}", transport_path.display());
    let explicit = env::var_os("NOLI_BENCHMARK_BUNDLE_PATH");
    if env::var("PROFILE").as_deref() == Ok("release") && explicit.is_none() {
        panic!("Release builds require a prepared verified benchmark artifact; run bun app/scripts/benchmarks/prepare.ts --output dist/benchmarks and set NOLI_BENCHMARK_BUNDLE_PATH and NOLI_BENCHMARK_BUNDLE_SHA256, or use the official package preparation scripts");
    }
    let path = explicit.as_ref().map(PathBuf::from)
        .unwrap_or_else(|| root.join("src/benchmarks/bundled/models.json"));
    let path = fs::canonicalize(path).expect("prepared benchmark artifact must exist");
    println!("cargo:rerun-if-changed={}", path.display());
    let bytes = fs::read(&path).expect("prepared benchmark artifact must be readable");
    assert!(bytes.len() <= 2 * 1024 * 1024, "benchmark artifact exceeds bounds");
    let digest = format!("{:x}", Sha256::digest(&bytes));
    let expected = if explicit.is_some() {
        env::var("NOLI_BENCHMARK_BUNDLE_SHA256").expect("explicit benchmark artifact requires its verified SHA-256")
    } else {
        let provenance = root.join("src/benchmarks/bundled/provenance.json");
        println!("cargo:rerun-if-changed={}", provenance.display());
        let value: serde_json::Value = serde_json::from_slice(&fs::read(provenance).expect("bundled provenance")).expect("bundled provenance JSON");
        value["sha256"].as_str().expect("bundled digest").to_owned()
    };
    assert_eq!(digest, expected, "prepared benchmark artifact digest mismatch");
    println!("cargo:rustc-env=NOLI_BENCHMARK_BUNDLE_PATH={}", path.display());
    println!("cargo:rustc-env=NOLI_BENCHMARK_BUNDLE_SHA256={digest}");
}

fn archive_provenance(path: &std::path::Path) -> serde_json::Value {
    let mut file = fs::File::open(path).expect("selected native archive");
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 16 * 1024];
    loop {
        let length = file.read(&mut buffer).expect("read native archive");
        if length == 0 { break; }
        digest.update(&buffer[..length]);
    }
    serde_json::json!({ "file": path.file_name().expect("archive filename").to_string_lossy(), "sha256": format!("{:x}", digest.finalize()) })
}
