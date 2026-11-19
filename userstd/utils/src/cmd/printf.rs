//! `printf FORMAT [ARG...]`: formatted output. Conversions `%s %b %c %d %i %u %x %X %o %f %%`
//! with flags `-` `0` `+` and width/precision (`%-10s`, `%05d`, `%.2f`); escapes `\n \t \\
//! \e \0NNN`. The format is reused while arguments remain, as in the shell's printf.

fn escapes(s: &str) -> String {
    let mut out = String::new();
    let mut cs = s.chars().peekable();
    while let Some(c) = cs.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match cs.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('e') => out.push('\x1b'),
            Some('a') => out.push('\x07'),
            Some('\\') => out.push('\\'),
            Some('0') => {
                let mut v = 0u32;
                for _ in 0..3 {
                    match cs.peek().and_then(|d| d.to_digit(8)) {
                        Some(d) => {
                            v = v * 8 + d;
                            cs.next();
                        }
                        None => break,
                    }
                }
                out.push(char::from_u32(v).unwrap_or('?'));
            }
            Some(o) => {
                out.push('\\');
                out.push(o);
            }
            None => out.push('\\'),
        }
    }
    out
}

fn pad(s: String, width: usize, left: bool, zero: bool) -> String {
    let n = s.chars().count();
    if n >= width {
        return s;
    }
    let fill = width - n;
    if left {
        format!("{s}{}", " ".repeat(fill))
    } else if zero {
        let (sign, digits) = if s.starts_with(['-', '+']) { s.split_at(1) } else { ("", s.as_str()) };
        format!("{sign}{}{digits}", "0".repeat(fill))
    } else {
        format!("{}{s}", " ".repeat(fill))
    }
}

fn num(s: &str) -> i64 {
    let t = s.trim();
    if let Some(c) = t.strip_prefix('\'').or_else(|| t.strip_prefix('"')) {
        return c.chars().next().map_or(0, |c| c as i64);
    }
    let (neg, t) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.trim_start_matches('+')),
    };
    let v = if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) { i64::from_str_radix(h, 16).ok() } else { t.parse().ok() };
    let v = v.unwrap_or_else(|| {
        eprintln!("printf: '{s}': not a number");
        0
    });
    if neg { -v } else { v }
}

pub fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(fmt) = args.first() else { utils::usage_error("printf", "usage: printf FORMAT [ARG...]") };
    let fmt: Vec<char> = fmt.chars().collect();
    let mut rest = args[1..].iter();
    let mut out = String::new();
    loop {
        let mut used = false;
        let mut i = 0;
        let mut lit = String::new();
        while i < fmt.len() {
            if fmt[i] != '%' {
                lit.push(fmt[i]);
                i += 1;
                continue;
            }
            out.push_str(&escapes(&std::mem::take(&mut lit)));
            i += 1;
            if fmt.get(i) == Some(&'%') {
                out.push('%');
                i += 1;
                continue;
            }
            let (mut left, mut zero, mut plus) = (false, false, false);
            while let Some(&f) = fmt.get(i).filter(|c| matches!(c, '-' | '0' | '+' | ' ')) {
                match f {
                    '-' => left = true,
                    '0' => zero = true,
                    '+' => plus = true,
                    _ => {}
                }
                i += 1;
            }
            let mut width = 0;
            while let Some(d) = fmt.get(i).and_then(|c| c.to_digit(10)) {
                width = width * 10 + d as usize;
                i += 1;
            }
            let mut prec = None;
            if fmt.get(i) == Some(&'.') {
                i += 1;
                let mut p = 0;
                while let Some(d) = fmt.get(i).and_then(|c| c.to_digit(10)) {
                    p = p * 10 + d as usize;
                    i += 1;
                }
                prec = Some(p);
            }
            let Some(&conv) = fmt.get(i) else { break };
            i += 1;
            let arg = rest.next();
            used |= arg.is_some();
            let a = arg.map_or("", String::as_str);
            let s = match conv {
                's' => prec.map_or(a.to_string(), |p| a.chars().take(p).collect()),
                'b' => escapes(a),
                'c' => a.chars().next().map(String::from).unwrap_or_default(),
                'd' | 'i' => {
                    let v = num(a);
                    if plus && v >= 0 { format!("+{v}") } else { v.to_string() }
                }
                'u' => (num(a) as u64).to_string(),
                'x' => format!("{:x}", num(a)),
                'X' => format!("{:X}", num(a)),
                'o' => format!("{:o}", num(a)),
                'f' | 'g' | 'e' => {
                    let v: f64 = a.trim().parse().unwrap_or(0.0);
                    format!("{v:.*}", prec.unwrap_or(6))
                }
                other => {
                    eprintln!("printf: %{other}: unknown conversion");
                    std::process::exit(1);
                }
            };
            out.push_str(&pad(s, width, left, zero && !left && conv != 's'));
        }
        out.push_str(&escapes(&lit));
        if !used || rest.len() == 0 {
            break;
        }
    }
    utils::out(out.as_bytes());
}
