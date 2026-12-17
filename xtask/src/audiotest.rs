//! `cargo xtask audio-test`: sound on QEMU's High Definition Audio controller, which records what
//! it is given into a WAV file on the host (ADR 0028). Three things are played, with a gap after
//! each: a tone at the default volume, one at full volume and two streams at once. The recording
//! must have the three of them at the right pitches, lengths and levels, without breaks.

use super::*;

/// One stretch of sound between silences.
struct Burst {
    seconds: f64,
    peak: i32,
    /// The largest jump from one sample to the next.
    step: i32,
    samples: Vec<i32>,
}

impl Burst {
    /// How much of `hz` is in it, as an amplitude (the Goertzel algorithm).
    fn level(&self, hz: f64, rate: f64) -> f64 {
        let coefficient = 2.0 * (std::f64::consts::TAU * hz / rate).cos();
        let (mut a, mut b) = (0.0, 0.0);
        for &s in &self.samples {
            (a, b) = (f64::from(s) + coefficient * a - b, a);
        }
        (a * a + b * b - coefficient * a * b).max(0.0).sqrt() * 2.0 / self.samples.len().max(1) as f64
    }
}

/// The left channel of a 16-bit stereo WAV file, split where it is silent for 0.3 s.
fn bursts(wav: &[u8]) -> (f64, Vec<Burst>) {
    if wav.len() < 44 || &wav[..4] != b"RIFF" {
        die("audio-test: QEMU wrote no recording");
    }
    let rate = f64::from(u32::from_le_bytes(wav[24..28].try_into().unwrap()));
    // The lengths in the header are only right if QEMU ended in order: take what is there.
    let left: Vec<i32> = wav[44..].chunks_exact(4).map(|f| i32::from(i16::from_le_bytes([f[0], f[1]]))).collect();
    let gap = (rate * 0.3) as usize;
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(start) = left[at..].iter().position(|&s| s != 0).map(|p| p + at) {
        let mut end = start;
        for (i, &s) in left.iter().enumerate().skip(start) {
            if s != 0 {
                end = i;
            } else if i - end > gap {
                break;
            }
        }
        let samples = left[start..=end].to_vec();
        found.push(Burst {
            seconds: samples.len() as f64 / rate,
            peak: samples.iter().map(|s| s.abs()).max().unwrap_or(0),
            step: samples.windows(2).map(|w| (w[1] - w[0]).abs()).max().unwrap_or(0),
            samples,
        });
        at = end + 1;
    }
    (rate, found)
}

pub fn test() {
    let recording = root().join("target/audio-test.wav");
    let _ = fs::remove_file(&recording);
    let esp = image(false, "");
    let disk = rootimg::disk("audio-disk.img", &esp, false, None);
    let mut qemu = qemu_base_with(&esp, &disk, &[]);
    qemu.arg("-audiodev")
        .arg(format!("wav,id=snd,path={}", recording.display()))
        .args(["-device", "intel-hda", "-device", "hda-duplex,audiodev=snd"]);
    // The hardware keeps running for two seconds of silence, so a one-second pause is recorded.
    let commands = [
        "play --tone 440 1; sleep 1",
        "volume 100; play --tone 440 1; sleep 1",
        "play --tone 440 2 & play --tone 1000 2; wait; sleep 1",
        "play --status",
        "poweroff",
    ];
    let out = usb::boot_script_with(qemu, &commands);
    let text = out.replace('\r', "");
    let mut failed = false;
    let mut check = |label: &str, ok: bool, detail: String| {
        println!("xtask: {} {label}: {detail}", if ok { "ok:  " } else { "FAIL:" });
        failed |= !ok;
    };
    check("codec", text.contains("intel-hda: codec"), "the controller and a codec were set up".into());
    check("underruns", text.contains("underruns 0"), "the mixer kept up".into());
    let (rate, found) = bursts(&fs::read(&recording).unwrap_or_default());
    check("recording", found.len() == 3, format!("{} stretches of sound", found.len()));
    if found.len() == 3 {
        let near = |a: f64, b: f64, part: f64| (a - b).abs() <= b * part;
        // The tone is 30 % of full scale; the default volume, 70, is a gain of 0.49.
        let full = 0.3 * 32767.0;
        for (i, (label, level, seconds)) in [("volume 70", full * 0.49, 1.0), ("volume 100", full, 1.0)].into_iter().enumerate() {
            let b = &found[i];
            let heard = b.level(440.0, rate);
            check(label, near(heard, level, 0.05) && near(b.seconds, seconds, 0.02), format!("440 Hz at {heard:.0} for {:.3} s", b.seconds));
            // A break in a sine shows as a jump steeper than the sine itself.
            let steepest = level * std::f64::consts::TAU * 440.0 / rate;
            check("unbroken", f64::from(b.step) <= steepest * 1.1, format!("largest step {} (a sine's is {steepest:.0})", b.step));
        }
        let b = &found[2];
        let (low, high, none) = (b.level(440.0, rate), b.level(1000.0, rate), b.level(700.0, rate));
        // The two need not start together, so each is a little short of its full level.
        check("two streams", low > full * 0.8 && high > full * 0.8 && none < full * 0.1, format!("440 Hz at {low:.0}, 1000 Hz at {high:.0}, peak {}", b.peak));
    }
    if failed {
        die(&format!("audio-test failed; the recording is {}\n{text}", recording.display()));
    }
    println!("xtask: audio test passed");
}
