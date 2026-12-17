//! `volume` shows the master volume; `volume 0..100`, `volume mute` and `volume unmute` set it.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = match args.first().map(String::as_str) {
        None => None,
        Some("mute") => Some("mute on".to_string()),
        Some("unmute") => Some("mute off".to_string()),
        Some(n) if n.parse::<u32>().is_ok_and(|v| v <= 100) => Some(format!("volume {n}")),
        Some(_) => {
            eprintln!("usage: volume [0..100 | mute | unmute]");
            std::process::exit(2);
        }
    };
    let result = match command {
        Some(c) => std::fs::write("/dev/audioctl", c),
        None => std::fs::read("/dev/audioctl").map(|text| utils::out(&text)),
    };
    if let Err(e) = result {
        eprintln!("volume: {}", utils::msg(&e));
        std::process::exit(1);
    }
}
