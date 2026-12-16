fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rerun-if-changed=src/process_identities.c");
        cc::Build::new()
            .file("src/process_identities.c")
            .compile("process_identities");
        println!("cargo:rerun-if-changed=src/host_counters.c");
        cc::Build::new()
            .file("src/host_counters.c")
            .compile("host_counters");
        println!("cargo:rustc-link-lib=framework=IOKit");
        println!("cargo:rustc-link-lib=framework=CoreFoundation");
    }
}
