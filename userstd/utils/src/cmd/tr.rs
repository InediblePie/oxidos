//! `tr [-d] SET1 [SET2]`: translate (or with `-d` delete) characters. Sets may contain ranges
//! (`a-z`) and the escapes `\n \t \\`.
use std::io::Read;
use utils::{Opts, out};

fn expand(s: &str) -> Vec<char> {
    let mut cs = Vec::new();
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        let c = if c == '\\' {
            match it.next() {
                Some('n') => '\n',
                Some('t') => '\t',
                Some(o) => o,
                None => '\\',
            }
        } else {
            c
        };
        cs.push(c);
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i < cs.len() {
        if i + 2 < cs.len() && cs[i + 1] == '-' {
            out.extend(cs[i]..=cs[i + 2]);
            i += 3;
        } else {
            out.push(cs[i]);
            i += 1;
        }
    }
    out
}

pub fn main() {
    let o = Opts::parse("tr", &[]);
    let delete = o.has(&["d"]);
    let mut input = String::new();
    let _ = std::io::stdin().read_to_string(&mut input);
    let from = expand(o.rest.first().map_or("", String::as_str));
    let to = expand(o.rest.get(1).map_or("", String::as_str));
    if !delete && to.is_empty() {
        utils::usage_error("tr", "usage: tr [-d] SET1 [SET2]");
    }
    let s: String = input
        .chars()
        .filter_map(|c| match from.iter().position(|&f| f == c) {
            Some(_) if delete => None,
            Some(i) => Some(*to.get(i).unwrap_or(to.last().unwrap())),
            None => Some(c),
        })
        .collect();
    out(s.as_bytes());
}
