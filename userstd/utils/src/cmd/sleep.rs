pub fn main() {
    let secs = std::env::args().nth(1).and_then(|s| s.parse::<f64>().ok()).unwrap_or(1.0);
    std::thread::sleep(std::time::Duration::from_secs_f64(secs.max(0.0)));
}
