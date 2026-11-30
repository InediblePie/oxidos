//! The packages that put files into the OS image (`programs/README.md`, ADR 0016): the programs
//! and libraries under `programs/`, and the test programs under `user/` and `userstd/`.
//!
//! Nothing here lists them. Cargo says which packages a workspace has (`cargo metadata`) and what
//! each builds; a binary goes to `/bin/NAME`, a `cdylib` to `/lib/libNAME.so`, and an ordinary
//! Rust library only into whatever depends on it. A package can ask for a file mode and for more
//! names in its manifest:
//!
//! ```toml
//! [package.metadata.rustos]
//! mode = "4755"                  # set-user-id
//! links = ["sudo", "passwd"]     # symlinks to the installed file, in the same directory
//! ```

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::json::Json;
use crate::{die, root, stdport};

/// The workspace of the OS's `std` programs and libraries.
pub const STD_WORKSPACE: &str = "programs/std";
/// The `no_std` programs and libraries (members of the root workspace).
pub const NOSTD_DIR: &str = "programs/nostd";

/// One file for the image.
#[derive(Debug, PartialEq)]
pub struct Artifact {
    /// Where it goes, relative to the root: `bin/ls`, `lib/libfoo.so`.
    pub dest: String,
    /// The built file on the host.
    pub src: PathBuf,
    /// The file mode in the image (`None`: the built file's).
    pub mode: Option<u32>,
    /// Other names in the same directory, as symlinks to this file.
    pub links: Vec<String>,
}

impl Artifact {
    pub fn new(dest: String, src: PathBuf) -> Artifact {
        Artifact { dest, src, mode: None, links: Vec::new() }
    }

    /// The directory in the image: `bin`, `lib`.
    fn dir(&self) -> &str {
        self.dest.rsplit_once('/').map_or("", |(d, _)| d)
    }

    /// The file name in the image.
    pub fn name(&self) -> &str {
        self.dest.rsplit('/').next().unwrap_or(&self.dest)
    }
}

/// What xtask needs to know about a cargo package.
#[derive(Debug, PartialEq)]
pub struct Package {
    pub name: String,
    /// The directory of its `Cargo.toml`.
    pub dir: PathBuf,
    /// Names of its binaries.
    pub bins: Vec<String>,
    /// Name of its shared library (`libNAME.so`), if it is a `cdylib`.
    pub shared_lib: Option<String>,
    mode: Option<u32>,
    links: Vec<String>,
}

impl Package {
    /// The files this package installs, given the directory cargo built them into.
    pub fn artifacts(&self, out: &Path) -> Vec<Artifact> {
        let bins = self.bins.iter().map(|b| (format!("bin/{b}"), out.join(b)));
        let lib = self.shared_lib.iter().map(|l| (format!("lib/lib{l}.so"), out.join(format!("lib{l}.so"))));
        bins.chain(lib).map(|(dest, src)| Artifact { dest, src, mode: self.mode, links: self.links.clone() }).collect()
    }

    /// From one element of `cargo metadata`'s `packages` array.
    fn parse(p: &Json) -> Result<Package, String> {
        let name = p.get("name").and_then(Json::str).ok_or("package without a name")?.to_string();
        let err = |m: &str| format!("package {name}: {m}");
        let manifest = p.get("manifest_path").and_then(Json::str).ok_or_else(|| err("no manifest_path"))?;
        let dir = Path::new(manifest).parent().ok_or_else(|| err("bad manifest_path"))?.to_path_buf();
        let mut bins = Vec::new();
        let mut shared_lib = None;
        for t in p.get("targets").and_then(Json::array).ok_or_else(|| err("no targets"))? {
            let target = t.get("name").and_then(Json::str).ok_or_else(|| err("target without a name"))?;
            let kinds: Vec<&str> = t.get("kind").and_then(Json::array).into_iter().flatten().filter_map(Json::str).collect();
            if kinds.contains(&"bin") {
                bins.push(target.to_string());
            } else if kinds.contains(&"cdylib") {
                shared_lib = Some(target.replace('-', "_"));
            } else if let Some(k) = kinds.iter().find(|k| matches!(**k, "staticlib" | "dylib")) {
                return Err(err(&format!("crate type {k} is not installed into the image; use cdylib (a shared library in /lib) or a plain Rust library")));
            }
        }
        let (mut mode, mut links) = (None, Vec::new());
        if let Some(meta) = p.get("metadata").and_then(|m| m.get("rustos")) {
            let entries = meta.object().ok_or_else(|| err("[package.metadata.rustos] must be a table"))?;
            for (key, v) in entries {
                match key.as_str() {
                    "mode" => {
                        let m = v.str().and_then(|s| u32::from_str_radix(s, 8).ok()).filter(|m| *m <= 0o7777);
                        mode = Some(m.ok_or_else(|| err("metadata.rustos.mode must be an octal string such as \"4755\""))?);
                    }
                    "links" => {
                        let bad = || err("metadata.rustos.links must be an array of file names");
                        for l in v.array().ok_or_else(bad)? {
                            let l = l.str().filter(|l| !l.is_empty() && !l.contains('/') && !l.starts_with('.')).ok_or_else(bad)?;
                            links.push(l.to_string());
                        }
                    }
                    other => return Err(err(&format!("unknown key metadata.rustos.{other} (known: mode, links)"))),
                }
            }
            if bins.len() + usize::from(shared_lib.is_some()) != 1 {
                return Err(err("[package.metadata.rustos] needs a package that installs exactly one file"));
            }
        }
        Ok(Package { name, dir, bins, shared_lib, mode, links })
    }
}

/// The packages of the workspace in `workspace` (relative to the repository) that `wanted`
/// accepts by directory and name, sorted by directory. Only those are checked: other members of
/// the workspace (the kernel, the dynamic loader, ...) may be of kinds that are not installed.
pub fn packages(workspace: &str, wanted: impl Fn(&Path, &str) -> bool) -> Vec<Package> {
    let manifest = root().join(workspace).join("Cargo.toml");
    let out = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .current_dir(root())
        .args(["metadata", "--format-version", "1", "--no-deps", "--offline", "--manifest-path"])
        .arg(&manifest)
        .output()
        .unwrap_or_else(|e| die(&format!("cargo metadata: {e}")));
    if !out.status.success() {
        die(&format!("cargo metadata for {} failed:\n{}", manifest.display(), String::from_utf8_lossy(&out.stderr)));
    }
    let json = Json::parse(&String::from_utf8_lossy(&out.stdout)).unwrap_or_else(|e| die(&format!("cargo metadata: {e}")));
    let mut found: Vec<Package> = json
        .get("packages")
        .and_then(Json::array)
        .unwrap_or_else(|| die("cargo metadata: no packages"))
        .iter()
        .filter(|p| {
            let dir = p.get("manifest_path").and_then(Json::str).and_then(|m| Path::new(m).parent());
            let name = p.get("name").and_then(Json::str);
            dir.zip(name).is_some_and(|(d, n)| wanted(d, n))
        })
        .map(|p| Package::parse(p).unwrap_or_else(|e| die(&e)))
        .collect();
    found.sort_by(|a, b| a.dir.cmp(&b.dir));
    found
}

/// Build every package of a `std` workspace for rust_os, into `target/<target_name>`. `libdir`
/// holds `ld-rustos.so`, for the programs that link dynamically.
pub fn build_std(workspace: &str, target_name: &str, libdir: &Path) -> Vec<Artifact> {
    // First, so that a bad manifest is reported before the long build.
    let pkgs = packages(workspace, |_, _| true);
    let out = stdport::build_workspace(&root().join(workspace), &root().join("target").join(target_name), libdir);
    pkgs.iter().flat_map(|p| p.artifacts(&out)).collect()
}

/// What a directory of the dynamic-linking build (`build_dynamic`) holds for the image: the
/// shared objects of `lib/` and every program of `bin/`.
pub fn scan_dynamic(dynout: &Path) -> Vec<Artifact> {
    let mut found = Vec::new();
    for dir in ["lib", "bin"] {
        let mut files: Vec<PathBuf> = fs::read_dir(dynout.join(dir)).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
        files.sort();
        for f in files {
            // `lib/` also holds link inputs (libc.a, crt1.o), which only test images carry.
            if dir == "bin" || f.extension().is_some_and(|x| x == "so") {
                let name = f.file_name().unwrap().to_string_lossy().into_owned();
                found.push(Artifact::new(format!("{dir}/{name}"), f));
            }
        }
    }
    found
}

/// The first name (a file or one of its links) that two of `artifacts` want, with both sources.
fn clash<'a>(artifacts: impl IntoIterator<Item = &'a Artifact>) -> Option<(String, &'a Path, &'a Path)> {
    // Name in the image -> the file it comes from.
    let mut taken: BTreeMap<String, &Path> = BTreeMap::new();
    for a in artifacts {
        for n in std::iter::once(a.dest.clone()).chain(a.links.iter().map(|l| format!("{}/{l}", a.dir()))) {
            if let Some(first) = taken.insert(n.clone(), &a.src) {
                return Some((n, first, &a.src));
            }
        }
    }
    None
}

/// Stop the build if two files want one name in the image.
pub fn check_names<'a>(artifacts: impl IntoIterator<Item = &'a Artifact>) {
    if let Some((name, first, second)) = clash(artifacts) {
        die(&format!("two files want to be /{name}: {} and {}", first.display(), second.display()));
    }
}

/// Copy `artifacts` (names checked by `check_names`) into the staged tree `stage`.
pub fn install(stage: &Path, artifacts: &[Artifact]) {
    for a in artifacts {
        let dir = a.dir();
        for n in std::iter::once(a.dest.clone()).chain(a.links.iter().map(|l| format!("{dir}/{l}"))) {
            // Copying over a link would overwrite what it points to.
            if fs::symlink_metadata(stage.join(&n)).is_ok() {
                die(&format!("/{n} ({}) is already in the image, from rootfs/", a.src.display()));
            }
        }
        let dest = stage.join(&a.dest);
        fs::create_dir_all(stage.join(dir)).unwrap();
        fs::copy(&a.src, &dest).unwrap_or_else(|e| die(&format!("{}: {e}", a.src.display())));
        if let Some(mode) = a.mode {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dest, fs::Permissions::from_mode(mode)).unwrap();
        }
        for l in &a.links {
            std::os::unix::fs::symlink(a.name(), stage.join(dir).join(l)).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn parse(targets: &str, metadata: &str) -> Result<Package, String> {
        let text = format!(r#"{{"name":"p","manifest_path":"/r/programs/std/bin/p/Cargo.toml","targets":[{targets}],"metadata":{metadata}}}"#);
        Package::parse(&Json::parse(&text).unwrap())
    }

    const BIN: &str = r#"{"name":"p","kind":["bin"]}"#;

    #[test]
    fn binaries_libraries_and_metadata() {
        let p = parse(BIN, r#"{"rustos":{"mode":"4755","links":["sudo"]}}"#).unwrap();
        let a = p.artifacts(Path::new("/out"));
        assert_eq!(a, vec![Artifact { dest: "bin/p".into(), src: "/out/p".into(), mode: Some(0o4755), links: vec!["sudo".into()] }]);
        assert_eq!(p.dir, Path::new("/r/programs/std/bin/p"));

        // A cdylib is installed; a plain library and a build script are not.
        let p = parse(r#"{"name":"my-lib","kind":["cdylib","rlib"]},{"name":"build-script-build","kind":["custom-build"]}"#, "null").unwrap();
        assert_eq!(p.artifacts(Path::new("/out")), vec![Artifact::new("lib/libmy_lib.so".into(), "/out/libmy_lib.so".into())]);
        let p = parse(r#"{"name":"p","kind":["lib"]}"#, "null").unwrap();
        assert!(p.artifacts(Path::new("/out")).is_empty());
        // Other tools' metadata is not ours to check.
        assert!(parse(BIN, r#"{"docs":{}}"#).is_ok());
    }

    #[test]
    fn mistakes_are_reported() {
        assert!(parse(r#"{"name":"p","kind":["staticlib"]}"#, "null").unwrap_err().contains("staticlib"));
        assert!(parse(BIN, r#"{"rustos":{"link":["a"]}}"#).unwrap_err().contains("unknown key"));
        assert!(parse(BIN, r#"{"rustos":{"mode":"rwx"}}"#).unwrap_err().contains("octal"));
        assert!(parse(BIN, r#"{"rustos":{"mode":"17777"}}"#).unwrap_err().contains("octal"));
        assert!(parse(BIN, r#"{"rustos":{"links":["../x"]}}"#).unwrap_err().contains("file names"));
        let two = format!(r#"{BIN},{{"name":"q","kind":["bin"]}}"#);
        assert!(parse(&two, r#"{"rustos":{"mode":"755"}}"#).unwrap_err().contains("exactly one"));
    }

    #[test]
    fn clashing_names_are_found() {
        let file = |dest: &str, src: &str| Artifact::new(dest.into(), src.into());
        assert!(clash(&[file("bin/a", "1"), file("lib/a", "2")]).is_none());
        let twice = [file("bin/a", "1"), file("bin/a", "2")];
        assert_eq!(clash(&twice), Some(("bin/a".to_string(), Path::new("1"), Path::new("2"))));
        let mut linked = file("bin/b", "2");
        linked.links.push("a".into());
        assert!(clash(&[file("bin/a", "1"), linked]).is_some());
    }

    #[test]
    fn install_places_files_modes_and_links() {
        let d = std::env::temp_dir().join(format!("xtask-programs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("built"), b"program").unwrap();
        let stage = d.join("stage");
        let a = Artifact { dest: "bin/su".into(), src: d.join("built"), mode: Some(0o4755), links: vec!["sudo".into()] };
        install(&stage, &[a]);
        assert_eq!(fs::read(stage.join("bin/sudo")).unwrap(), b"program");
        assert_eq!(fs::read_link(stage.join("bin/sudo")).unwrap(), Path::new("su"));
        assert_eq!(fs::metadata(stage.join("bin/su")).unwrap().permissions().mode() & 0o7777, 0o4755);
        fs::remove_dir_all(&d).unwrap();
    }
}
