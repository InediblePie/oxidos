//! `play FILE.wav...` plays WAV files; `play --tone HZ [SECONDS]` plays a tone, which is the
//! quickest way to hear whether sound works. `play --status` shows the mixer and the hardware.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};

fn fail(what: &str) -> ! {
    eprintln!("play: {what}");
    std::process::exit(1);
}

fn device() -> File {
    let opened = OpenOptions::new().read(true).write(true).open("/dev/audio");
    opened.unwrap_or_else(|e| fail(&format!("/dev/audio: {}", utils::msg(&e))))
}

fn send(audio: &mut File, samples: &[u8]) {
    if let Err(e) = audio.write_all(samples) {
        // What "no such file" means here is that no hardware was found.
        fail(&format!("no sound: {} (see /sys/audio)", utils::msg(&e)));
    }
}

/// A sine wave that fades in and out, so that it does not click.
fn tone(hz: f64, seconds: f64) -> Vec<u8> {
    let rate = f64::from(sound::RATE);
    let frames = (seconds * rate) as usize;
    let fade = (rate / 100.0).min(frames as f64 / 2.0).max(1.0);
    let mut out = Vec::with_capacity(frames * sound::FRAME_BYTES);
    for n in 0..frames {
        let envelope = (n as f64 / fade).min((frames - n) as f64 / fade).min(1.0);
        let value = (std::f64::consts::TAU * hz * n as f64 / rate).sin() * envelope * 0.3 * f64::from(i16::MAX);
        let bytes = (value as i16).to_le_bytes();
        out.extend_from_slice(&bytes);
        out.extend_from_slice(&bytes);
    }
    out
}

/// Wait until what was written has been heard.
fn drain(audio: &mut File) {
    let mut bytes = [0; sound::Status::SIZE];
    while audio.read_exact(&mut bytes).is_ok() {
        let status = sound::Status::decode(&bytes);
        if status.played >= status.written {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let usage = "usage: play FILE.wav... | play --tone HZ [SECONDS] | play --status";
    match args.first().map(String::as_str) {
        None => fail(usage),
        Some("--status") => utils::out(&std::fs::read("/sys/audio").unwrap_or_else(|e| fail(&utils::msg(&e)))),
        Some("--tone") => {
            let number = |i: usize, or: f64| args.get(i).map_or(Some(or), |s| s.parse().ok()).filter(|v| *v > 0.0);
            let (Some(hz), Some(seconds)) = (number(1, 440.0), number(2, 1.0)) else { fail(usage) };
            let mut audio = device();
            send(&mut audio, &tone(hz, seconds.min(600.0)));
            drain(&mut audio);
        }
        Some(_) => {
            let mut audio = device();
            for path in &args {
                let file = std::fs::read(path).unwrap_or_else(|e| fail(&format!("{path}: {}", utils::msg(&e))));
                let Some((format, data)) = sound::wav::parse(&file) else { fail(&format!("{path}: not a WAV file with PCM samples")) };
                send(&mut audio, &sound::wav::convert(format, data));
            }
            drain(&mut audio);
        }
    }
}
