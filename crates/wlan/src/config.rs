//! `/etc/wlan.conf` and the choice among the access points that bear its network's name.

use crate::frame::{Bss, Security};
use crate::Mac;
use alloc::{format, string::String};

#[derive(Debug, PartialEq, Eq)]
pub struct Config {
    pub ssid: String,
    pub passphrase: String,
}

impl Config {
    /// Lines `ssid=NAME` and `passphrase=WORDS`, each taken as it stands after the `=`; `#`
    /// starts a comment line.
    pub fn parse(text: &str) -> Option<Config> {
        let value = |key: &str| {
            text.lines().filter(|l| !l.starts_with('#')).find_map(|l| l.strip_prefix(key)?.strip_prefix('=')).map(String::from)
        };
        let config = Config { ssid: value("ssid")?, passphrase: value("passphrase")? };
        config.valid().then_some(config)
    }

    /// Whether these are a name and a passphrase WPA2 allows.
    pub fn valid(&self) -> bool {
        (1..=32).contains(&self.ssid.len())
            && (8..=63).contains(&self.passphrase.len())
            && self.passphrase.bytes().all(|b| (0x20..=0x7E).contains(&b))
            && !self.ssid.contains(['\n', '\r'])
    }

    pub fn render(&self) -> String {
        format!("# the Wi-Fi network to join (`wlan setup` writes this file)\nssid={}\npassphrase={}\n", self.ssid, self.passphrase)
    }
}

/// A 5 GHz access point at least this strong is preferred to any on 2.4 GHz, however strong:
/// the band is wider and emptier, and a mesh system may send away a station that settles on
/// 2.4 GHz next to one of its points.
const GOOD_DBM: i8 = -72;

/// The access point to try for the network `ssid`: the best of those not in `failed`, or of all
/// once every one has failed.
pub fn choose<'a>(heard: &'a [(Bss, i8)], ssid: &[u8], failed: &[Mac]) -> Option<&'a Bss> {
    let rank = |signal: i8, channel: u8| (channel > 14 && signal >= GOOD_DBM, signal);
    let ours = || heard.iter().filter(|(b, _)| b.ssid == ssid && b.security == Security::Wpa2Personal);
    let best = |skip: &[Mac]| ours().filter(|(b, _)| !skip.contains(&b.bssid)).max_by_key(|(b, s)| rank(*s, b.channel)).map(|(b, _)| b);
    best(failed).or_else(|| best(&[]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::{string::ToString, vec, vec::Vec};

    #[test]
    fn file() {
        let c = Config { ssid: "my net".to_string(), passphrase: "a = b # c".to_string() };
        assert_eq!(Config::parse(&c.render()), Some(c));
        assert_eq!(Config::parse("ssid=x\npassphrase=short\n"), None);
        assert_eq!(Config::parse("passphrase=longenough\n"), None);
    }

    #[test]
    fn best_access_point() {
        let ap = |n: u8, channel: u8, ssid: &str| Bss {
            bssid: [n; 6],
            ssid: ssid.as_bytes().to_vec(),
            channel,
            beacon_interval: 100,
            security: Security::Wpa2Personal,
            rsn: Vec::new(),
        };
        let heard = vec![(ap(1, 9, "home"), -50), (ap(2, 36, "home"), -55), (ap(3, 36, "home"), -80), (ap(4, 1, "other"), -30)];
        let pick = |failed: &[Mac]| choose(&heard, b"home", failed).map(|b| b.bssid[0]);
        // 5 GHz wins although weaker, unless it is too weak.
        assert_eq!(pick(&[]), Some(2));
        assert_eq!(pick(&[[2; 6]]), Some(1));
        assert_eq!(pick(&[[2; 6], [1; 6]]), Some(3));
        assert_eq!(pick(&[[1; 6], [2; 6], [3; 6]]), Some(2));
        assert_eq!(choose(&heard, b"absent", &[]), None);
        let near = vec![(ap(1, 9, "home"), -17), (ap(2, 36, "home"), -70)];
        assert_eq!(choose(&near, b"home", &[]).map(|b| b.bssid[0]), Some(2));
    }
}
