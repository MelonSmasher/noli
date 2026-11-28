use std::{env, fs, path::Path};
fn visit(root: &Path, dir: &Path, output: &mut String) {
    let mut entries = fs::read_dir(dir).expect("bundled skills directory").map(|e| e.expect("bundled entry").path()).collect::<Vec<_>>();
    entries.sort();
    for file in entries {
        let meta = fs::symlink_metadata(&file).expect("bundled metadata");
        assert!(!meta.file_type().is_symlink(), "bundled skills cannot contain symlinks");
        if meta.is_dir() { visit(root, &file, output); }
        else {
            assert!(meta.is_file(), "bundled skills must be regular files");
            let relative = file.strip_prefix(root).unwrap().to_str().unwrap().replace('\\', "/");
            output.push_str(&format!("({relative:?}, include_bytes!({:?})),\n", file.canonicalize().unwrap()));
        }
    }
}
fn main() {
    println!("cargo:rerun-if-changed=bundled-skills");
    let root = Path::new(&env::var("CARGO_MANIFEST_DIR").unwrap()).join("bundled-skills");
    let mut output = String::from("pub(crate) const FILES: &[(&str, &[u8])] = &[\n");
    visit(&root, &root, &mut output);
    output.push_str("];\n");
    fs::write(Path::new(&env::var("OUT_DIR").unwrap()).join("bundled_skills.rs"), output).unwrap();
}
