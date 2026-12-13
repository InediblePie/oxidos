//! Reading what `/sys/net` and `/sys/wlan` say.

/// The value of the line of `text` that starts with `key` and a space.
pub fn value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(' ')).map(str::trim)
}

/// A network a scan heard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Heard {
    pub name: String,
    /// dBm; more is stronger.
    pub signal: i32,
    /// `open`, `wpa2` or `unsupported`.
    pub security: String,
}

/// The table of `/sys/wlan`: one entry for each name (the strongest), strongest first.
pub fn networks(report: &str) -> Vec<Heard> {
    let mut all: Vec<Heard> = Vec::new();
    let rows = report.lines().skip_while(|l| !l.starts_with("bssid ")).skip(1);
    for line in rows.take_while(|l| !l.starts_with("log:") && !l.starts_with("address ")) {
        // bssid, channel, dBm, security; the name (which may hold spaces) is the rest.
        let Some((bssid, rest)) = line.split_once(' ') else { continue };
        if bssid.len() != 17 {
            continue;
        }
        let Some((_channel, rest)) = rest.trim_start().split_once(' ') else { continue };
        let Some((signal, rest)) = rest.trim_start().split_once(' ') else { continue };
        let rest = rest.trim_start();
        let Some((security, rest)) = rest.split_once(' ') else { continue };
        // The column is padded to eleven, then two spaces.
        let pad = 11usize.saturating_sub(security.len()) + 1;
        let Some(name) = rest.get(pad..).filter(|n| !n.is_empty() && *n != "(hidden)") else { continue };
        let heard = Heard { name: name.to_string(), signal: signal.parse().unwrap_or(-100), security: security.to_string() };
        match all.iter_mut().find(|h| h.name == heard.name) {
            Some(h) if h.signal < heard.signal => *h = heard,
            Some(_) => {}
            None => all.push(heard),
        }
    }
    all.sort_by_key(|h| std::cmp::Reverse(h.signal));
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A line as the kernel writes it.
    fn row(n: u8, signal: i32, security: &str, name: &str) -> String {
        format!("02:00:00:00:00:{n:02x}  {:>7}  {signal:>3}  {security:<11}  {name}\n", 36)
    }

    #[test]
    fn the_strongest_of_each_name() {
        let report = format!(
            "device 8086:24fd Intel 8265\nstate idle\nbssid              channel  dBm  security     name\n{}{}{}{}log:\nsomething\n",
            row(1, -70, "wpa2", "upstairs  room"),
            row(2, -40, "wpa2", "upstairs  room"),
            row(3, -50, "open", "cafe"),
            row(4, -30, "unsupported", "(hidden)")
        );
        let heard = networks(&report);
        let names: Vec<(&str, i32, &str)> = heard.iter().map(|h| (h.name.as_str(), h.signal, h.security.as_str())).collect();
        assert_eq!(names, [("upstairs  room", -40, "wpa2"), ("cafe", -50, "open")]);
        assert_eq!(value(&report, "state"), Some("idle"));
    }
}
