//! Upstream source modifications as reviewable patch files (ADR 0015).
//!
//! `patches/<component>/` holds:
//! - `series`: the patch files in the order they apply (`patch -p1`, a/ b/ prefixes);
//! - `SHA256SUMS`: one line per file the series touches, `<pristine> <patched> <path>` (a hash or
//!   `-` for "does not exist"), so a different upstream file is refused before patching and a
//!   wrongly applied patch is caught after;
//! - `overlays` (optional): `<dest> <repo path>` lines; whole files (or directory trees) of this
//!   repository copied into the tree after patching. They add files and never replace upstream
//!   ones (the project's own code lives in the repo, not inside patches).
//!
//! Components: `rust-std` (applied to a copy of the toolchain's rust-src `library/` by
//! `stdport::setup`) and `rustc` (applied to the unpacked rustc source by tools/rustc/prepare.sh).
//! `tools/patches/mkpatch.sh` makes a patch from two trees and `cargo xtask patch-sums` refreshes
//! the checksums.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::sources::sha256_file;
use crate::{die, root};

fn comp_dir(component: &str) -> PathBuf {
    root().join("patches").join(component)
}

fn lines(p: &Path) -> Vec<String> {
    match fs::read_to_string(p) {
        Ok(t) => t.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(String::from).collect(),
        Err(_) => Vec::new(),
    }
}

pub fn series(component: &str) -> Vec<PathBuf> {
    let d = comp_dir(component);
    let s = lines(&d.join("series"));
    if s.is_empty() {
        die(&format!("{}: empty or missing series", d.display()));
    }
    s.into_iter().map(|n| d.join(n)).collect()
}

/// Paths a patch file creates or modifies (its `+++ b/...` lines).
fn touched(patch: &Path) -> Vec<String> {
    let text = fs::read_to_string(patch).unwrap_or_else(|e| die(&format!("{}: {e}", patch.display())));
    text.lines()
        .filter_map(|l| l.strip_prefix("+++ b/"))
        .map(|p| p.split('\t').next().unwrap().to_string())
        .collect()
}

fn all_touched(component: &str) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    for p in series(component) {
        for t in touched(&p) {
            set.insert(t);
        }
    }
    set
}

struct Sum {
    before: Option<String>,
    after: Option<String>,
    path: String,
}

fn sums(component: &str) -> Vec<Sum> {
    let f = comp_dir(component).join("SHA256SUMS");
    let opt = |s: &str| if s == "-" { None } else { Some(s.to_string()) };
    lines(&f)
        .iter()
        .map(|l| {
            let mut it = l.splitn(3, ' ');
            match (it.next(), it.next(), it.next()) {
                (Some(b), Some(a), Some(p)) => Sum { before: opt(b), after: opt(a), path: p.to_string() },
                _ => die(&format!("{}: bad line {l:?}", f.display())),
            }
        })
        .collect()
}

fn hash_or_absent(p: &Path) -> Option<String> {
    p.is_file().then(|| sha256_file(p))
}

/// Apply `patches/<component>` to `tree` (a pristine upstream tree), with every check.
pub fn apply(component: &str, tree: &Path) {
    let sums = sums(component);
    let listed: BTreeSet<String> = sums.iter().map(|s| s.path.clone()).collect();
    let touched = all_touched(component);
    if listed != touched {
        let missing: Vec<_> = touched.difference(&listed).collect();
        let extra: Vec<_> = listed.difference(&touched).collect();
        die(&format!("patches/{component}/SHA256SUMS does not match the series (not listed: {missing:?}; not patched: {extra:?}); run `cargo xtask patch-sums {component} PRISTINE PATCHED`"));
    }
    for s in &sums {
        let have = hash_or_absent(&tree.join(&s.path));
        if have != s.before {
            die(&format!(
                "{component}: {} is not the pristine upstream file (sha256 {}, expected {}): wrong source version, or the tree was patched already",
                s.path,
                have.as_deref().unwrap_or("-"),
                s.before.as_deref().unwrap_or("-")
            ));
        }
    }
    for p in series(component) {
        let st = Command::new("patch")
            .args(["-p1", "-s", "-f", "-N", "--no-backup-if-mismatch", "--reject-file=-", "-d"])
            .arg(tree)
            .arg("-i")
            .arg(&p)
            .status()
            .unwrap_or_else(|e| die(&format!("patch: {e}")));
        if !st.success() {
            die(&format!("{}: does not apply to {}", p.display(), tree.display()));
        }
    }
    for s in &sums {
        let have = hash_or_absent(&tree.join(&s.path));
        if have != s.after {
            die(&format!("{component}: {} after patching has sha256 {}, expected {}", s.path, have.as_deref().unwrap_or("-"), s.after.as_deref().unwrap_or("-")));
        }
    }
    for l in lines(&comp_dir(component).join("overlays")) {
        let (dest, src) = l.split_once(' ').unwrap_or_else(|| die(&format!("patches/{component}/overlays: bad line {l:?}")));
        overlay(&root().join(src.trim()), &tree.join(dest.trim()));
    }
    eprintln!("xtask: applied patches/{component} ({} files patched) to {}", sums.len(), tree.display());
}

/// Copy `src` (file or tree) to `dst`, refusing to replace anything that exists.
fn overlay(src: &Path, dst: &Path) {
    if src.is_dir() {
        fs::create_dir_all(dst).unwrap();
        let mut es: Vec<_> = fs::read_dir(src).unwrap().flatten().collect();
        es.sort_by_key(|e| e.file_name());
        for e in es {
            overlay(&e.path(), &dst.join(e.file_name()));
        }
    } else {
        if dst.exists() {
            die(&format!("overlay {} would replace the upstream file {}", src.display(), dst.display()));
        }
        fs::create_dir_all(dst.parent().unwrap()).unwrap();
        fs::copy(src, dst).unwrap_or_else(|e| die(&format!("{}: {e}", src.display())));
    }
}

/// A fingerprint of a component's patch set (series, checksums, patches, overlay sources), for
/// stamps that must change when the patches do.
pub fn fingerprint(component: &str, h: &mut std::collections::hash_map::DefaultHasher) {
    use std::hash::Hash;
    let d = comp_dir(component);
    for f in ["series", "SHA256SUMS", "overlays"] {
        fs::read(d.join(f)).unwrap_or_default().hash(h);
    }
    for p in series(component) {
        fs::read(&p).unwrap().hash(h);
    }
    for l in lines(&d.join("overlays")) {
        if let Some((_, src)) = l.split_once(' ') {
            let p = root().join(src.trim());
            if p.is_dir() {
                crate::stdport::hash_tree(&p, h);
            } else {
                fs::read(&p).unwrap_or_default().hash(h);
            }
        }
    }
}

/// `cargo xtask patch-sums COMPONENT PRISTINE PATCHED`: rewrite `SHA256SUMS` from a pristine tree
/// and a tree with the series applied (maintainers, after changing a patch).
pub fn write_sums(component: &str, pristine: &Path, patched: &Path) {
    let mut out = String::from("# <pristine sha256> <patched sha256> <path>  (`-`: no such file); cargo xtask patch-sums\n");
    for p in all_touched(component) {
        let b = hash_or_absent(&pristine.join(&p));
        let a = hash_or_absent(&patched.join(&p));
        out.push_str(&format!("{} {} {p}\n", b.as_deref().unwrap_or("-"), a.as_deref().unwrap_or("-")));
    }
    fs::write(comp_dir(component).join("SHA256SUMS"), out).unwrap();
}

/// `cargo xtask patch COMPONENT TREE`: apply to a tree (used by the shell scripts).
pub fn main(args: &[String]) {
    match args {
        [c, t] => apply(c, Path::new(t)),
        _ => die("usage: cargo xtask patch COMPONENT TREE"),
    }
}
