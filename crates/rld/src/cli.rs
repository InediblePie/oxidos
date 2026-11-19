//! Command-line front end shared by the host binary and the on-target `rld` utility. Accepts
//! the subset of GNU/lld options the xtask link lines use; unknown options are rejected.
use crate::{Error, Input, Options, link};
use std::path::{Path, PathBuf};

pub struct Linked {
    pub output: PathBuf,
    pub image: Vec<u8>,
}

/// The `global:` names of a GNU version script (`{ global: a; b*; local: *; };`).
pub fn parse_version_script(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_global = false;
    let clean: String = text.lines().map(|l| l.split('#').next().unwrap_or("")).collect::<Vec<_>>().join("\n");
    for tok in clean.split(|c: char| c == ';' || c == '{' || c == '}' || c.is_whitespace()).filter(|t| !t.is_empty()) {
        match tok {
            "global:" => in_global = true,
            "local:" => in_global = false,
            t if t.ends_with(':') => in_global = t == "global:",
            t if in_global => out.push(t.trim_matches('"').to_string()),
            _ => {}
        }
    }
    out
}

pub const USAGE: &str = "usage: rld [-o OUT] [-e ENTRY] [-L DIR] [-lNAME | -l:FILE] [--gc-sections|--no-gc-sections] FILE...";

/// Link according to `args` (without the program name).
pub fn run(args: &[String]) -> Result<Linked, Error> {
    // `@file`: arguments from a response file, one per line.
    let mut expanded: Vec<String> = Vec::new();
    for a in args {
        match a.strip_prefix('@') {
            Some(f) => {
                let text = std::fs::read_to_string(f).map_err(|e| Error::new(format!("{f}: {e}")))?;
                expanded.extend(text.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from));
            }
            None => expanded.push(a.clone()),
        }
    }
    let args = &expanded[..];
    let mut reproduce: Option<PathBuf> = None;
    let mut opts = Options::default();
    let mut output = PathBuf::from("a.out");
    let mut libdirs: Vec<PathBuf> = Vec::new();
    // Inputs are either a path or a -l request, kept in command-line order.
    enum Item {
        Path(PathBuf, bool),
        Lib(String, bool),
    }
    let mut items = Vec::new();
    let mut i = 0;
    let mut whole = false;
    let value = |i: &mut usize, flag: &str, inline: &str| -> Result<String, Error> {
        if !inline.is_empty() {
            return Ok(inline.to_string());
        }
        *i += 1;
        args.get(*i).cloned().ok_or_else(|| Error::new(format!("{flag} needs a value")))
    };
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-pie" | "--pie" | "--as-needed" | "--no-as-needed" | "-Bstatic" | "-Bdynamic" | "-O1" | "-O2" | "-O0" | "--strip-debug" | "-s" | "--strip-all" | "--build-id" | "--hash-style=gnu" | "--hash-style=both" | "--hash-style=sysv" | "-Bsymbolic" | "--no-dynamic-linker" | "-static" | "-N" | "-nostdlib" | "--eh-frame-hdr" | "-znorelro" | "-znow" => {}
            "-shared" | "--shared" => opts.shared = true,
            "-E" | "--export-dynamic" => opts.export_dynamic = true,
            "--no-undefined-version" | "--allow-shlib-undefined" | "--no-allow-shlib-undefined" => {}
            "-soname" | "-h" | "--soname" => opts.soname = Some(value(&mut i, "-soname", "")?),
            "-dynamic-linker" | "--dynamic-linker" | "-I" => opts.interp = Some(value(&mut i, "--dynamic-linker", "")?),
            _ if a.starts_with("--reproduce=") => reproduce = Some(PathBuf::from(&a[12..])),
            "--whole-archive" => whole = true,
            "--no-whole-archive" => whole = false,
            "--gc-sections" => opts.gc_sections = true,
            "--no-gc-sections" => opts.gc_sections = false,
            "-z" => {
                i += 1;
                if args.get(i).map(String::as_str) == Some("defs") {
                    opts.no_undefined = true;
                }
            }
            "-flavor" | "-m" => {
                i += 1;
            }
            "-zdefs" | "--no-undefined" => opts.no_undefined = true,
            "--allow-multiple-definition" | "-zmuldefs" => opts.muldefs = true,
            _ if a.starts_with("-o") => output = PathBuf::from(value(&mut i, "-o", &a[2..])?),
            _ if a.starts_with("-e") && !a.starts_with("--") => opts.entry = Some(value(&mut i, "-e", &a[2..])?),
            _ if a.starts_with("--soname=") => opts.soname = Some(a[9..].to_string()),
            _ if a.starts_with("--dynamic-linker=") => opts.interp = Some(a[17..].to_string()),
            _ if a.starts_with("--version-script=") => {
                let text = std::fs::read_to_string(&a[17..]).map_err(|e| Error::new(format!("{}: {e}", &a[17..])))?;
                opts.exports = Some(parse_version_script(&text));
            }
            "-T" | "--script" => {
                let f = value(&mut i, "-T", "")?;
                opts.script = Some(std::fs::read_to_string(&f).map_err(|e| Error::new(format!("{f}: {e}")))?);
            }
            _ if a.starts_with("--script=") || (a.starts_with("-T") && a.len() > 2) => {
                let f = if a.starts_with("--script=") { &a[9..] } else { &a[2..] };
                opts.script = Some(std::fs::read_to_string(f).map_err(|e| Error::new(format!("{f}: {e}")))?);
            }
            _ if a.starts_with("--entry=") => opts.entry = Some(a[8..].to_string()),
            _ if a.starts_with("-L") => libdirs.push(PathBuf::from(value(&mut i, "-L", &a[2..])?)),
            _ if a.starts_with("-l") => items.push(Item::Lib(value(&mut i, "-l", &a[2..])?, whole)),
            _ if a.starts_with('-') && a.len() > 1 => return Err(Error::new(format!("unknown option {a}\n{USAGE}"))),
            _ => items.push(Item::Path(PathBuf::from(a), whole)),
        }
        i += 1;
    }
    if items.is_empty() {
        return Err(Error::new(USAGE));
    }
    let find = |name: &str| -> Result<PathBuf, Error> {
        let file = match name.strip_prefix(':') {
            Some(f) => vec![f.to_string()],
            None => vec![format!("lib{name}.so"), format!("lib{name}.a")],
        };
        libdirs
            .iter()
            .flat_map(|d| file.iter().map(move |f| d.join(f)))
            .find(|p| Path::new(p).is_file())
            .ok_or_else(|| Error::new(format!("cannot find -l{name} in the library path")))
    };
    let mut files: Vec<(String, Vec<u8>, bool)> = Vec::new();
    for it in items {
        let (p, w) = match it {
            Item::Path(p, w) => (p, w),
            Item::Lib(n, w) => (find(&n)?, w),
        };
        let data = std::fs::read(&p).map_err(|e| Error::new(format!("{}: {e}", p.display())))?;
        files.push((p.display().to_string(), data, w));
    }
    if let Some(dir) = &reproduce {
        // Save every object file and a response file that links them (archives stay where
        // they are): `rld @DIR/link.rsp` from DIR reproduces the link.
        std::fs::create_dir_all(dir).map_err(|e| Error::new(format!("{}: {e}", dir.display())))?;
        let mut rsp: Vec<String> = Vec::new();
        for a in args.iter().filter(|a| !a.starts_with("--reproduce=")) {
            let copied = files.iter().find(|(n, d, _)| n == a && !d.starts_with(b"!<arch>\n") && !(d.len() > 18 && d.starts_with(b"\x7fELF") && d[16] == 3));
            match copied {
                Some((n, d, _)) => {
                    let base = Path::new(n).file_name().map(|b| b.to_string_lossy().into_owned()).unwrap_or_else(|| n.clone());
                    std::fs::write(dir.join(&base), d).map_err(|e| Error::new(format!("{base}: {e}")))?;
                    rsp.push(base);
                }
                None => rsp.push(a.clone()),
            }
        }
        std::fs::write(dir.join("link.rsp"), rsp.join("\n") + "\n").map_err(|e| Error::new(format!("link.rsp: {e}")))?;
    }
    let inputs: Vec<Input> = files.iter().map(|(n, d, w)| Input { name: n.clone(), data: d, whole_archive: *w }).collect();
    Ok(Linked { output, image: link(&inputs, &opts)? })
}
