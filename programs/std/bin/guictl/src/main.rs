//! `guictl`: drive a running GUI from a shell, such as a login over the network.

#![cfg_attr(not(target_os = "rustos"), allow(dead_code))]

use gfxabi::input::{button, kind};
use gui::proto::ToServer;

const USAGE: &str = "usage: guictl COMMAND...
  screenshot FILE     write what the screen shows (PNG; PPM if FILE ends in .ppm)
  move X Y            put the pointer there
  click | rclick      press and release a button
  down | up           press or release the left button
  scroll N            turn the wheel (positive: down)
  type TEXT           type it (\\n is Enter, \\t Tab, \\e Escape)
  alt KEY             a shortcut: enter, tab, q, m
  sleep MS            wait
  quit                end the GUI
Several commands may follow each other.";

fn typed(text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut bytes = text.bytes();
    while let Some(b) = bytes.next() {
        if b != b'\\' {
            out.push(b);
            continue;
        }
        match bytes.next() {
            Some(b'n') => out.push(b'\n'),
            Some(b't') => out.push(b'\t'),
            Some(b'e') => out.push(0x1b),
            Some(b'b') => out.push(0x7f),
            Some(other) => out.push(other),
            None => out.push(b'\\'),
        }
    }
    out
}

/// One thing to do.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    Send(ToServer),
    Sleep(u64),
}

fn parse(args: &[String]) -> Option<Vec<Step>> {
    let mut args = args.iter();
    let mut steps = Vec::new();
    let inject = |kind, code, x, y| Step::Send(ToServer::Inject { kind, code, x, y });
    let key = |b: u8| inject(kind::KEY, u32::from(b), 0, 0);
    while let Some(word) = args.next() {
        let mut number = || args.next()?.parse::<i32>().ok();
        match word.as_str() {
            "move" => steps.push(inject(0, 0, number()?, number()?)),
            "click" | "rclick" => {
                let b = if word == "click" { button::LEFT } else { button::RIGHT };
                steps.extend([inject(kind::BUTTON, b, 1, 0), inject(kind::BUTTON, b, 0, 0)]);
            }
            "down" => steps.push(inject(kind::BUTTON, button::LEFT, 1, 0)),
            "up" => steps.push(inject(kind::BUTTON, button::LEFT, 0, 0)),
            "scroll" => steps.push(inject(kind::SCROLL, 0, 0, number()?)),
            "sleep" => steps.push(Step::Sleep(u64::try_from(number()?).ok()?)),
            "type" => steps.extend(typed(args.next()?).into_iter().map(key)),
            "alt" => {
                let k = match args.next()?.as_str() {
                    "enter" => b'\n',
                    "tab" => b'\t',
                    s if s.len() == 1 => s.as_bytes()[0],
                    _ => return None,
                };
                steps.extend([key(0x1b), key(k)]);
            }
            "screenshot" => steps.push(Step::Send(ToServer::Screenshot(args.next()?.clone()))),
            "quit" => steps.push(Step::Send(ToServer::Quit)),
            _ => return None,
        }
    }
    (!steps.is_empty()).then_some(steps)
}

#[cfg(target_os = "rustos")]
fn run(steps: Vec<Step>) -> std::io::Result<()> {
    use gui::proto::{ToClient, receive, send};
    let mut server = gui::client::connect_control()?;
    for step in steps {
        match step {
            Step::Sleep(ms) => std::thread::sleep(std::time::Duration::from_millis(ms)),
            Step::Send(ToServer::Quit) => send(&mut server, &ToServer::Quit.encode())?,
            Step::Send(mut m) => {
                // The server's working directory is not ours.
                if let ToServer::Screenshot(path) = &mut m {
                    *path = std::path::absolute(&path)?.display().to_string();
                }
                send(&mut server, &m.encode())?;
                let body = receive(&mut server)?.ok_or_else(|| std::io::Error::other("the server went away"))?;
                if let Some(ToClient::Done { ok: false, message }) = ToClient::decode(&body) {
                    return Err(std::io::Error::other(message));
                }
            }
        }
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(steps) = parse(&args) else {
        eprintln!("{USAGE}");
        std::process::exit(2);
    };
    #[cfg(target_os = "rustos")]
    if let Err(e) = run(steps) {
        eprintln!("guictl: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands() {
        let words = |s: &str| s.split(' ').map(str::to_string).collect::<Vec<_>>();
        assert_eq!(parse(&words("move 1 2 click")).unwrap().len(), 3);
        assert_eq!(parse(&words("type ls\\n")).unwrap().len(), 3);
        assert_eq!(parse(&words("sleep 10")), Some(vec![Step::Sleep(10)]));
        assert_eq!(parse(&words("move 1")), None);
        assert_eq!(parse(&[]), None);
    }
}
