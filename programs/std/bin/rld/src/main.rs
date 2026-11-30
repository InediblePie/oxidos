//! `rld`: the rust_os static linker (crates/rld). Links ELF objects and archives into a
//! static-PIE executable.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match rld::cli::run(&args) {
        Ok(l) => {
            let r = std::fs::write(&l.output, &l.image).and_then(|_| std::os::rustos::fs::chmod(&l.output, 0o755));
            if let Err(e) = r {
                eprintln!("rld: {}: {}", l.output.display(), utils::msg(&e));
                std::process::exit(1);
            }
        }
        Err(e) => {
            eprintln!("rld: {e}");
            std::process::exit(1);
        }
    }
}
