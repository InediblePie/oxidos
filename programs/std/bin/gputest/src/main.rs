//! `gputest`: draws scaled copies and video frames through `/dev/gpu`, compares each result with
//! the arithmetic of `gfxabi::pixels`, and times them. It does not take the screen, so it can run
//! beside a GUI or over SSH.

#[cfg(target_os = "rustos")]
mod test;

fn main() {
    #[cfg(target_os = "rustos")]
    if let Err(e) = test::run() {
        eprintln!("gputest: {e}");
        std::process::exit(1);
    }
}
