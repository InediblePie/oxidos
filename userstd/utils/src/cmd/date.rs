//! `date`: print the wall clock (the RTC is UTC) as `YYYY-MM-DD HH:MM:SS UTC`, or seconds with `+%s`.
use std::time::{SystemTime, UNIX_EPOCH};

pub fn main() {
    let secs = match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(_) => {
            eprintln!("date: clock is before 1970");
            std::process::exit(1);
        }
    };
    if std::env::args().nth(1).as_deref() == Some("+%s") {
        utils::outln(&secs.to_string());
        return;
    }
    let (y, m, d) = acpitab::civil_from_days(secs.div_euclid(86400));
    let t = secs.rem_euclid(86400);
    utils::outln(&format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC", t / 3600, t / 60 % 60, t % 60));
}
