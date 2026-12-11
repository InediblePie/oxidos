#![cfg_attr(not(test), no_std)]
//! Service definitions for `serviced` and `service` (ADR 0020).
//!
//! A service is a file `/etc/service.d/NAME.service` of `key = value` lines; the names of the
//! services to start at boot are the lines of `/etc/service.d/enabled`.

extern crate alloc;
use alloc::{format, string::String, vec::Vec};

/// Where definitions live.
pub const DIR: &str = "/etc/service.d";
/// The services started at boot.
pub const ENABLED: &str = "/etc/service.d/enabled";
/// Runtime state: `serviced`'s pid, requests, replies and per-service status.
pub const RUN: &str = "/run/service";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Restart {
    /// Run once.
    No,
    /// Start again when it exits with a failure.
    OnFailure,
    Always,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unit {
    pub description: String,
    /// Program path and arguments. The program runs in the foreground (it must not fork away).
    pub exec: Vec<String>,
    pub restart: Restart,
}

/// A service name: letters, digits, `-` and `_` (it is used as a file name).
pub fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 32 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Split a command line at blanks; double quotes keep blanks in a word.
fn split_words(line: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quoted = false;
    for c in line.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                word.get_or_insert_default();
            }
            c if c.is_ascii_whitespace() && !quoted => words.extend(word.take()),
            c => word.get_or_insert_default().push(c),
        }
    }
    if quoted {
        return Err("unterminated quote".into());
    }
    words.extend(word);
    Ok(words)
}

pub fn parse_unit(text: &str) -> Result<Unit, String> {
    let mut unit = Unit { description: String::new(), exec: Vec::new(), restart: Restart::No };
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let bad = |what: &str| format!("line {}: {what}", n + 1);
        let (key, value) = line.split_once('=').ok_or_else(|| bad("expected key = value"))?;
        let value = value.trim();
        match key.trim() {
            "description" => unit.description = value.into(),
            "exec" => unit.exec = split_words(value).map_err(|e| bad(&e))?,
            "restart" => {
                unit.restart = match value {
                    "no" => Restart::No,
                    "on-failure" => Restart::OnFailure,
                    "always" => Restart::Always,
                    _ => return Err(bad("restart is no, on-failure or always")),
                }
            }
            other => return Err(bad(&format!("unknown key {other}"))),
        }
    }
    match unit.exec.first() {
        Some(p) if p.starts_with('/') => Ok(unit),
        Some(_) => Err("exec needs an absolute path".into()),
        None => Err("no exec line".into()),
    }
}

/// The names in the enabled list.
pub fn enabled_list(text: &str) -> Vec<String> {
    text.lines().map(str::trim).filter(|l| valid_name(l)).map(String::from).collect()
}

/// The enabled list with `name` added or removed (comments are kept).
pub fn set_enabled(text: &str, name: &str, on: bool) -> String {
    let mut out: String = text.lines().filter(|l| l.trim() != name).map(|l| format!("{l}\n")).collect();
    if on {
        out.push_str(name);
        out.push('\n');
    }
    out
}

/// The status line of a service running as process `pid`.
pub fn running_status(pid: u32) -> String {
    format!("running (pid {pid})")
}

/// The process of a status line written by [`running_status`].
pub fn running_pid(status: &str) -> Option<u32> {
    status.trim().strip_prefix("running (pid ")?.strip_suffix(')')?.parse().ok()
}

/// Failures in a row after which a service is left stopped.
pub const MAX_FAILURES: u32 = 5;
/// A run at least this long counts as healthy: the failure count starts over.
pub const HEALTHY_MS: u64 = 60_000;

/// When to restart a service that has exited.
#[derive(Default, Debug)]
pub struct Backoff {
    failures: u32,
}

impl Backoff {
    /// The service exited (`failed`: not with status 0) after `ran_ms`: restart after how long?
    /// `None` = leave it stopped.
    pub fn exited(&mut self, policy: Restart, failed: bool, ran_ms: u64) -> Option<u64> {
        if ran_ms >= HEALTHY_MS {
            self.failures = 0;
        }
        match policy {
            Restart::No => return None,
            Restart::OnFailure if !failed => return None,
            _ => {}
        }
        if self.failures >= MAX_FAILURES {
            return None;
        }
        self.failures += 1;
        Some(500 << self.failures) // 1, 2, 4, 8, 16 s
    }

    pub fn gave_up(&self) -> bool {
        self.failures >= MAX_FAILURES
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_unit() {
        let u = parse_unit("# c\ndescription = DHCP client\nexec = /bin/dhcpcd -x \"a b\" \"\"\nrestart=on-failure\n").unwrap();
        assert_eq!(u.description, "DHCP client");
        assert_eq!(u.exec, ["/bin/dhcpcd", "-x", "a b", ""]);
        assert_eq!(u.restart, Restart::OnFailure);
        assert!(parse_unit("restart = always").is_err());
        assert!(parse_unit("exec = dhcpcd").is_err());
        assert!(parse_unit("exec = /x \"y").is_err());
        assert!(parse_unit("exec = /x\nuser = bob").unwrap_err().contains("line 2"));
    }

    #[test]
    fn names_cannot_leave_the_directory() {
        assert!(valid_name("dhcp") && valid_name("my_svc-2"));
        for bad in ["", "..", "a/b", "a b", "x.service"] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn enable_and_disable() {
        let text = "# boot services\ndhcp\n";
        assert_eq!(enabled_list(text), ["dhcp"]);
        let more = set_enabled(text, "web", true);
        assert_eq!(enabled_list(&more), ["dhcp", "web"]);
        assert_eq!(set_enabled(&more, "web", true), more);
        assert_eq!(set_enabled(&more, "dhcp", false), "# boot services\nweb\n");
    }

    #[test]
    fn running_status_round_trips() {
        assert_eq!(running_pid(&format!("{}\n", running_status(22))), Some(22));
        assert_eq!(running_pid("stopped (exited with status 1)"), None);
    }

    #[test]
    fn restarts_back_off_and_give_up() {
        let mut b = Backoff::default();
        assert_eq!(b.exited(Restart::No, true, 0), None);
        assert_eq!(b.exited(Restart::OnFailure, false, 0), None);
        let delays: Vec<_> = (0..7).map(|_| b.exited(Restart::OnFailure, true, 10)).collect();
        assert_eq!(delays, [Some(1000), Some(2000), Some(4000), Some(8000), Some(16000), None, None]);
        assert!(b.gave_up());
        assert_eq!(b.exited(Restart::Always, false, HEALTHY_MS), Some(1000));
    }
}
