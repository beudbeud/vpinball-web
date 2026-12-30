//! Embeds Visual Pinball's script library, so the executable stands alone.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let scripts = manifest.join("../../web/src/scripts");
    println!("cargo:rerun-if-changed={}", scripts.display());

    let mut files: Vec<PathBuf> = std::fs::read_dir(&scripts)
        .expect("the script library is part of the repository")
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("vbs"))
        })
        .collect();
    files.sort();

    let mut table = String::from("&[\n");
    for file in &files {
        let name = file.file_name().unwrap().to_str().unwrap();
        let name = name.to_ascii_lowercase();
        let path = file.canonicalize().unwrap();
        writeln!(table, "    ({name:?}, include_bytes!({path:?})),").unwrap();
    }
    table.push_str("]\n");
    let out = std::env::var("OUT_DIR").unwrap();
    std::fs::write(Path::new(&out).join("script_library.rs"), table).unwrap();
}
