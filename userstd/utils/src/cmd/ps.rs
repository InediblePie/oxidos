//! `ps`: the running processes (from `/sys/procs`), with their users' names.
use utils::{outln, user_name};

pub fn main() {
    let text = std::fs::read_to_string("/sys/procs").unwrap_or_else(|e| utils::fail("ps", &utils::msg(&e)));
    let mut rows: Vec<[String; 5]> = vec![["PID".into(), "PPID".into(), "USER".into(), "STATE".into(), "NAME".into()]];
    for l in text.lines().skip(1) {
        let f: Vec<&str> = l.splitn(5, ' ').collect();
        if f.len() == 5 {
            let user = f[2].parse().map_or_else(|_| f[2].to_string(), user_name);
            rows.push([f[0].into(), f[1].into(), user, f[3].into(), f[4].into()]);
        }
    }
    let w = |i: usize| rows.iter().map(|r| r[i].len()).max().unwrap_or(0);
    let (w0, w1, w2, w3) = (w(0), w(1), w(2), w(3));
    for r in &rows {
        outln(&format!("{:>w0$} {:>w1$} {:<w2$} {:<w3$} {}", r[0], r[1], r[2], r[3], r[4]).trim_end().to_string());
    }
}
