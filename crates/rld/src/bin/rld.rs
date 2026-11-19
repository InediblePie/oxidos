use std::os::unix::fs::PermissionsExt;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match rld::cli::run(&args) {
        Ok(l) => {
            if let Err(e) = std::fs::write(&l.output, &l.image).and_then(|_| std::fs::set_permissions(&l.output, std::fs::Permissions::from_mode(0o755))) {
                eprintln!("rld: {}: {e}", l.output.display());
                std::process::exit(1);
            }
        }
        Err(e) => {
            eprintln!("rld: {e}");
            std::process::exit(1);
        }
    }
}
