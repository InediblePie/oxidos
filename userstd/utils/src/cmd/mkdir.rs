//! `mkdir [-p] [-m MODE] DIR...`: make directories (`-p`: with their parents, and no error if
//! they exist).
use utils::Opts;

pub fn main() {
    let o = Opts::parse("mkdir", &["m", "--mode"]);
    let parents = o.has(&["p", "--parents"]);
    let mode = o.value(&["m", "--mode"]).map(|m| u32::from_str_radix(m, 8).unwrap_or_else(|_| utils::usage_error("mkdir", &format!("bad mode '{m}' (octal)"))));
    let mut status = 0;
    for d in &o.rest {
        let r = if parents { std::fs::create_dir_all(d) } else { std::fs::create_dir(d) };
        let r = r.and_then(|_| mode.map_or(Ok(()), |m| std::os::rustos::fs::chmod(d, m)));
        if let Err(e) = r {
            eprintln!("mkdir: {d}: {}", utils::msg(&e));
            status = 1;
        }
    }
    std::process::exit(status);
}
