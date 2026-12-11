//! `curl [options] URL`: fetch a URL over HTTP/1.1 (no TLS). The options and exit statuses are
//! the usual `curl` ones, as far as they go:
//!
//! ```text
//! -o FILE       write the body to FILE        -i   include the response headers
//! -I            ask for the headers only      -L   follow redirects
//! -d DATA       POST DATA (@FILE reads it; also --data-raw, --data-binary)
//! -H "N: V"     add or replace a request header ("N:" removes it, "N;" sends it empty)
//! -X METHOD     use another method            -A AGENT   the User-Agent
//! -m SECONDS    give up after this long       -s   no error messages (-sS: errors only)
//! -v            show the connection and both heads on standard error
//! ```
use http::{Chunked, Framing, Head, Url, UrlError};
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

const USAGE: &str = "usage: curl [-iILsSv] [-o FILE] [-H HEADER] [-d DATA] [-X METHOD] [-A AGENT] [-m SECONDS] URL";
const MAX_REDIRECTS: u32 = 50;

/// A message and the exit status that goes with it.
struct Failure(i32, String);
type Result<T> = std::result::Result<T, Failure>;

struct Request {
    url: Url,
    method: String,
    /// `-X` was given: redirects keep the method.
    forced_method: bool,
    agent: String,
    headers: Vec<String>,
    body: Option<Vec<u8>>,
}

struct Output {
    path: Option<String>,
    to: Option<Box<dyn Write>>,
}

impl Output {
    /// Standard output, or the file, which is not touched before there is something to say.
    fn write(&mut self, data: &[u8]) -> Result<()> {
        let to = match &mut self.to {
            Some(to) => to,
            none => none.insert(match &self.path {
                Some(p) => Box::new(File::create(p).map_err(|e| Failure(23, format!("{p}: {}", utils::msg(&e))))?),
                None => Box::new(std::io::stdout()),
            }),
        };
        to.write_all(data).and_then(|()| to.flush()).map_err(|e| Failure(23, format!("cannot write the output: {}", utils::msg(&e))))
    }
}

struct Connection {
    stream: TcpStream,
    deadline: Option<Instant>,
}

fn timed_out() -> Failure {
    Failure(28, "operation timed out".into())
}

/// The time left before `deadline` (`None`: no limit).
fn left(deadline: Option<Instant>) -> Result<Option<Duration>> {
    match deadline {
        None => Ok(None),
        Some(d) => d.checked_duration_since(Instant::now()).filter(|l| !l.is_zero()).map(Some).ok_or_else(timed_out),
    }
}

impl Connection {
    fn open(url: &Url, deadline: Option<Instant>, verbose: bool) -> Result<Connection> {
        let unknown = || Failure(6, format!("could not resolve host: {}", url.host));
        let addresses: Vec<_> = (url.host.as_str(), url.port).to_socket_addrs().map_err(|_| unknown())?.filter(|a| a.is_ipv4()).collect();
        let mut failed = unknown();
        for address in addresses {
            if verbose {
                eprintln!("*   Trying {address}...");
            }
            let connected = match left(deadline)? {
                Some(t) => TcpStream::connect_timeout(&address, t),
                None => TcpStream::connect(address),
            };
            match connected {
                Ok(stream) => {
                    if verbose {
                        eprintln!("* Connected to {} ({}) port {}", url.host, address.ip(), url.port);
                    }
                    return Ok(Connection { stream, deadline });
                }
                Err(e) => {
                    let code = if e.kind() == ErrorKind::TimedOut { 28 } else { 7 };
                    failed = Failure(code, format!("failed to connect to {} port {}: {}", url.host, url.port, utils::msg(&e)));
                }
            }
        }
        Err(failed)
    }

    fn send(&mut self, data: &[u8]) -> Result<()> {
        let _ = self.stream.set_write_timeout(left(self.deadline)?);
        self.stream.write_all(data).map_err(|e| match e.kind() {
            ErrorKind::WouldBlock | ErrorKind::TimedOut => timed_out(),
            _ => Failure(55, format!("send failed: {}", utils::msg(&e))),
        })
    }

    /// Some bytes of the answer; 0 = the server has closed.
    fn receive(&mut self, buf: &mut [u8]) -> Result<usize> {
        loop {
            let _ = self.stream.set_read_timeout(left(self.deadline)?);
            match self.stream.read(buf) {
                Ok(n) => return Ok(n),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => return Err(timed_out()),
                Err(e) => return Err(Failure(56, format!("receive failed: {}", utils::msg(&e)))),
            }
        }
    }
}

/// The head of the request: our headers, replaced or removed by the `-H` ones.
fn request_head(r: &Request) -> String {
    let name = |line: &str| line.split([':', ';']).next().unwrap_or("").trim().to_ascii_lowercase();
    let mut defaults = vec![("Host", r.url.authority()), ("User-Agent", r.agent.clone()), ("Accept", "*/*".into()), ("Connection", "close".into())];
    if let Some(body) = &r.body {
        defaults.push(("Content-Length", body.len().to_string()));
        defaults.push(("Content-Type", "application/x-www-form-urlencoded".into()));
    }
    let mut head = format!("{} {} HTTP/1.1\r\n", r.method, r.url.path);
    let mut line = |text: String| {
        head.push_str(&text);
        head.push_str("\r\n");
    };
    for (n, value) in defaults.iter().filter(|(n, v)| !v.is_empty() && !r.headers.iter().any(|h| name(h) == n.to_ascii_lowercase())) {
        line(format!("{n}: {value}"));
    }
    for custom in &r.headers {
        match custom.split_once(':') {
            // "Name:" only removes ours.
            Some((_, v)) if v.trim().is_empty() => {}
            Some(_) => line(custom.clone()),
            None => {
                if let Some(n) = custom.strip_suffix(';') {
                    line(format!("{n}:"));
                }
            }
        }
    }
    head.push_str("\r\n");
    head
}

/// Send the request and read up to the end of the final response's head; returns it with the
/// bytes of the body that came along.
fn exchange(c: &mut Connection, r: &Request, verbose: bool) -> Result<(Head, Vec<u8>)> {
    let head = request_head(r);
    if verbose {
        for line in head.trim_end_matches("\r\n").split("\r\n") {
            eprintln!("> {line}");
        }
        eprintln!(">");
    }
    c.send(head.as_bytes())?;
    if let Some(body) = &r.body {
        c.send(body)?;
    }
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        if let Some((head, n)) = http::parse_head(&data).map_err(|e| Failure(8, e.0.into()))? {
            data.drain(..n);
            if verbose {
                for line in &head.lines {
                    eprintln!("< {line}");
                }
                eprintln!("<");
            }
            // "100 Continue" and friends come before the answer.
            if head.status >= 200 || head.status == 101 {
                return Ok((head, data));
            }
            continue;
        }
        match c.receive(&mut buf)? {
            0 if data.is_empty() => return Err(Failure(52, "empty reply from server".into())),
            0 => return Err(Failure(56, "the server closed the connection inside the response head".into())),
            n => data.extend_from_slice(&buf[..n]),
        }
    }
}

fn body(c: &mut Connection, framing: Framing, first: Vec<u8>, out: &mut Output) -> Result<()> {
    let partial = || Failure(18, "the transfer ended before the whole body had arrived".into());
    let mut buf = vec![0u8; 32 * 1024];
    match framing {
        Framing::Empty => Ok(()),
        Framing::Length(length) => {
            let mut missing = length;
            let mut piece = &first[..];
            loop {
                let n = missing.min(piece.len() as u64) as usize;
                out.write(&piece[..n])?;
                missing -= n as u64;
                if missing == 0 {
                    return Ok(());
                }
                let got = c.receive(&mut buf)?;
                if got == 0 {
                    return Err(partial());
                }
                piece = &buf[..got];
            }
        }
        Framing::Chunked => {
            let (mut decoder, mut decoded) = (Chunked::default(), Vec::new());
            let mut piece = &first[..];
            loop {
                decoded.clear();
                let fed = decoder.feed(piece, &mut decoded);
                out.write(&decoded)?;
                fed.map_err(|e| Failure(56, e.0.into()))?;
                if decoder.done() {
                    return Ok(());
                }
                let got = c.receive(&mut buf)?;
                if got == 0 {
                    return Err(partial());
                }
                piece = &buf[..got];
            }
        }
        Framing::Close => {
            out.write(&first)?;
            loop {
                match c.receive(&mut buf)? {
                    0 => return Ok(()),
                    n => out.write(&buf[..n])?,
                }
            }
        }
    }
}

struct Settings {
    include: bool,
    follow: bool,
    verbose: bool,
    deadline: Option<Instant>,
}

fn url_failure(e: UrlError) -> Failure {
    Failure(if matches!(e, UrlError::Scheme(_)) { 1 } else { 3 }, e.to_string())
}

fn fetch(mut r: Request, s: &Settings, out: &mut Output) -> Result<()> {
    for _ in 0..=MAX_REDIRECTS {
        let mut c = Connection::open(&r.url, s.deadline, s.verbose)?;
        let (head, rest) = exchange(&mut c, &r, s.verbose)?;
        if s.include {
            let mut text: String = head.lines.iter().map(|l| format!("{l}\r\n")).collect();
            text.push_str("\r\n");
            out.write(text.as_bytes())?;
        }
        let redirect = s.follow && matches!(head.status, 301 | 302 | 303 | 307 | 308);
        let Some(location) = head.header("location").filter(|_| redirect) else {
            let framing = http::framing(r.method == "HEAD", &head).map_err(|e| Failure(8, e.0.into()))?;
            body(&mut c, framing, rest, out)?;
            // An empty body still makes the file.
            return out.write(&[]);
        };
        let next = r.url.join(location).map_err(url_failure)?;
        if s.verbose {
            eprintln!("* Following redirect to http://{}{}", next.authority(), next.path);
        }
        // After 301-303 a POST turns into a GET, as browsers do it.
        if head.status == 303 || (head.status < 303 && r.method == "POST") {
            r.body = None;
            if !r.forced_method && r.method != "HEAD" {
                r.method = "GET".into();
            }
        }
        if (&next.host, next.port) != (&r.url.host, r.url.port) {
            // Credentials were meant for the first host only.
            r.headers.retain(|h| !["authorization", "cookie", "host"].iter().any(|n| h.to_ascii_lowercase().starts_with(&format!("{n}:"))));
        }
        r.url = next;
    }
    Err(Failure(47, format!("more than {MAX_REDIRECTS} redirects")))
}

/// The argument of `-d` and its relatives.
fn data_argument(option: &str, value: &str) -> Result<Vec<u8>> {
    if option == "--data-raw" {
        return Ok(value.as_bytes().to_vec());
    }
    let Some(file) = value.strip_prefix('@') else { return Ok(value.as_bytes().to_vec()) };
    let mut data = Vec::new();
    let read = if file == "-" { std::io::stdin().read_to_end(&mut data) } else { File::open(file).and_then(|mut f| f.read_to_end(&mut data)) };
    read.map_err(|e| Failure(26, format!("{file}: {}", utils::msg(&e))))?;
    if option != "--data-binary" {
        data.retain(|&b| b != b'\r' && b != b'\n');
    }
    Ok(data)
}

const FLAGS: &[&str] = &["i", "I", "L", "s", "S", "v", "--include", "--head", "--location", "--silent", "--show-error", "--verbose"];
const VALUES: &[&str] = &["o", "H", "d", "X", "A", "m", "--output", "--header", "--data", "--data-raw", "--data-binary", "--request", "--user-agent", "--max-time", "--url"];

fn run(opts: &utils::Opts) -> Result<()> {
    let urls: Vec<&str> = opts.rest.iter().map(String::as_str).chain(opts.value(&["--url"])).collect();
    let [url] = urls[..] else { utils::usage_error("curl", USAGE) };
    let mut headers = Vec::new();
    let mut body: Option<Vec<u8>> = None;
    for (name, value) in &opts.values {
        match name.as_str() {
            "H" | "--header" => {
                if value.contains(['\r', '\n']) {
                    return Err(Failure(2, "a header may not contain line breaks".into()));
                }
                headers.push(value.clone());
            }
            "d" | "--data" | "--data-raw" | "--data-binary" => {
                let piece = data_argument(name, value)?;
                match &mut body {
                    // Repeated pieces are joined into one form.
                    Some(all) => {
                        all.push(b'&');
                        all.extend(piece);
                    }
                    None => body = Some(piece),
                }
            }
            _ => {}
        }
    }
    let head_only = opts.has(&["I", "--head"]);
    let forced = opts.value(&["X", "--request"]);
    let method = forced.unwrap_or(if head_only { "HEAD" } else if body.is_some() { "POST" } else { "GET" });
    if method.is_empty() || !method.bytes().all(|b| b.is_ascii_alphabetic() || b == b'-') {
        return Err(Failure(2, format!("'{method}' is not a method")));
    }
    let deadline = match opts.value(&["m", "--max-time"]) {
        None => None,
        Some(v) => {
            let seconds = v.parse::<f64>().ok().filter(|s| (0.001..=1e7).contains(s));
            Some(Instant::now() + Duration::from_secs_f64(seconds.ok_or_else(|| Failure(2, format!("'{v}' is not a number of seconds")))?))
        }
    };
    let request = Request {
        url: Url::parse(url).map_err(url_failure)?,
        method: method.to_string(),
        forced_method: forced.is_some(),
        agent: opts.value(&["A", "--user-agent"]).unwrap_or("curl/rust_os").to_string(),
        headers,
        body,
    };
    let settings = Settings {
        include: head_only || opts.has(&["i", "--include"]),
        follow: opts.has(&["L", "--location"]),
        verbose: opts.has(&["v", "--verbose"]),
        deadline,
    };
    let path = opts.value(&["o", "--output"]).filter(|p| *p != "-").map(String::from);
    fetch(request, &settings, &mut Output { path, to: None })
}

fn main() {
    let opts = utils::Opts::parse("curl", VALUES);
    if let Some(unknown) = opts.flags.iter().find(|f| !FLAGS.contains(&f.as_str())) {
        let dash = if unknown.starts_with('-') { "" } else { "-" };
        utils::usage_error("curl", &format!("unknown option {dash}{unknown}\n{USAGE}"));
    }
    if let Err(Failure(status, message)) = run(&opts) {
        if !opts.has(&["s", "--silent"]) || opts.has(&["S", "--show-error"]) {
            eprintln!("curl: ({status}) {message}");
        }
        std::process::exit(status);
    }
}
