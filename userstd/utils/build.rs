//! Every `src/cmd/NAME.rs` is one command of the multi-call binary `box` (`src/main.rs`):
//! this writes the module declarations and the name -> entry point table. xtask makes
//! `/bin/NAME -> box` links from the same directory listing.
use std::{env, fs, path::Path};

fn main() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/cmd");
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut names: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.strip_suffix(".rs").map(String::from))
        .collect();
    names.sort();
    let mut out = String::new();
    for n in &names {
        out.push_str(&format!("#[path = \"{}/{n}.rs\"]\nmod cmd_{};\n", dir.display(), n.replace('-', "_")));
    }
    out.push_str("/// (command name, entry point)\npub const COMMANDS: &[(&str, fn())] = &[\n");
    for n in &names {
        out.push_str(&format!("    (\"{n}\", cmd_{}::main),\n", n.replace('-', "_")));
    }
    out.push_str("];\n");
    fs::write(Path::new(&env::var("OUT_DIR").unwrap()).join("commands.rs"), out).unwrap();
}
