//! Embeds `assets/home`, `assets/templates` and `web` into the binary: it
//! writes `$OUT_DIR/embedded.rs` with one `include_bytes!` per file, sorted
//! by path, so `src/assets.rs` can list and read them without extra crates.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(root, &p, out);
        } else if p.is_file() {
            let rel = p.strip_prefix(root).expect("under root").to_string_lossy().replace('\\', "/");
            out.push((rel, p));
        }
    }
}

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"));
    let mut code = String::new();
    for (name, rel) in [("HOME", "assets/home"), ("TEMPLATES", "assets/templates"), ("WEB", "web")] {
        let root = manifest.join(rel);
        println!("cargo:rerun-if-changed={rel}");
        let mut files = Vec::new();
        walk(&root, &root, &mut files);
        files.sort();
        writeln!(code, "/// Files under `{rel}`, by relative path.").unwrap();
        writeln!(code, "pub static {name}: &[(&str, &[u8])] = &[").unwrap();
        for (rel, path) in files {
            writeln!(code, "    ({rel:?}, include_bytes!({:?})),", path.to_string_lossy()).unwrap();
        }
        code.push_str("];\n");
    }
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("cargo sets OUT_DIR")).join("embedded.rs");
    std::fs::write(out, code).expect("write embedded.rs");
}
