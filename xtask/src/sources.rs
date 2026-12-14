//! Pinned, verified downloads (ADR 0015): `tools/sources.toml` lists every source the build
//! fetches, and this is the one helper that fetches them. `cargo xtask fetch NAME...` (all when no
//! name is given) puts each source in `target/sources` (or `$RUSTOS_SOURCES`) and prints its path;
//! shell scripts use `$(cargo xtask fetch NAME)`.
//!
//! - `url` + `sha256`: downloaded with curl to a temporary name, hashed, and only then renamed into
//!   place. A cached copy is re-hashed every time it is handed out. Any mismatch is fatal.
//! - `git` + `commit`: a fresh repository fetched at exactly that commit (`git` checks the object
//!   ids). Each `[NAME.submodules]` entry must match the superproject's gitlink and is checked out
//!   and its HEAD compared; submodules that are not listed stay uninitialised.
//!
//! `cargo xtask fetch --mirror DIR NAME...` also copies the verified files to `DIR/<URL path>`
//! (a local `file://` mirror for rustup, see tools/docker/Dockerfile).

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{die, root, run};

#[derive(Debug, Default)]
pub struct Source {
    pub name: String,
    pub fields: BTreeMap<String, String>,
    /// (path, commit), in file order.
    pub submodules: Vec<(String, String)>,
}

impl Source {
    pub fn get(&self, k: &str) -> Option<&str> {
        self.fields.get(k).map(String::as_str)
    }
}

/// Parse the restricted TOML of `tools/sources.toml`: `[name]` and `[name.submodules]` headers,
/// `key = "value"` lines with bare or double-quoted keys, `#` comments. Anything else is an error.
pub fn parse(text: &str) -> Result<Vec<Source>, String> {
    fn string(s: &str, line: usize) -> Result<String, String> {
        let s = s.trim();
        let inner = s.strip_prefix('"').and_then(|s| s.strip_suffix('"')).ok_or(format!("line {line}: expected a \"string\""))?;
        if inner.contains('"') || inner.contains('\\') {
            return Err(format!("line {line}: quotes and escapes are not supported"));
        }
        Ok(inner.to_string())
    }
    let mut out: Vec<Source> = Vec::new();
    let mut in_sub = false;
    for (i, raw) in text.lines().enumerate() {
        let line = i + 1;
        let l = raw.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        if let Some(h) = l.strip_prefix('[') {
            let h = h.strip_suffix(']').ok_or(format!("line {line}: bad header"))?;
            if let Some(base) = h.strip_suffix(".submodules") {
                match out.last() {
                    Some(s) if s.name == base => in_sub = true,
                    _ => return Err(format!("line {line}: [{h}] must follow [{base}]")),
                }
            } else {
                if h.is_empty() || !h.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
                    return Err(format!("line {line}: bad section name {h:?}"));
                }
                if out.iter().any(|s| s.name == h) {
                    return Err(format!("line {line}: [{h}] appears twice"));
                }
                out.push(Source { name: h.to_string(), ..Default::default() });
                in_sub = false;
            }
            continue;
        }
        let (k, v) = l.split_once('=').ok_or(format!("line {line}: expected key = \"value\""))?;
        let k = k.trim();
        let key = if k.starts_with('"') { string(k, line)? } else { k.to_string() };
        if key.is_empty() {
            return Err(format!("line {line}: empty key"));
        }
        let val = string(v, line)?;
        let cur = out.last_mut().ok_or(format!("line {line}: key outside a section"))?;
        if in_sub {
            if cur.submodules.iter().any(|(p, _)| *p == key) {
                return Err(format!("line {line}: submodule {key} twice"));
            }
            cur.submodules.push((key, val));
        } else if cur.fields.insert(key.clone(), val).is_some() {
            return Err(format!("line {line}: {key} twice"));
        }
    }
    for s in &out {
        let file = s.get("url").is_some() as u8 + s.get("sha256").is_some() as u8;
        let repo = s.get("git").is_some() as u8 + s.get("commit").is_some() as u8;
        match (file, repo) {
            (2, 0) if is_hex(s.get("sha256").unwrap(), 64) && s.submodules.is_empty() => {}
            (0, 2) if is_hex(s.get("commit").unwrap(), 40) && s.submodules.iter().all(|(_, c)| is_hex(c, 40)) => {}
            _ => return Err(format!("[{}]: needs url + sha256 (64 hex digits) or git + commit (40 hex digits)", s.name)),
        }
    }
    Ok(out)
}

fn is_hex(s: &str, n: usize) -> bool {
    s.len() == n && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// SHA-256 of a file, streamed.
pub fn sha256_file(p: &Path) -> String {
    let mut f = fs::File::open(p).unwrap_or_else(|e| die(&format!("{}: {e}", p.display())));
    let mut h = accounts::Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).unwrap_or_else(|e| die(&format!("{}: {e}", p.display())));
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    hex(&h.finish())
}

pub fn manifest() -> Vec<Source> {
    let p = root().join("tools/sources.toml");
    let text = fs::read_to_string(&p).unwrap_or_else(|e| die(&format!("{}: {e}", p.display())));
    parse(&text).unwrap_or_else(|e| die(&format!("{}: {e}", p.display())))
}

pub fn lookup(name: &str) -> Source {
    manifest().into_iter().find(|s| s.name == name).unwrap_or_else(|| die(&format!("no source [{name}] in tools/sources.toml")))
}

pub fn dir() -> PathBuf {
    std::env::var_os("RUSTOS_SOURCES").map(PathBuf::from).unwrap_or_else(|| root().join("target/sources"))
}

/// The path a source is (or will be) stored at.
fn dest(s: &Source) -> PathBuf {
    match s.get("url") {
        Some(u) => dir().join(u.rsplit('/').next().unwrap()),
        None => dir().join(&s.name),
    }
}

/// Fetch (or re-verify the cached copy of) one source; returns its path.
pub fn fetch(name: &str) -> PathBuf {
    let s = lookup(name);
    fs::create_dir_all(dir()).unwrap();
    if s.get("url").is_some() { fetch_file(&s) } else { fetch_git(&s) }
}

fn fetch_file(s: &Source) -> PathBuf {
    let (url, want) = (s.get("url").unwrap(), s.get("sha256").unwrap());
    let out = dest(s);
    if out.exists() {
        let have = sha256_file(&out);
        if have != want {
            die(&format!("[{}] cached file {} has sha256 {have}, tools/sources.toml pins {want}: delete it to download again", s.name, out.display()));
        }
        return out;
    }
    if !url.starts_with("https://") {
        die(&format!("[{}]: only https:// URLs are allowed", s.name));
    }
    let part = PathBuf::from(format!("{}.part", out.display()));
    let _ = fs::remove_file(&part);
    eprintln!("xtask: fetch {url}");
    // Every error is retried (CDNs drop long HTTP/2 transfers now and then); the hash check below
    // is what decides whether the result is used.
    run(Command::new("curl")
        .args(["-fL", "--proto", "=https", "--tlsv1.2", "--retry", "5", "--retry-all-errors", "--retry-delay", "3", "-sS", "-o"])
        .arg(&part)
        .arg(url));
    let have = sha256_file(&part);
    if have != want {
        let _ = fs::remove_file(&part);
        die(&format!("[{}] {url}: sha256 {have}, tools/sources.toml pins {want} (download removed)", s.name));
    }
    fs::rename(&part, &out).unwrap();
    out
}

fn git_out(dir: &Path, args: &[&str]) -> String {
    let o = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap_or_else(|e| die(&format!("git: {e}")));
    if !o.status.success() {
        die(&format!("git {args:?} in {} failed: {}", dir.display(), String::from_utf8_lossy(&o.stderr).trim()));
    }
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

/// Check a checkout against the pins; `Err` names the first difference.
fn verify_git(s: &Source, repo: &Path) -> Result<(), String> {
    let commit = s.get("commit").unwrap();
    let head = git_out(repo, &["rev-parse", "HEAD"]);
    if head != commit {
        return Err(format!("HEAD is {head}, pinned {commit}"));
    }
    for (path, pin) in &s.submodules {
        // The superproject records the submodule commit (a gitlink): the pin must agree with it.
        let tree = git_out(repo, &["ls-tree", "HEAD", "--", path]);
        let link = tree.split_whitespace().nth(2).unwrap_or("");
        if !tree.starts_with("160000 commit ") || link != pin {
            return Err(format!("submodule {path}: superproject records {tree:?}, pinned {pin}"));
        }
        let sub = repo.join(path);
        if !sub.join(".git").exists() {
            return Err(format!("submodule {path} is not checked out"));
        }
        let h = git_out(&sub, &["rev-parse", "HEAD"]);
        if h != *pin {
            return Err(format!("submodule {path} HEAD is {h}, pinned {pin}"));
        }
    }
    // No local modifications anywhere (the sources must be exactly the pinned ones).
    let dirty = git_out(repo, &["status", "--porcelain", "--ignore-submodules=none"]);
    if !dirty.is_empty() {
        return Err(format!("modified checkout:\n{dirty}"));
    }
    Ok(())
}

fn fetch_git(s: &Source) -> PathBuf {
    let (url, commit) = (s.get("git").unwrap(), s.get("commit").unwrap());
    let out = dest(s);
    if out.join(".git").exists() {
        return match verify_git(s, &out) {
            Ok(()) => out,
            Err(e) => die(&format!("[{}] {}: {e}; delete it to fetch again", s.name, out.display())),
        };
    }
    if !url.starts_with("https://") {
        die(&format!("[{}]: only https:// URLs are allowed", s.name));
    }
    let tmp = PathBuf::from(format!("{}.part", out.display()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    eprintln!("xtask: fetch {url} at {commit}");
    let g = |args: &[&str]| run(Command::new("git").arg("-C").arg(&tmp).args(args));
    g(&["init", "-q"]);
    g(&["remote", "add", "origin", url]);
    match s.get("sparse") {
        // Only these directories (and the files of the top one) of a repository too big to
        // check out whole: fetch without file contents, which the checkout then asks for.
        Some(dirs) => {
            let mut set = vec!["sparse-checkout", "set", "--cone"];
            set.extend(dirs.split_whitespace());
            g(&set);
            g(&["-c", "protocol.version=2", "fetch", "-q", "--depth", "1", "--filter=blob:none", "origin", commit]);
        }
        None => g(&["-c", "protocol.version=2", "fetch", "-q", "--depth", "1", "origin", commit]),
    }
    g(&["-c", "advice.detachedHead=false", "checkout", "-q", "--detach", "FETCH_HEAD"]);
    for (path, _) in &s.submodules {
        // Only the listed submodules, at the superproject's gitlinks (checked against the pins below).
        g(&["-c", "protocol.file.allow=never", "submodule", "update", "-q", "--init", "--depth", "1", "--", path]);
    }
    if let Err(e) = verify_git(s, &tmp) {
        let _ = fs::remove_dir_all(&tmp);
        die(&format!("[{}] {url}: {e} (checkout removed)", s.name));
    }
    fs::rename(&tmp, &out).unwrap();
    out
}

/// `cargo xtask fetch [--mirror DIR] [NAME...]`.
pub fn main(args: &[String]) {
    let mut mirror: Option<PathBuf> = None;
    let mut names: Vec<String> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--mirror" => mirror = Some(PathBuf::from(it.next().unwrap_or_else(|| die("--mirror takes a directory")))),
            "--list" => {
                for s in manifest() {
                    println!("{}", s.name);
                }
                return;
            }
            n => names.push(n.to_string()),
        }
    }
    if names.is_empty() {
        names = manifest().into_iter().map(|s| s.name).collect();
    }
    let single = names.len() == 1;
    for n in &names {
        let p = fetch(n);
        if let Some(m) = &mirror {
            let s = lookup(n);
            let url = s.get("url").unwrap_or_else(|| die(&format!("--mirror: [{n}] is not a file")));
            let rel = url.split_once("://").and_then(|(_, r)| r.split_once('/')).map(|(_, p)| p).unwrap();
            let to = m.join(rel);
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            fs::copy(&p, &to).unwrap_or_else(|e| die(&format!("{}: {e}", to.display())));
        }
        if single {
            println!("{}", p.display());
        } else {
            println!("{n} {}", p.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "0000000000000000000000000000000000000000000000000000000000000000";
    const C: &str = "1111111111111111111111111111111111111111";

    #[test]
    fn parses_both_kinds() {
        let t = format!("# c\n[a]\nurl = \"https://x/y.tar\"\nsha256 = \"{A}\"\n\n[b]\ngit = \"https://g\"\ncommit = \"{C}\"\n[b.submodules]\n\"p/q\" = \"{C}\"\n");
        let v = parse(&t).unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].get("url"), Some("https://x/y.tar"));
        assert_eq!(v[1].submodules, vec![("p/q".to_string(), C.to_string())]);
    }

    #[test]
    fn rejects_bad_pins() {
        assert!(parse("[a]\nurl = \"https://x\"\nsha256 = \"abc\"\n").is_err());
        assert!(parse(&format!("[a]\nurl = \"https://x\"\n")).is_err());
        assert!(parse(&format!("[a]\ngit = \"https://x\"\ncommit = \"{C}\"\nsha256 = \"{A}\"\n")).is_err());
        assert!(parse(&format!("[a]\nurl = \"https://x\"\nsha256 = \"{}\"\n", A.to_uppercase().replace('0', "A"))).is_err());
        assert!(parse(&format!("[b.submodules]\n\"p\" = \"{C}\"\n")).is_err());
        assert!(parse(&format!("[a]\nurl = \"https://x\"\nurl = \"https://y\"\nsha256 = \"{A}\"\n")).is_err());
    }

    #[test]
    fn the_real_manifest_parses() {
        let v = manifest();
        assert!(v.iter().any(|s| s.name == "rustc-src"));
        assert!(v.iter().any(|s| s.name == "edk2" && !s.submodules.is_empty()));
    }

    #[test]
    fn sha256_known_answer() {
        let d = std::env::temp_dir().join(format!("xtask-sha-{}", std::process::id()));
        fs::write(&d, b"abc").unwrap();
        assert_eq!(sha256_file(&d), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let _ = fs::remove_file(&d);
    }
}
