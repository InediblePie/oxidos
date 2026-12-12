//! rust_os: the part of libcurl that cargo uses, in Rust, on top of the system's `curl` command
//! (ADR 0022). This file is an overlay for the vendored `curl-sys` crate (`patches/rustc/overlays`):
//! `lib.rs` includes it as `mod rustos_shim`, and it defines the C functions the `curl` crate
//! declares, so that nothing of libcurl has to be built. It replaces the stubs of
//! `tools/rustc/netstubs.c`.
//!
//! How it works: a transfer is one run of `curl -sS -i ...` (the rust_os `curl`, which speaks
//! HTTP and HTTPS) whose output is split into header lines and body and handed to the callbacks the
//! caller registered. Redirects are followed here, one `curl` per hop. The multi interface runs each
//! added handle on a thread of its own (the callbacks are always called on the thread that calls
//! `curl_multi_perform`, as with libcurl). What it does not do: HTTP/2, proxies, cookies,
//! authentication schemes, FTP and the like, streaming (the body is handed over when the transfer
//! is complete), progress callbacks and low-speed timeouts (an overall timeout applies).

use super::*;
use std::collections::VecDeque;
use std::ffi::{CStr, CString};
use std::io::{Read, Write};
use std::os::raw::{c_char, c_int, c_long, c_uint, c_void};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// The command that makes the requests (`RUSTOS_CURL` overrides it, for tests).
fn curl_program() -> String {
    std::env::var("RUSTOS_CURL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "curl".to_string())
}

/// `curl` processes of one multi handle at once; further transfers wait their turn. Cargo asks
/// for hundreds of downloads together and counts on libcurl to queue them on a few connections.
/// Here each is a process, and costs cargo several of its 256 handles.
const AT_ONCE: usize = 8;

/// Longest a transfer may take when the caller set no limit.
const DEFAULT_TIMEOUT_S: u64 = 900;
const MAX_REDIRECTS: i64 = 50;
const CHUNK: usize = 16 * 1024;

// ---- the handle ----

struct Easy {
    url: Option<String>,
    headers: Vec<String>,
    custom_request: Option<String>,
    nobody: bool,
    post: bool,
    put: bool,
    upload: bool,
    http_get: bool,
    postfields: *const c_char,
    postfields_copy: Option<Vec<u8>>,
    postfield_size: i64,
    infilesize: i64,
    user_agent: Option<String>,
    follow: bool,
    max_redirs: i64,
    timeout_ms: u64,
    connect_timeout_ms: u64,
    cainfo: Option<String>,
    verify_peer: bool,
    /// Callbacks: the function (0: none) and the pointer it is given.
    write_fn: usize,
    write_data: *mut c_void,
    header_fn: usize,
    header_data: *mut c_void,
    read_fn: usize,
    read_data: *mut c_void,
    private: *mut c_void,
    error_buffer: *mut c_char,
    // What the last transfer found out.
    response_code: c_long,
    effective_url: CString,
    redirect_url: Option<CString>,
    content_type: Option<CString>,
    size_download: f64,
    header_size: c_long,
    content_length: f64,
    total_time: f64,
    redirect_count: c_long,
    request_size: c_long,
    in_multi: bool,
}

impl Easy {
    fn new() -> Easy {
        Easy {
            url: None,
            headers: Vec::new(),
            custom_request: None,
            nobody: false,
            post: false,
            put: false,
            upload: false,
            http_get: false,
            postfields: std::ptr::null(),
            postfields_copy: None,
            postfield_size: -1,
            infilesize: -1,
            user_agent: None,
            follow: false,
            max_redirs: -1,
            timeout_ms: 0,
            connect_timeout_ms: 0,
            cainfo: None,
            verify_peer: true,
            write_fn: 0,
            write_data: std::ptr::null_mut(),
            header_fn: 0,
            header_data: std::ptr::null_mut(),
            read_fn: 0,
            read_data: std::ptr::null_mut(),
            private: std::ptr::null_mut(),
            error_buffer: std::ptr::null_mut(),
            response_code: 0,
            effective_url: CString::default(),
            redirect_url: None,
            content_type: None,
            size_download: 0.0,
            header_size: 0,
            content_length: -1.0,
            total_time: 0.0,
            redirect_count: 0,
            request_size: 0,
            in_multi: false,
        }
    }
}

// ---- one request, as the thread that makes it sees it ----

#[derive(Clone)]
struct Request {
    url: String,
    headers: Vec<String>,
    method: String,
    nobody: bool,
    body: Option<Vec<u8>>,
    user_agent: Option<String>,
    follow: bool,
    max_redirs: i64,
    timeout: Duration,
    cainfo: Option<String>,
    verify_peer: bool,
}

#[derive(Default)]
struct Response {
    code: CURLcode,
    message: String,
    status: c_long,
    /// The header lines of every hop, each block ending with the empty line.
    header_lines: Vec<Vec<u8>>,
    header_bytes: usize,
    body: Vec<u8>,
    effective_url: String,
    redirect_url: Option<String>,
    content_type: Option<String>,
    content_length: f64,
    redirects: c_long,
    request_size: c_long,
    elapsed: f64,
}

/// libcurl's own error numbers for what the `curl` command's exit status tells us.
fn code_for_exit(status: i32) -> CURLcode {
    match status {
        0 => CURLE_OK,
        2 | 3 => CURLE_URL_MALFORMAT,
        6 => CURLE_COULDNT_RESOLVE_HOST,
        7 => CURLE_COULDNT_CONNECT,
        28 => CURLE_OPERATION_TIMEDOUT,
        35 => CURLE_SSL_CONNECT_ERROR,
        60 => CURLE_PEER_FAILED_VERIFICATION,
        _ => CURLE_RECV_ERROR,
    }
}

/// `location` resolved against `base` (both with a scheme).
fn resolve(base: &str, location: &str) -> String {
    if location.contains("://") {
        return location.to_string();
    }
    let (scheme, rest) = base.split_once("://").unwrap_or(("http", base));
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if let Some(net) = location.strip_prefix("//") {
        return format!("{scheme}://{net}");
    }
    if location.starts_with('/') {
        return format!("{scheme}://{authority}{location}");
    }
    let dir = &path[..path.rfind('/').map_or(0, |i| i + 1)];
    format!("{scheme}://{authority}{dir}{location}")
}

/// Split what `curl -i` printed into the header block and the body. A line ends with CRLF or LF.
fn split_response(out: &[u8]) -> Option<(Vec<Vec<u8>>, &[u8])> {
    let mut lines = Vec::new();
    let mut pos = 0;
    loop {
        let nl = out[pos..].iter().position(|&b| b == b'\n')?;
        let mut line = out[pos..pos + nl].to_vec();
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        pos += nl + 1;
        if line.is_empty() {
            lines.push(b"\r\n".to_vec());
            return Some((lines, &out[pos..]));
        }
        line.extend_from_slice(b"\r\n");
        lines.push(line);
    }
}

fn header_value<'a>(lines: &'a [Vec<u8>], name: &str) -> Option<&'a str> {
    lines.iter().find_map(|l| {
        let s = std::str::from_utf8(l).ok()?;
        let (n, v) = s.split_once(':')?;
        n.eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

fn transfer(mut req: Request) -> Response {
    let started = Instant::now();
    let mut resp = Response { content_length: -1.0, ..Default::default() };
    let deadline = started + req.timeout;
    let mut hops = 0;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            resp.code = CURLE_OPERATION_TIMEDOUT;
            resp.message = "operation timed out".into();
            break;
        }
        let mut cmd = Command::new(curl_program());
        cmd.args(["-sS", "-i", "-m"]).arg(left.as_secs().max(1).to_string());
        if let Some(ua) = &req.user_agent {
            cmd.arg("-A").arg(ua);
        }
        for h in &req.headers {
            // A header without a value ("Name:") removes a default header in libcurl: nothing to
            // remove here.
            if h.contains(':') && !h.ends_with(':') && !h.contains(['\r', '\n']) {
                cmd.arg("-H").arg(h);
            }
        }
        if let Some(ca) = &req.cainfo {
            cmd.arg("--cacert").arg(ca);
        }
        if !req.verify_peer {
            cmd.arg("-k");
        }
        if req.nobody {
            cmd.arg("-I");
        } else if req.method != "GET" || req.body.is_some() {
            cmd.arg("-X").arg(&req.method);
        }
        if req.body.is_some() {
            cmd.arg("--data-binary").arg("@-");
        }
        cmd.arg(&req.url);
        cmd.stdin(if req.body.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                resp.code = CURLE_COULDNT_CONNECT;
                resp.message = format!("cannot run {}: {e}", curl_program());
                break;
            }
        };
        let body = req.body.take();
        // The body goes in on a thread of its own: the command may answer (or fail) before it has
        // read everything, and its output must be read meanwhile.
        let feeder = child.stdin.take().zip(body.clone()).map(|(mut pipe, data)| std::thread::spawn(move || pipe.write_all(&data)));
        let mut stderr = child.stderr.take().expect("piped");
        let errors = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = stderr.read_to_string(&mut s);
            s
        });
        let mut out = Vec::new();
        let _ = child.stdout.take().expect("piped").read_to_end(&mut out);
        let status = child.wait().ok().and_then(|s| s.code()).unwrap_or(255);
        if let Some(f) = feeder {
            let _ = f.join();
        }
        let message = errors.join().unwrap_or_default().trim().to_string();
        resp.request_size += req.url.len() as c_long + 64;
        req.body = body;
        if status != 0 {
            resp.code = code_for_exit(status);
            resp.message = message;
            break;
        }
        let Some((lines, content)) = split_response(&out) else {
            resp.code = CURLE_RECV_ERROR;
            resp.message = "the server's answer has no header".into();
            break;
        };
        let status_line = std::str::from_utf8(&lines[0]).unwrap_or("");
        resp.status = status_line.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
        resp.header_bytes += lines.iter().map(Vec::len).sum::<usize>();
        resp.effective_url = req.url.clone();
        resp.content_type = header_value(&lines, "content-type").map(String::from);
        resp.content_length = header_value(&lines, "content-length").and_then(|v| v.parse().ok()).unwrap_or(content.len() as f64);
        let location = header_value(&lines, "location").map(|l| resolve(&req.url, l));
        resp.header_lines.push(lines.concat());
        let redirect = matches!(resp.status, 301 | 302 | 303 | 307 | 308) && location.is_some();
        if redirect && req.follow {
            hops += 1;
            let limit = if req.max_redirs < 0 { MAX_REDIRECTS } else { req.max_redirs };
            if hops > limit {
                resp.code = CURLE_TOO_MANY_REDIRECTS;
                resp.message = format!("maximum ({limit}) redirects followed");
                break;
            }
            // As libcurl does: 301, 302 and 303 turn a POST into a GET.
            if matches!(resp.status, 301..=303) && req.method != "GET" && req.method != "HEAD" {
                req.method = "GET".into();
                req.body = None;
            }
            req.url = location.unwrap();
            resp.redirects = hops as c_long;
            continue;
        }
        resp.redirect_url = if redirect { location } else { None };
        resp.body = content.to_vec();
        resp.code = CURLE_OK;
        break;
    }
    resp.elapsed = started.elapsed().as_secs_f64();
    resp
}

// ---- turning a handle into a request, and a response back into callbacks ----

unsafe fn cstr(p: *const c_char) -> Option<String> {
    // SAFETY: the caller passes a NUL-terminated string (as the libcurl API demands).
    (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
}

/// The request for a handle's present settings. Runs on the thread that owns the handle (it may
/// call the read callback).
unsafe fn request_of(e: &mut Easy) -> Result<Request, CURLcode> {
    let url = e.url.clone().ok_or(CURLE_URL_MALFORMAT)?;
    // The data to send: a body set up front, or what the read callback hands over.
    let mut body: Option<Vec<u8>> = None;
    if !e.postfields.is_null() {
        // SAFETY: libcurl's contract: `postfields` points to `postfield_size` bytes, or to a
        // NUL-terminated string when the size was not set.
        let data = unsafe {
            if e.postfield_size >= 0 { std::slice::from_raw_parts(e.postfields.cast::<u8>(), e.postfield_size as usize).to_vec() } else { CStr::from_ptr(e.postfields).to_bytes().to_vec() }
        };
        body = Some(data);
    } else if let Some(copy) = &e.postfields_copy {
        body = Some(copy.clone());
    } else if (e.upload || e.put || e.post) && e.read_fn != 0 {
        // SAFETY: the function came from CURLOPT_READFUNCTION, whose type is `curl_read_callback`.
        let read: curl_read_callback = unsafe { std::mem::transmute(e.read_fn) };
        let read_data = e.read_data;
        let mut data = Vec::new();
        let mut buf = vec![0u8; CHUNK];
        loop {
            let n = read(buf.as_mut_ptr().cast(), 1, buf.len(), read_data);
            if n == 0 {
                break;
            }
            if n > buf.len() {
                return Err(CURLE_ABORTED_BY_CALLBACK);
            }
            data.extend_from_slice(&buf[..n]);
            if e.infilesize >= 0 && data.len() as i64 >= e.infilesize {
                break;
            }
        }
        body = Some(data);
    }
    let method = if let Some(m) = &e.custom_request {
        m.clone()
    } else if e.nobody {
        "HEAD".into()
    } else if e.upload || e.put {
        "PUT".into()
    } else if e.post || (body.is_some() && !e.http_get) {
        "POST".into()
    } else {
        "GET".into()
    };
    let ms = |v: u64, default: u64| Duration::from_millis(if v == 0 { default } else { v });
    Ok(Request {
        url,
        headers: e.headers.clone(),
        method,
        nobody: e.nobody && e.custom_request.is_none(),
        body,
        user_agent: e.user_agent.clone(),
        follow: e.follow,
        max_redirs: e.max_redirs,
        timeout: ms(e.timeout_ms, DEFAULT_TIMEOUT_S * 1000),
        cainfo: e.cainfo.clone(),
        verify_peer: e.verify_peer,
    })
}

/// Hand a finished transfer to the callbacks and record what libcurl would report. The result
/// code is what the transfer returns.
unsafe fn deliver(e: &mut Easy, mut resp: Response) -> CURLcode {
    e.response_code = resp.status;
    e.effective_url = CString::new(resp.effective_url.replace('\0', "")).unwrap_or_default();
    e.redirect_url = resp.redirect_url.and_then(|u| CString::new(u).ok());
    e.content_type = resp.content_type.and_then(|u| CString::new(u).ok());
    e.size_download = resp.body.len() as f64;
    e.header_size = resp.header_bytes as c_long;
    e.content_length = resp.content_length;
    e.total_time = resp.elapsed;
    e.redirect_count = resp.redirects;
    e.request_size = resp.request_size;
    let mut code = resp.code;
    if code == CURLE_OK {
        if e.header_fn != 0 {
            // SAFETY: from CURLOPT_HEADERFUNCTION, a `curl_write_callback`.
            let f: curl_write_callback = unsafe { std::mem::transmute(e.header_fn) };
            'headers: for block in &resp.header_lines {
                for line in block.split_inclusive(|&b| b == b'\n') {
                    if f(line.as_ptr() as *mut c_char, 1, line.len(), e.header_data) != line.len() {
                        code = CURLE_WRITE_ERROR;
                        break 'headers;
                    }
                }
            }
        }
    }
    if code == CURLE_OK && !e.nobody {
        if e.write_fn != 0 {
            // SAFETY: from CURLOPT_WRITEFUNCTION, a `curl_write_callback`.
            let f: curl_write_callback = unsafe { std::mem::transmute(e.write_fn) };
            for chunk in resp.body.chunks(CHUNK) {
                if f(chunk.as_ptr() as *mut c_char, 1, chunk.len(), e.write_data) != chunk.len() {
                    code = CURLE_WRITE_ERROR;
                    break;
                }
            }
        }
    }
    resp.body = Vec::new();
    if code != CURLE_OK && !e.error_buffer.is_null() {
        let msg = if resp.message.is_empty() { "transfer failed".to_string() } else { resp.message };
        let bytes = msg.as_bytes();
        let n = bytes.len().min(255);
        // SAFETY: libcurl's contract: the error buffer has room for CURL_ERROR_SIZE (256) bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), e.error_buffer.cast::<u8>(), n);
            *e.error_buffer.add(n) = 0;
        }
    }
    code
}

// ---- the easy interface ----

#[unsafe(no_mangle)]
pub extern "C" fn curl_global_init(_flags: c_long) -> CURLcode {
    CURLE_OK
}

#[unsafe(no_mangle)]
pub extern "C" fn curl_global_cleanup() {}

#[unsafe(no_mangle)]
pub extern "C" fn curl_easy_init() -> *mut CURL {
    Box::into_raw(Box::new(Easy::new())).cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn curl_easy_cleanup(h: *mut CURL) {
    if !h.is_null() {
        // SAFETY: `h` came from `curl_easy_init`.
        drop(unsafe { Box::from_raw(h.cast::<Easy>()) });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn curl_easy_reset(h: *mut CURL) -> CURLcode {
    // SAFETY: `h` is a live handle from `curl_easy_init`.
    let e = unsafe { &mut *h.cast::<Easy>() };
    let in_multi = e.in_multi;
    *e = Easy::new();
    e.in_multi = in_multi;
    CURLE_OK
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn curl_easy_perform(h: *mut CURL) -> CURLcode {
    // SAFETY: `h` is a live handle from `curl_easy_init`.
    let e = unsafe { &mut *h.cast::<Easy>() };
    // SAFETY: as in `request_of`.
    let req = match unsafe { request_of(e) } {
        Ok(r) => r,
        Err(code) => return code,
    };
    let resp = transfer(req);
    // SAFETY: the callbacks were registered by the caller.
    unsafe { deliver(e, resp) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn curl_easy_setopt(h: *mut CURL, option: CURLoption, mut args: ...) -> CURLcode {
    // SAFETY: `h` is a live handle from `curl_easy_init`.
    let e = unsafe { &mut *h.cast::<Easy>() };
    // libcurl encodes the type of an option's argument in its number.
    // SAFETY: the caller passes the argument type that goes with `option` (the libcurl contract).
    unsafe {
        match option {
            o if o < 10000 => {
                let v: c_long = args.next_arg();
                set_long(e, o, v);
            }
            o if o >= 30000 && o < 40000 => {
                let v: i64 = args.next_arg();
                match o {
                    CURLOPT_POSTFIELDSIZE_LARGE => e.postfield_size = v,
                    CURLOPT_INFILESIZE_LARGE => e.infilesize = v,
                    _ => {}
                }
            }
            o => {
                let v: *mut c_void = args.next_arg();
                set_pointer(e, o, v);
            }
        }
    }
    CURLE_OK
}

fn set_long(e: &mut Easy, option: CURLoption, v: c_long) {
    match option {
        CURLOPT_NOBODY => e.nobody = v != 0,
        CURLOPT_POST => e.post = v != 0,
        CURLOPT_PUT => e.put = v != 0,
        CURLOPT_UPLOAD => e.upload = v != 0,
        CURLOPT_HTTPGET => {
            e.http_get = v != 0;
            if v != 0 {
                e.post = false;
                e.put = false;
                e.upload = false;
                e.nobody = false;
                e.postfields = std::ptr::null();
                e.postfields_copy = None;
            }
        }
        CURLOPT_FOLLOWLOCATION => e.follow = v != 0,
        CURLOPT_MAXREDIRS => e.max_redirs = v,
        CURLOPT_TIMEOUT => e.timeout_ms = (v.max(0) as u64) * 1000,
        CURLOPT_TIMEOUT_MS => e.timeout_ms = v.max(0) as u64,
        CURLOPT_CONNECTTIMEOUT => e.connect_timeout_ms = (v.max(0) as u64) * 1000,
        CURLOPT_CONNECTTIMEOUT_MS => e.connect_timeout_ms = v.max(0) as u64,
        CURLOPT_SSL_VERIFYPEER => e.verify_peer = v != 0,
        CURLOPT_POSTFIELDSIZE => e.postfield_size = v as i64,
        CURLOPT_INFILESIZE => e.infilesize = v as i64,
        _ => {} // everything else (HTTP version, TCP options, verbosity...) has no effect here
    }
}

unsafe fn set_pointer(e: &mut Easy, option: CURLoption, v: *mut c_void) {
    // SAFETY: strings are NUL-terminated and lists are `curl_slist`s, per the libcurl contract.
    unsafe {
        match option {
            CURLOPT_URL => e.url = cstr(v.cast()),
            CURLOPT_USERAGENT => e.user_agent = cstr(v.cast()),
            CURLOPT_CUSTOMREQUEST => e.custom_request = cstr(v.cast()),
            CURLOPT_CAINFO => e.cainfo = cstr(v.cast()),
            CURLOPT_HTTPHEADER => {
                e.headers.clear();
                let mut node = v.cast::<curl_slist>();
                while !node.is_null() {
                    if let Some(s) = cstr((*node).data) {
                        e.headers.push(s);
                    }
                    node = (*node).next;
                }
            }
            CURLOPT_POSTFIELDS => {
                e.postfields = v.cast();
                e.postfields_copy = None;
            }
            CURLOPT_COPYPOSTFIELDS => {
                let size = if e.postfield_size >= 0 { e.postfield_size as usize } else if v.is_null() { 0 } else { CStr::from_ptr(v.cast()).to_bytes().len() };
                e.postfields_copy = (!v.is_null()).then(|| std::slice::from_raw_parts(v.cast::<u8>(), size).to_vec());
                e.postfields = std::ptr::null();
            }
            CURLOPT_WRITEFUNCTION => e.write_fn = v as usize,
            CURLOPT_WRITEDATA => e.write_data = v,
            CURLOPT_HEADERFUNCTION => e.header_fn = v as usize,
            CURLOPT_HEADERDATA => e.header_data = v,
            CURLOPT_READFUNCTION => e.read_fn = v as usize,
            CURLOPT_READDATA => e.read_data = v,
            CURLOPT_PRIVATE => e.private = v,
            CURLOPT_ERRORBUFFER => e.error_buffer = v.cast(),
            _ => {}
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn curl_easy_getinfo(h: *mut CURL, info: CURLINFO, mut args: ...) -> CURLcode {
    // SAFETY: `h` is a live handle from `curl_easy_init`.
    let e = unsafe { &*h.cast::<Easy>() };
    // SAFETY: the caller passes a pointer to the type that goes with `info` (libcurl contract).
    unsafe {
        let out: *mut c_void = args.next_arg();
        match info & CURLINFO_TYPEMASK {
            CURLINFO_STRING => {
                let p: *const c_char = match info {
                    CURLINFO_EFFECTIVE_URL => e.effective_url.as_ptr(),
                    CURLINFO_REDIRECT_URL => e.redirect_url.as_ref().map_or(std::ptr::null(), |c| c.as_ptr()),
                    CURLINFO_CONTENT_TYPE => e.content_type.as_ref().map_or(std::ptr::null(), |c| c.as_ptr()),
                    // Numbered among the strings in curl.h; the multi interface finds its handle with it.
                    CURLINFO_PRIVATE => e.private.cast_const().cast(),
                    _ => std::ptr::null(),
                };
                *out.cast::<*const c_char>() = p;
            }
            CURLINFO_LONG => {
                *out.cast::<c_long>() = match info {
                    CURLINFO_RESPONSE_CODE => e.response_code,
                    CURLINFO_HEADER_SIZE => e.header_size,
                    CURLINFO_REDIRECT_COUNT => e.redirect_count,
                    CURLINFO_REQUEST_SIZE => e.request_size,
                    CURLINFO_NUM_CONNECTS => 1,
                    _ => 0,
                };
            }
            CURLINFO_DOUBLE => {
                *out.cast::<f64>() = match info {
                    CURLINFO_TOTAL_TIME => e.total_time,
                    CURLINFO_SIZE_DOWNLOAD => e.size_download,
                    CURLINFO_CONTENT_LENGTH_DOWNLOAD => e.content_length,
                    _ => 0.0,
                };
            }
            CURLINFO_SLIST => *out.cast::<*mut curl_slist>() = std::ptr::null_mut(),
            _ => *out.cast::<i64>() = 0,
        }
    }
    CURLE_OK
}

fn error_text(code: CURLcode) -> &'static [u8] {
    match code {
        CURLE_OK => b"No error\0",
        CURLE_URL_MALFORMAT => b"URL using bad/illegal format or missing URL\0",
        CURLE_COULDNT_RESOLVE_HOST => b"Could not resolve hostname\0",
        CURLE_COULDNT_CONNECT => b"Could not connect to server\0",
        CURLE_OPERATION_TIMEDOUT => b"Timeout was reached\0",
        CURLE_SSL_CONNECT_ERROR => b"SSL connect error\0",
        CURLE_PEER_FAILED_VERIFICATION => b"SSL peer certificate or SSH remote key was not OK\0",
        CURLE_WRITE_ERROR => b"Failed writing received data to disk/application\0",
        CURLE_TOO_MANY_REDIRECTS => b"Number of redirects hit maximum amount\0",
        CURLE_ABORTED_BY_CALLBACK => b"Operation was aborted by an application callback\0",
        _ => b"Failure when receiving data from the peer\0",
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn curl_easy_strerror(code: CURLcode) -> *const c_char {
    error_text(code).as_ptr().cast()
}

// ---- lists and version ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn curl_slist_append(list: *mut curl_slist, data: *const c_char) -> *mut curl_slist {
    // SAFETY: `data` is a NUL-terminated string; `list` is null or a list made here.
    let text = unsafe { CStr::from_ptr(data) }.to_owned();
    let node = Box::into_raw(Box::new(curl_slist { data: text.into_raw(), next: std::ptr::null_mut() }));
    if list.is_null() {
        return node;
    }
    let mut last = list;
    // SAFETY: the nodes were made by this function and are linked properly.
    unsafe {
        while !(*last).next.is_null() {
            last = (*last).next;
        }
        (*last).next = node;
    }
    list
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn curl_slist_free_all(mut list: *mut curl_slist) {
    while !list.is_null() {
        // SAFETY: nodes and their strings were allocated by `curl_slist_append`.
        unsafe {
            let node = Box::from_raw(list);
            list = node.next;
            drop(CString::from_raw(node.data));
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn curl_formfree(_form: *mut c_void) {}

struct VersionInfo(curl_version_info_data);
// SAFETY: the structure is only read, and holds pointers to static strings.
unsafe impl Sync for VersionInfo {}

static NO_PROTOCOLS: [usize; 3] = [0; 3];
static VERSION_INFO: VersionInfo = VersionInfo(curl_version_info_data {
    age: CURLVERSION_NOW,
    version: b"8.21.0-rustos\0".as_ptr().cast(),
    version_num: 0x081500,
    host: b"x86_64-unknown-rustos\0".as_ptr().cast(),
    features: CURL_VERSION_SSL,
    ssl_version: b"rustls (through curl)\0".as_ptr().cast(),
    ssl_version_num: 0,
    libz_version: std::ptr::null(),
    protocols: NO_PROTOCOLS.as_ptr().cast(),
    ares: std::ptr::null(),
    ares_num: 0,
    libidn: std::ptr::null(),
    iconv_ver_num: 0,
    libssh_version: std::ptr::null(),
    brotli_ver_num: 0,
    brotli_version: std::ptr::null(),
    nghttp2_ver_num: 0,
    nghttp2_version: std::ptr::null(),
    quic_version: std::ptr::null(),
    cainfo: std::ptr::null(),
    capath: std::ptr::null(),
    zstd_ver_num: 0,
    zstd_version: std::ptr::null(),
    hyper_version: std::ptr::null(),
    gsasl_version: std::ptr::null(),
    feature_names: NO_PROTOCOLS.as_ptr().cast(),
    rtmp_version: std::ptr::null(),
});

#[unsafe(no_mangle)]
pub extern "C" fn curl_version_info(_age: CURLversion) -> *const curl_version_info_data {
    &VERSION_INFO.0
}

#[unsafe(no_mangle)]
pub extern "C" fn curl_version() -> *const c_char {
    b"libcurl/8.21.0-rustos\0".as_ptr().cast()
}

// ---- the multi interface ----

struct Slot {
    response: Mutex<Option<Response>>,
}

struct Running {
    easy: *mut Easy,
    slot: Arc<Slot>,
}

/// A transfer that has no thread yet.
struct Waiting {
    easy: *mut Easy,
    slot: Arc<Slot>,
    request: Result<Request, CURLcode>,
}

struct Multi {
    /// Every unfinished transfer, the waiting ones included.
    running: Vec<Running>,
    waiting: VecDeque<Waiting>,
    /// Transfers that have a thread.
    active: Arc<AtomicUsize>,
    /// Finished handles and their results, to be read with `curl_multi_info_read`.
    done: VecDeque<(*mut Easy, CURLcode)>,
    /// What `curl_multi_info_read` returned last (valid until the next call).
    message: CURLMsg,
    /// Woken when a transfer finishes.
    wake: Arc<(Mutex<()>, Condvar)>,
}

#[unsafe(no_mangle)]
pub extern "C" fn curl_multi_init() -> *mut CURLM {
    let multi = Multi { running: Vec::new(), waiting: VecDeque::new(), active: Arc::new(AtomicUsize::new(0)), done: VecDeque::new(), message: CURLMsg { msg: 0, easy_handle: std::ptr::null_mut(), data: std::ptr::null_mut() }, wake: Arc::new((Mutex::new(()), Condvar::new())) };
    Box::into_raw(Box::new(multi)).cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn curl_multi_cleanup(m: *mut CURLM) -> CURLMcode {
    if !m.is_null() {
        // SAFETY: `m` came from `curl_multi_init`. Running transfers finish on their threads and
        // their results are dropped.
        drop(unsafe { Box::from_raw(m.cast::<Multi>()) });
    }
    CURLM_OK
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn curl_multi_add_handle(m: *mut CURLM, h: *mut CURL) -> CURLMcode {
    // SAFETY: both are live handles from the init functions.
    let (multi, easy) = unsafe { (&mut *m.cast::<Multi>(), h.cast::<Easy>()) };
    // SAFETY: as above.
    let e = unsafe { &mut *easy };
    if e.in_multi {
        return 7;
    }
    // SAFETY: as in `request_of`.
    let request = unsafe { request_of(e) };
    e.in_multi = true;
    let slot = Arc::new(Slot { response: Mutex::new(None) });
    multi.running.push(Running { easy, slot: slot.clone() });
    multi.waiting.push_back(Waiting { easy, slot, request });
    start_waiting(multi);
    CURLM_OK
}

/// Give threads to waiting transfers while there are fewer than [`AT_ONCE`]. A transfer's time
/// limit runs from here, not from when it was added.
fn start_waiting(multi: &mut Multi) {
    while multi.active.load(Ordering::SeqCst) < AT_ONCE {
        let Some(Waiting { slot, request, .. }) = multi.waiting.pop_front() else { break };
        multi.active.fetch_add(1, Ordering::SeqCst);
        let (wake, active) = (multi.wake.clone(), multi.active.clone());
        std::thread::spawn(move || {
            let resp = match request {
                Ok(req) => transfer(req),
                Err(code) => Response { code, message: "no URL".into(), ..Default::default() },
            };
            // Before the answer can be seen, so that whoever takes it can start the next one.
            active.fetch_sub(1, Ordering::SeqCst);
            *slot.response.lock().unwrap() = Some(resp);
            let _guard = wake.0.lock().unwrap();
            wake.1.notify_all();
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn curl_multi_remove_handle(m: *mut CURLM, h: *mut CURL) -> CURLMcode {
    // SAFETY: live handles.
    let multi = unsafe { &mut *m.cast::<Multi>() };
    let easy = h.cast::<Easy>();
    multi.running.retain(|r| r.easy != easy);
    multi.waiting.retain(|w| w.easy != easy);
    multi.done.retain(|d| d.0 != easy);
    // SAFETY: as above.
    unsafe { (*easy).in_multi = false };
    CURLM_OK
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn curl_multi_perform(m: *mut CURLM, running_handles: *mut c_int) -> CURLMcode {
    // SAFETY: `m` is a live multi handle.
    let multi = unsafe { &mut *m.cast::<Multi>() };
    let mut i = 0;
    while i < multi.running.len() {
        let finished = multi.running[i].slot.response.lock().unwrap().take();
        match finished {
            Some(resp) => {
                let r = multi.running.remove(i);
                // SAFETY: the handle is live while it is in the multi handle; callbacks run here, on
                // the caller's thread.
                let code = unsafe { deliver(&mut *r.easy, resp) };
                multi.done.push_back((r.easy, code));
            }
            None => i += 1,
        }
    }
    start_waiting(multi);
    // SAFETY: `running_handles` is a valid pointer (libcurl contract).
    unsafe { *running_handles = multi.running.len() as c_int };
    CURLM_OK
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn curl_multi_wait(m: *mut CURLM, _extra: *mut curl_waitfd, _nfds: c_uint, timeout_ms: c_int, ret: *mut c_int) -> CURLMcode {
    // SAFETY: `m` is a live multi handle.
    let multi = unsafe { &*m.cast::<Multi>() };
    if !ret.is_null() {
        // SAFETY: valid pointer (libcurl contract).
        unsafe { *ret = 0 };
    }
    let ready = |multi: &Multi| multi.running.iter().any(|r| r.slot.response.lock().unwrap().is_some());
    if multi.running.is_empty() || !multi.done.is_empty() {
        return CURLM_OK;
    }
    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(0) as u64);
    let wake = multi.wake.clone();
    let mut guard = wake.0.lock().unwrap();
    while !ready(multi) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        guard = wake.1.wait_timeout(guard, left.min(Duration::from_millis(100))).unwrap().0;
    }
    CURLM_OK
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn curl_multi_info_read(m: *mut CURLM, queue: *mut c_int) -> *mut CURLMsg {
    // SAFETY: `m` is a live multi handle.
    let multi = unsafe { &mut *m.cast::<Multi>() };
    let next = multi.done.pop_front();
    // SAFETY: `queue` is a valid pointer (libcurl contract).
    unsafe { *queue = multi.done.len() as c_int };
    match next {
        Some((easy, code)) => {
            multi.message = CURLMsg { msg: CURLMSG_DONE, easy_handle: easy.cast(), data: code as usize as *mut c_void };
            &mut multi.message
        }
        None => std::ptr::null_mut(),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn curl_multi_timeout(m: *mut CURLM, ms: *mut c_long) -> CURLMcode {
    // SAFETY: valid handle and pointer.
    let multi = unsafe { &*m.cast::<Multi>() };
    // SAFETY: as above.
    unsafe { *ms = if multi.running.is_empty() && multi.done.is_empty() { -1 } else { 50 } };
    CURLM_OK
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn curl_multi_setopt(_m: *mut CURLM, _option: CURLMoption, mut _args: ...) -> CURLMcode {
    CURLM_OK
}

#[unsafe(no_mangle)]
pub extern "C" fn curl_multi_strerror(code: CURLMcode) -> *const c_char {
    match code {
        CURLM_OK => b"No error\0".as_ptr().cast(),
        7 => b"The easy handle is already added to a multi handle\0".as_ptr().cast(),
        _ => b"Unknown error\0".as_ptr().cast(),
    }
}
