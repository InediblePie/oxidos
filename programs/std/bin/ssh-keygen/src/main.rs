//! `ssh-keygen [-t ed25519] [-f FILE] [-N ''] [-C COMMENT] [-q]`, `ssh-keygen -l -f FILE`,
//! `ssh-keygen -y -f FILE`: make Ed25519 key pairs in the OpenSSH file format (so that
//! OpenSSH's `ssh` can use them too), show fingerprints, and print the public key of a private
//! one. Keys are not protected by a passphrase (an empty `-N` is the only one accepted).
use ssh::keys;
use std::io::Write;
use std::os::rustos::fs::chmod;

const USAGE: &str = "usage: ssh-keygen [-t ed25519] [-f FILE] [-N ''] [-C COMMENT] [-q] | -l -f FILE | -y -f FILE";

fn default_file() -> String {
    format!("{}/.ssh/id_ed25519", std::env::var("HOME").unwrap_or_else(|_| "/root".into()))
}

fn read_text(path: &str) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| utils::fail("ssh-keygen", &format!("{path}: {}", utils::msg(&e))))
}

/// The key in `path`: a private key file, or else a public key line.
fn load_public(path: &str) -> ([u8; 32], String) {
    let text = read_text(path);
    if let Some(found) = text.lines().find_map(keys::parse_public_line) {
        return found;
    }
    match keys::parse_private(&text) {
        Ok((seed, comment)) => (ed25519_dalek::SigningKey::from_bytes(&seed).verifying_key().to_bytes(), comment),
        Err(e) => utils::fail("ssh-keygen", &format!("{path}: {e}")),
    }
}

fn main() {
    let opts = utils::Opts::parse("ssh-keygen", &["t", "f", "N", "C", "b"]);
    if !opts.rest.is_empty() {
        utils::usage_error("ssh-keygen", USAGE);
    }
    if let Some(t) = opts.value(&["t"])
        && t != "ed25519"
    {
        utils::fail("ssh-keygen", &format!("{t} keys are not supported (only ed25519)"));
    }
    let file = opts.value(&["f"]).map(String::from).unwrap_or_else(default_file);
    if opts.has(&["l"]) || opts.has(&["y"]) {
        let public = if std::path::Path::new(&format!("{file}.pub")).exists() && keys::parse_private(&read_text(&file)).is_ok() && opts.has(&["l"]) { format!("{file}.pub") } else { file };
        let (key, comment) = load_public(&public);
        if opts.has(&["y"]) {
            println!("{}", keys::public_line(&key, &comment));
        } else {
            println!("256 {} {comment} (ED25519)", keys::fingerprint(&keys::public_blob(&key)));
        }
        return;
    }
    if opts.value(&["N"]).is_some_and(|p| !p.is_empty()) {
        utils::fail("ssh-keygen", "passphrases are not supported: keys are stored unencrypted (leave out -N, or use -N '')");
    }
    if std::path::Path::new(&file).exists() {
        utils::fail("ssh-keygen", &format!("{file} already exists (remove it first)"));
    }
    if let Some(dir) = std::path::Path::new(&file).parent().filter(|d| !d.as_os_str().is_empty()) {
        if !dir.exists() {
            std::fs::create_dir_all(dir).unwrap_or_else(|e| utils::fail("ssh-keygen", &format!("{}: {}", dir.display(), utils::msg(&e))));
            let _ = chmod(dir, 0o700);
        }
    }
    let comment = opts.value(&["C"]).map(String::from).unwrap_or_else(|| {
        let user = utils::users().into_iter().find(|u| u.uid == std::os::rustos::process::getuid()).map_or_else(|| "root".to_string(), |u| u.name);
        format!("{user}@{}", utils::hostname())
    });
    let seed: [u8; 32] = utils::random_bytes(32).try_into().expect("32 bytes");
    let check = u32::from_le_bytes(utils::random_bytes(4).try_into().expect("4 bytes"));
    let write = |path: &str, text: &str, mode: u32| {
        let mut f = std::fs::File::create(path).unwrap_or_else(|e| utils::fail("ssh-keygen", &format!("{path}: {}", utils::msg(&e))));
        // Restrict the mode before the secret is in the file.
        let _ = chmod(path, mode);
        f.write_all(text.as_bytes()).unwrap_or_else(|e| utils::fail("ssh-keygen", &format!("{path}: {}", utils::msg(&e))));
    };
    write(&file, &keys::encode_private(&seed, &comment, check), 0o600);
    let public = ed25519_dalek::SigningKey::from_bytes(&seed).verifying_key().to_bytes();
    write(&format!("{file}.pub"), &format!("{}\n", keys::public_line(&public, &comment)), 0o644);
    if !opts.has(&["q"]) {
        println!("Your identification has been saved in {file}");
        println!("Your public key has been saved in {file}.pub");
        println!("The key fingerprint is:\n{} {comment}", keys::fingerprint(&keys::public_blob(&public)));
    }
}
