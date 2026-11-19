//! `grep [-i] [-v] [-n] [-c] [-l] [-r] [-F] [-E] PATTERN [FILE...]`: print matching lines.
//! Patterns are basic regular expressions: `.` `*` `+` `?` `^` `$` `[...]` `\` (and `|`, `( )`
//! with `-E`); `-F` matches the text literally.
use utils::{Opts, color_stdout, out};

#[derive(Debug, Clone)]
enum Node {
    Char(char),
    Any,
    Class(Vec<(char, char)>, bool),
    Start,
    End,
    Group(Vec<Vec<(Node, Rep)>>),
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Rep {
    One,
    Star,
    Plus,
    Opt,
}

struct Re {
    alts: Vec<Vec<(Node, Rep)>>,
    icase: bool,
}

fn parse_alts(cs: &[char], i: &mut usize, ext: bool, depth: usize) -> Result<Vec<Vec<(Node, Rep)>>, String> {
    let mut alts = vec![Vec::new()];
    while *i < cs.len() {
        let c = cs[*i];
        *i += 1;
        let node = match c {
            '|' if ext => {
                alts.push(Vec::new());
                continue;
            }
            ')' if ext && depth > 0 => return Ok(alts),
            '(' if ext => Node::Group(parse_alts(cs, i, ext, depth + 1)?),
            '.' => Node::Any,
            '^' if alts.last().unwrap().is_empty() => Node::Start,
            '$' if *i == cs.len() || (ext && matches!(cs.get(*i), Some('|' | ')'))) => Node::End,
            '\\' => {
                let Some(&n) = cs.get(*i) else { return Err("trailing backslash".into()) };
                *i += 1;
                match n {
                    'd' => Node::Class(vec![('0', '9')], false),
                    'w' => Node::Class(vec![('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')], false),
                    's' => Node::Class(vec![(' ', ' '), ('\t', '\t')], false),
                    '|' if !ext => {
                        alts.push(Vec::new());
                        continue;
                    }
                    n => Node::Char(n),
                }
            }
            '[' => {
                let neg = cs.get(*i) == Some(&'^');
                if neg {
                    *i += 1;
                }
                let mut ranges = Vec::new();
                let mut first = true;
                loop {
                    let Some(&c) = cs.get(*i) else { return Err("unterminated [".into()) };
                    *i += 1;
                    if c == ']' && !first {
                        break;
                    }
                    first = false;
                    if cs.get(*i) == Some(&'-') && cs.get(*i + 1).is_some_and(|&h| h != ']') {
                        ranges.push((c, cs[*i + 1]));
                        *i += 2;
                    } else {
                        ranges.push((c, c));
                    }
                }
                Node::Class(ranges, neg)
            }
            c => Node::Char(c),
        };
        let rep = match cs.get(*i) {
            Some('*') => Rep::Star,
            Some('+') if ext => Rep::Plus,
            Some('?') if ext => Rep::Opt,
            Some('\\') if !ext && matches!(cs.get(*i + 1), Some('+' | '?')) => {
                *i += 1;
                if cs[*i] == '+' { Rep::Plus } else { Rep::Opt }
            }
            _ => Rep::One,
        };
        if rep != Rep::One {
            *i += 1;
        }
        alts.last_mut().unwrap().push((node, rep));
    }
    if depth > 0 {
        return Err("unmatched (".into());
    }
    Ok(alts)
}

impl Re {
    fn single(&self, n: &Node, t: &[char], at: usize) -> Vec<usize> {
        let eq = |a: char, b: char| if self.icase { a.to_lowercase().eq(b.to_lowercase()) } else { a == b };
        match n {
            Node::Start => if at == 0 { vec![at] } else { vec![] },
            Node::End => if at == t.len() { vec![at] } else { vec![] },
            Node::Group(alts) => {
                let mut ends = Vec::new();
                for a in alts {
                    ends.extend(self.seq(a, t, at));
                }
                ends
            }
            _ if at >= t.len() => vec![],
            Node::Any => vec![at + 1],
            Node::Char(c) => if eq(*c, t[at]) { vec![at + 1] } else { vec![] },
            Node::Class(r, neg) => {
                let c = t[at];
                let hit = r.iter().any(|&(lo, hi)| (lo <= c && c <= hi) || (self.icase && { let l = c.to_ascii_lowercase(); let u = c.to_ascii_uppercase(); (lo <= l && l <= hi) || (lo <= u && u <= hi) }));
                if hit != *neg { vec![at + 1] } else { vec![] }
            }
        }
    }

    /// Every position where `seq` can end when it starts at `at` (backtracking via the sets).
    fn seq(&self, seq: &[(Node, Rep)], t: &[char], at: usize) -> Vec<usize> {
        let mut cur = vec![at];
        for (n, rep) in seq {
            let mut next = Vec::new();
            for &p in &cur {
                match rep {
                    Rep::One => next.extend(self.single(n, t, p)),
                    Rep::Opt => {
                        next.push(p);
                        next.extend(self.single(n, t, p));
                    }
                    Rep::Star | Rep::Plus => {
                        let mut frontier = vec![p];
                        let mut seen = vec![];
                        if *rep == Rep::Star {
                            next.push(p);
                        }
                        while let Some(q) = frontier.pop() {
                            for e in self.single(n, t, q) {
                                if e != q && !seen.contains(&e) {
                                    seen.push(e);
                                    next.push(e);
                                    frontier.push(e);
                                }
                            }
                        }
                    }
                }
            }
            next.sort_unstable();
            next.dedup();
            if next.is_empty() {
                return next;
            }
            cur = next;
        }
        cur
    }

    /// The first match in `line`: (start, end) in characters.
    fn find(&self, t: &[char], from: usize) -> Option<(usize, usize)> {
        for s in from..=t.len() {
            let mut best = None;
            for a in &self.alts {
                if let Some(&e) = self.seq(a, t, s).iter().max() {
                    best = Some(best.map_or(e, |b: usize| b.max(e)));
                }
            }
            if let Some(e) = best {
                return Some((s, e));
            }
        }
        None
    }
}

fn search(re: &Re, fixed: Option<&str>, icase: bool, line: &str) -> Vec<(usize, usize)> {
    let t: Vec<char> = line.chars().collect();
    let mut out = Vec::new();
    if let Some(f) = fixed {
        let (hay, needle): (Vec<char>, Vec<char>) = if icase { (line.to_lowercase().chars().collect(), f.to_lowercase().chars().collect()) } else { (t.clone(), f.chars().collect()) };
        let mut i = 0;
        while i + needle.len() <= hay.len() {
            if hay[i..i + needle.len()] == needle[..] {
                out.push((i, i + needle.len()));
                i += needle.len().max(1);
            } else {
                i += 1;
            }
        }
        return out;
    }
    let mut from = 0;
    while from <= t.len() {
        let Some((s, e)) = re.find(&t, from) else { break };
        out.push((s, e));
        from = if e > s { e } else { e + 1 };
    }
    out
}

pub fn main() {
    let o = Opts::parse("grep", &["e"]);
    let mut rest = o.rest.clone();
    let pattern = match o.value(&["e"]) {
        Some(p) => p.to_string(),
        None if !rest.is_empty() => rest.remove(0),
        None => utils::usage_error("grep", "usage: grep [-ivncrlFE] PATTERN [FILE...]"),
    };
    let icase = o.has(&["i", "--ignore-case"]);
    let invert = o.has(&["v", "--invert-match"]);
    let (numbers, count, list, quiet) = (o.has(&["n"]), o.has(&["c"]), o.has(&["l"]), o.has(&["q"]));
    let recursive = o.has(&["r", "R"]);
    let fixed = o.has(&["F"]).then_some(pattern.as_str());
    let ext = o.has(&["E"]);
    let cs: Vec<char> = pattern.chars().collect();
    let re = match parse_alts(&cs, &mut 0, ext, 0) {
        Ok(alts) => Re { alts, icase },
        Err(e) => utils::fail("grep", &format!("bad pattern: {e}")),
    };
    let color = color_stdout() && !invert;
    let mut files = Vec::new();
    fn walk(p: &std::path::Path, out: &mut Vec<String>) {
        match std::fs::read_dir(p) {
            Ok(rd) => {
                let mut v: Vec<_> = rd.flatten().map(|e| e.path()).collect();
                v.sort();
                for e in v {
                    if std::fs::symlink_metadata(&e).is_ok_and(|m| m.is_dir()) {
                        walk(&e, out);
                    } else {
                        out.push(e.to_string_lossy().into_owned());
                    }
                }
            }
            Err(_) => out.push(p.to_string_lossy().into_owned()),
        }
    }
    if recursive {
        if rest.is_empty() {
            rest.push(".".into());
        }
        for r in &rest {
            walk(std::path::Path::new(r), &mut files);
        }
    } else {
        files = rest;
    }
    let show_name = files.len() > 1 || recursive;
    if files.is_empty() {
        files.push("-".into());
    }
    let mut any = false;
    let mut status_err = false;
    for f in &files {
        let (data, ok) = utils::read_inputs("grep", std::slice::from_ref(f));
        if !ok {
            status_err = true;
            continue;
        }
        if recursive && data.iter().take(512).any(|&b| b == 0) {
            continue; // binary file
        }
        let text = String::from_utf8_lossy(&data);
        let mut n = 0;
        for (i, line) in text.lines().enumerate() {
            let hits = search(&re, fixed, icase, line);
            if hits.is_empty() == invert {
                n += 1;
                any = true;
                if quiet {
                    std::process::exit(0);
                }
                if count || list {
                    continue;
                }
                let mut s = String::new();
                if show_name {
                    s.push_str(&if color { format!("\x1b[35m{f}\x1b[36m:\x1b[0m") } else { format!("{f}:") });
                }
                if numbers {
                    s.push_str(&if color { format!("\x1b[32m{}\x1b[36m:\x1b[0m", i + 1) } else { format!("{}:", i + 1) });
                }
                if color {
                    let chars: Vec<char> = line.chars().collect();
                    let mut last = 0;
                    for (a, b) in hits.iter().filter(|(a, b)| b > a) {
                        s.extend(&chars[last..*a]);
                        s.push_str("\x1b[1;31m");
                        s.extend(&chars[*a..*b]);
                        s.push_str("\x1b[0m");
                        last = *b;
                    }
                    s.extend(&chars[last..]);
                } else {
                    s.push_str(line);
                }
                s.push('\n');
                out(s.as_bytes());
            }
        }
        if count {
            out(if show_name { format!("{f}:{n}\n") } else { format!("{n}\n") }.as_bytes());
        } else if list && n > 0 {
            out(format!("{f}\n").as_bytes());
        }
    }
    std::process::exit(if status_err { 2 } else if any { 0 } else { 1 });
}
