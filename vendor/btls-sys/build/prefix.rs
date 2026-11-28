use crate::{config::Config, get_boringssl_source_path, msvc_lib_subdir, run_command};
use std::{collections::HashSet, path::{Path, PathBuf}, process::Command};

// Source-level prefixing uses BoringSSL's own ELF/Mach-O/COFF reader and
// assembly-aware CMake support, rather than rewriting only some object formats.
pub const PREFIX: &str = "btls_sys";

#[derive(Debug)]
pub struct PrefixCallback {
    symbols: HashSet<String>,
    // bindgen emits a callback's link name verbatim (`\u{1}` prefix), so the
    // target's C-symbol decoration must be spelled out: Mach-O and 32-bit
    // Windows prepend `_` to every C symbol; ELF and 64-bit COFF do not.
    // read_symbols.go reports undecorated names on every format.
    decoration: &'static str,
}

impl PrefixCallback {
    pub fn new(config: &Config, path: &Path) -> std::io::Result<Self> {
        let symbols = std::fs::read_to_string(path)?.lines().map(str::to_owned).collect();
        let decorated = matches!(config.target_os.as_str(), "macos" | "ios" | "tvos" | "watchos" | "visionos")
            || (config.target_os == "windows" && config.target_arch == "x86");
        Ok(Self { symbols, decoration: if decorated { "_" } else { "" } })
    }
}

impl bindgen::callbacks::ParseCallbacks for PrefixCallback {
    fn generated_link_name_override(
        &self,
        item_info: bindgen::callbacks::ItemInfo<'_>,
    ) -> Option<String> {
        self.symbols.contains(item_info.name).then(|| format!("{}{PREFIX}_{}", self.decoration, item_info.name))
    }
}

pub fn libraries(config: &Config, build_dir: &Path) -> Vec<PathBuf> {
    let mut libraries = Vec::new();
    for name in ["ssl", "crypto"] {
        let file = if config.target.ends_with("-msvc") {
            format!("{name}.lib")
        } else {
            format!("lib{name}.a")
        };
        let mut candidates = vec![build_dir.join(&file), build_dir.join(name).join(&file)];
        if let Some(profile) = msvc_lib_subdir(config) {
            candidates = vec![build_dir.join(profile).join(&file), build_dir.join(name).join(profile).join(&file)];
        }
        let library = candidates.into_iter().find(|path| path.is_file())
            .unwrap_or_else(|| panic!("missing bundled {name} archive under {}", build_dir.display()));
        libraries.push(library);
    }
    libraries
}

pub fn prefix_symbols(config: &Config, build_dir: &Path) -> PathBuf {
    let source = get_boringssl_source_path(config);
    let libraries = libraries(config, build_dir);
    let format = match config.target_os.as_str() {
        "macos" | "ios" | "tvos" | "watchos" | "visionos" => "macho",
        "windows" => "pe",
        _ if config.unix => "elf",
        _ => panic!("symbol isolation unsupported for target {}", config.target),
    };
    let symbols = config.out_dir.join("noli-prefix-symbols.txt");
    run_command(Command::new("go")
        .current_dir(source)
        .env("GOPROXY", "off")
        .env("GOSUMDB", "off")
        .env("GOTOOLCHAIN", "local")
        .env("GOENV", "off")
        .env("GOFLAGS", "")
        .env("GOWORK", "off")
        .args(["run", "./util/read_symbols.go", "-obj-file-format", format, "-out"])
        .arg(&symbols)
        .args(libraries)).expect("offline bundled BoringSSL symbol enumeration (Go >=1.24 required)");
    assert!(std::fs::metadata(&symbols).expect("symbol list").len() > 0, "empty symbol list");
    symbols
}
