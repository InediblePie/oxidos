//! `uptime`: how long the system has been running.
pub fn main() {
    let up = std::fs::read_to_string("/sys/uptime").unwrap_or_default();
    let secs = up.trim().split('.').next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    let (d, h, m, s) = (secs / 86400, secs / 3600 % 24, secs / 60 % 60, secs % 60);
    let mut t = String::from("up ");
    if d > 0 {
        t.push_str(&format!("{d} day{}, ", if d == 1 { "" } else { "s" }));
    }
    t.push_str(&format!("{h}:{m:02}:{s:02}"));
    let users = std::fs::read_to_string("/sys/procs").map_or(0, |p| p.lines().filter(|l| l.ends_with(" sh")).count());
    utils::outln(&format!("{t}, {users} shell{}", if users == 1 { "" } else { "s" }));
}
