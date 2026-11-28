use std::{env, path::{Path, PathBuf}};

fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest directory"));
    for path in ["CMakeLists.txt", "stream.c", "private-symbols.h", "../zlib-ng"] {
        println!("cargo:rerun-if-changed={}", root.join(path).display());
    }
    let mut config = cmake::Config::new(&root);
    config.profile("Release");
    if cfg!(windows) {
        let out = PathBuf::from(env::var_os("OUT_DIR").expect("build output"));
        config.out_dir(short_build_root(&out));
    }
    let destination = config.build();
    let library = destination.join("lib");
    println!("cargo:rustc-link-search=native={}", library.display());
    println!("cargo:rustc-link-lib=static=noli_stream_gzip");
    println!("cargo:rustc-link-lib=static=noli_stream_zlib");
    let msvc = env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    for (key, name) in [("shim_archive", "noli_stream_gzip"), ("archive", "noli_stream_zlib")] {
        let filename = if msvc { format!("{name}.lib") } else { format!("lib{name}.a") };
        println!("cargo:{key}={}", library.join(filename).display());
    }
    // Parent records archive digests and retains this cache alongside toolchain
    // identities. cmake-rs honors Cargo TARGET and configured cross compilers.
    println!("cargo:cmake_cache={}", destination.join("build/CMakeCache.txt").display());
}

/// MSBuild (CMake's default Visual Studio generator) fails on any path of
/// MAX_PATH (260) or more unless the host enables long paths. CMake's
/// try-compile projects add 114 characters below the build tree, and a
/// cross-target OUT_DIR on the CI checkout is already 140. Windows hosts
/// therefore build in `nsg\<FNV-1a of OUT_DIR>` under the nearest directory
/// Cargo tagged with CACHEDIR.TAG: the target directory or its per-target
/// subdirectory. `cargo clean` still removes it, and each OUT_DIR keeps its
/// own tree. Compiler flags and sources are unchanged; only paths move.
fn short_build_root(out: &Path) -> PathBuf {
    let Some(target) = out.ancestors().skip(1).find(|dir| dir.join("CACHEDIR.TAG").is_file()) else {
        return out.to_path_buf();
    };
    let hash = out.as_os_str().as_encoded_bytes().iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, &byte| (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3));
    target.join("nsg").join(format!("{hash:016x}"))
}
