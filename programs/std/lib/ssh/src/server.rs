//! The server side of SSH-2 as a sans-IO state machine (see the crate documentation).

use crate::packet::{Keys, Transport};
use crate::wire::{Reader, Writer};
use crate::common::{auth_signed_data, derive_keys, sha256};
use crate::keys;
use crate::{Error, msg, reason};
use ed25519_dalek::SigningKey;
use ed25519_dalek::ed25519::signature::Signer;
use ed25519_dalek::{Signature, VerifyingKey};
use std::collections::VecDeque;
use x25519_dalek::{X25519_BASEPOINT_BYTES, x25519};

pub const SERVER_VERSION: &str = "SSH-2.0-rustos_0.1";
const KEX: &str = "curve25519-sha256";
const KEX_LIBSSH: &str = "curve25519-sha256@libssh.org";
const HOST_KEY: &str = "ssh-ed25519";
const CIPHER: &str = "chacha20-poly1305@openssh.com";
const STRICT_SERVER: &str = "kex-strict-s-v00@openssh.com";
const STRICT_CLIENT: &str = "kex-strict-c-v00@openssh.com";
/// Password tries per connection.
const MAX_AUTH_FAILURES: u32 = 4;
/// Authentication requests of any kind (key queries included) per connection.
const MAX_AUTH_REQUESTS: u32 = 20;
/// Our receive window and the largest data packet we accept.
const WINDOW: u32 = 1 << 20;
const MAX_DATA: u32 = 32 * 1024;
/// Send a window adjustment when the window has fallen below this.
const ADJUST_BELOW: u32 = WINDOW / 2;

/// Checks passwords. `sshd` implements it with `/etc/shadow`.
pub trait Auth {
    /// Is `password` right for `user`? Take as long for a user that does not exist as for one that
    /// does.
    fn password(&mut self, user: &str, password: &str) -> bool;
    /// May `user` log in with the Ed25519 key `key` (is it in their `authorized_keys`)? The
    /// library checks that the client holds the private half.
    fn public_key(&mut self, _user: &str, _key: &[u8; 32]) -> bool {
        false
    }
}

/// What the client asked for or sent, in the order it happened.
#[derive(Debug, PartialEq, Eq, Clone)]
pub enum Event {
    /// The user proved who they are.
    Authenticated(String),
    /// A shell (`exec` is `None`) or one command was requested on the session channel. `pty` has
    /// the terminal type and size when one was asked for before.
    Session { exec: Option<String>, pty: Option<Pty> },
    Data(Vec<u8>),
    /// The terminal was resized.
    WindowChange { cols: u32, rows: u32 },
    /// The client has no more input.
    Eof,
    /// The client closed the channel.
    Closed,
}

#[derive(Debug, PartialEq, Eq, Clone)]
pub struct Pty {
    pub term: String,
    pub cols: u32,
    pub rows: u32,
}

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
enum Stage {
    /// Waiting for the client's identification line.
    Banner,
    /// Key exchange, first or repeated.
    Kex,
    /// Keys are in use; waiting for the client to ask for the authentication service.
    Service,
    /// Authenticating.
    Auth,
    /// Authenticated: the connection protocol.
    Connected,
}

/// One run of the key exchange.
struct Kex {
    server_init: Vec<u8>,
    client_init: Option<Vec<u8>>,
    /// The client's guess was wrong and it sent a packet after `KEXINIT` that must be dropped.
    skip: bool,
    sent_newkeys: bool,
    pending_recv: Option<Keys>,
}

struct Channel {
    /// The client's number for it.
    peer: u32,
    /// Bytes we may still send, and the biggest data packet the client takes.
    peer_window: u64,
    peer_max: u32,
    /// Our window, as the client sees it.
    window: u32,
    pty: Option<Pty>,
    started: bool,
    /// Output waiting for window or for the key exchange to finish, and the same for stderr.
    pending: VecDeque<u8>,
    pending_err: VecDeque<u8>,
    /// Exit status to send once everything is out.
    closing: Option<u32>,
    sent_close: bool,
    got_close: bool,
}

pub struct Server<A: Auth> {
    auth: A,
    host_key: SigningKey,
    random: Box<dyn FnMut(&mut [u8])>,
    stage: Stage,
    t: Transport,
    out: Vec<u8>,
    events: VecDeque<Event>,
    ident: Vec<u8>,
    client_version: Vec<u8>,
    kex: Option<Kex>,
    session_id: Option<[u8; 32]>,
    strict: bool,
    /// Packets received so far (strict mode needs to know that the first one was `KEXINIT`).
    received: u64,
    user: Option<String>,
    auth_failures: u32,
    auth_requests: u32,
    channel: Option<Channel>,
    closed: bool,
}

/// The first of the client's choices that we have too.
fn pick<'a>(client: &[&'a str], ours: &[&str]) -> Option<&'a str> {
    client.iter().copied().find(|c| ours.contains(c))
}

impl<A: Auth> Server<A> {
    /// `host_seed`: the 32 secret bytes of the Ed25519 host key. `random` supplies cookies,
    /// padding and the key exchange's secret.
    pub fn new(host_seed: &[u8; 32], auth: A, random: Box<dyn FnMut(&mut [u8])>) -> Server<A> {
        let mut s = Server {
            auth,
            host_key: SigningKey::from_bytes(host_seed),
            random,
            stage: Stage::Banner,
            t: Transport::new(),
            out: Vec::new(),
            events: VecDeque::new(),
            ident: Vec::new(),
            client_version: Vec::new(),
            kex: None,
            session_id: None,
            strict: false,
            received: 0,
            user: None,
            auth_failures: 0,
            auth_requests: 0,
            channel: None,
            closed: false,
        };
        s.out.extend_from_slice(SERVER_VERSION.as_bytes());
        s.out.extend_from_slice(b"\r\n");
        s.start_kex();
        s
    }

    /// The host key's public part, as in `ssh-ed25519 AAAA...` (the blob).
    pub fn host_key_blob(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.str(HOST_KEY).string(self.host_key.verifying_key().as_bytes());
        w.finish()
    }

    /// Bytes to send to the client (taken: the next call returns what came after).
    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.out)
    }

    pub fn has_output(&self) -> bool {
        !self.out.is_empty()
    }

    pub fn next_event(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    /// True once the connection is over (a disconnect, in either direction, or an error).
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    pub fn user(&self) -> Option<&str> {
        self.user.as_deref()
    }

    /// How much session output is waiting for the client's window (so the program can stop
    /// reading its terminal for a while).
    pub fn pending_len(&self) -> usize {
        self.channel.as_ref().map_or(0, |c| c.pending.len() + c.pending_err.len())
    }

    fn rand(&mut self, n: usize) -> Vec<u8> {
        let mut b = vec![0u8; n];
        (self.random)(&mut b);
        b
    }

    fn send(&mut self, payload: &[u8]) {
        self.t.encode(payload, &mut self.random, &mut self.out);
    }

    /// Say goodbye and stop.
    pub fn disconnect(&mut self, code: u32, text: &str) {
        if !self.closed {
            let mut w = Writer::new();
            w.byte(msg::DISCONNECT).u32(code).str(text).str("");
            self.send(&w.finish());
            self.closed = true;
        }
    }

    fn fail(&mut self, code: u32, e: Error) -> Error {
        let text = e.to_string();
        self.disconnect(code, &text);
        e
    }

    /// Bytes arrived from the client. Everything that can be done with them is done: replies are
    /// queued ([`take_output`](Self::take_output)) and what the client wants is in
    /// [`next_event`](Self::next_event). An error means the connection has been closed.
    pub fn receive(&mut self, mut data: &[u8]) -> Result<(), Error> {
        if self.closed {
            return Err(Error::Disconnected);
        }
        if self.stage == Stage::Banner {
            // The identification line ends at the first line feed.
            let take = data.iter().position(|&b| b == b'\n').map_or(data.len(), |i| i + 1);
            self.ident.extend_from_slice(&data[..take]);
            data = &data[take..];
            if self.ident.len() > 255 {
                return Err(self.fail(reason::PROTOCOL_ERROR, Error::Protocol("identification line too long")));
            }
            if self.ident.last() != Some(&b'\n') {
                return Ok(());
            }
            let line = String::from_utf8_lossy(&self.ident).trim_end_matches(['\r', '\n']).to_string();
            if !(line.starts_with("SSH-2.0-") || line.starts_with("SSH-1.99-")) {
                return Err(self.fail(reason::PROTOCOL_ERROR, Error::Protocol("not an SSH-2 client")));
            }
            self.client_version = line.into_bytes();
            self.stage = Stage::Kex;
        }
        self.t.feed(data);
        loop {
            match self.t.decode() {
                Ok(Some(p)) => {
                    if let Err(e) = self.handle(&p) {
                        let code = match e {
                            Error::NoCommonAlgorithm(_) => reason::KEY_EXCHANGE_FAILED,
                            Error::BadMac => reason::MAC_ERROR,
                            _ => reason::PROTOCOL_ERROR,
                        };
                        return Err(self.fail(code, e));
                    }
                    if self.closed {
                        return Ok(());
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    let code = if e == Error::BadMac { reason::MAC_ERROR } else { reason::PROTOCOL_ERROR };
                    return Err(self.fail(code, e));
                }
            }
        }
        self.pump();
        Ok(())
    }

    // ---- key exchange ----

    fn start_kex(&mut self) {
        let mut w = Writer::new();
        w.byte(msg::KEXINIT).raw(&self.rand(16));
        w.name_list(&[KEX, KEX_LIBSSH, STRICT_SERVER]).name_list(&[HOST_KEY]);
        w.name_list(&[CIPHER]).name_list(&[CIPHER]);
        w.name_list(&["hmac-sha2-256"]).name_list(&["hmac-sha2-256"]);
        w.name_list(&["none"]).name_list(&["none"]);
        w.name_list(&[]).name_list(&[]);
        w.boolean(false).u32(0);
        let init = w.finish();
        self.send(&init);
        self.kex = Some(Kex { server_init: init, client_init: None, skip: false, sent_newkeys: false, pending_recv: None });
    }

    fn handle_kexinit(&mut self, payload: &[u8]) -> Result<(), Error> {
        if self.kex.is_none() {
            // The client starts a new exchange: answer with our own list.
            self.start_kex();
        }
        let first = self.session_id.is_none();
        let mut r = Reader::new(payload);
        r.byte()?;
        r.raw(16)?;
        let kex = r.name_list()?;
        let host = r.name_list()?;
        let enc_c2s = r.name_list()?;
        let enc_s2c = r.name_list()?;
        for _ in 0..2 {
            r.name_list()?; // macs: not negotiated with an AEAD cipher
        }
        let (comp_c2s, comp_s2c) = (r.name_list()?, r.name_list()?);
        r.name_list()?;
        r.name_list()?;
        let guess = r.boolean()?;
        let kex_alg = pick(&kex, &[KEX, KEX_LIBSSH]).ok_or(Error::NoCommonAlgorithm("key exchange method"))?;
        pick(&host, &[HOST_KEY]).ok_or(Error::NoCommonAlgorithm("host key algorithm"))?;
        pick(&enc_c2s, &[CIPHER]).ok_or(Error::NoCommonAlgorithm("cipher"))?;
        pick(&enc_s2c, &[CIPHER]).ok_or(Error::NoCommonAlgorithm("cipher"))?;
        pick(&comp_c2s, &["none"]).ok_or(Error::NoCommonAlgorithm("compression"))?;
        pick(&comp_s2c, &["none"]).ok_or(Error::NoCommonAlgorithm("compression"))?;
        if first && kex.contains(&STRICT_CLIENT) {
            // The first packet of the connection must have been this KEXINIT: anything injected
            // before it (the Terrapin attack) would otherwise shift the sequence numbers.
            if self.received != 1 {
                return Err(Error::Protocol("strict key exchange: the first packet must be KEXINIT"));
            }
            self.strict = true;
        }
        let k = self.kex.as_mut().unwrap();
        // A wrong guess means the packet that follows the client's list is meant for another
        // algorithm: drop it.
        k.skip = guess && (kex.first() != Some(&kex_alg) || host.first() != Some(&HOST_KEY));
        k.client_init = Some(payload.to_vec());
        Ok(())
    }

    fn handle_ecdh_init(&mut self, payload: &[u8]) -> Result<(), Error> {
        let (client_init, server_init) = match &self.kex {
            Some(Kex { client_init: Some(c), server_init, .. }) => (c.clone(), server_init.clone()),
            _ => return Err(Error::Protocol("key exchange packet out of order")),
        };
        let mut r = Reader::new(payload);
        r.byte()?;
        let q_c: [u8; 32] = r.string()?.try_into().map_err(|_| Error::Malformed)?;
        let secret: [u8; 32] = self.rand(32).try_into().unwrap();
        let q_s = x25519(secret, X25519_BASEPOINT_BYTES);
        let k = x25519(secret, q_c);
        if k.iter().all(|&b| b == 0) {
            // A point of small order: the "shared" secret would be known to anyone.
            return Err(Error::Protocol("invalid key exchange value"));
        }
        let key_blob = self.host_key_blob();
        let mut kb = Writer::new();
        kb.mpint(&k);
        let k_mpint = kb.finish();
        let mut hw = Writer::new();
        hw.string(&self.client_version).string(SERVER_VERSION.as_bytes()).string(&client_init).string(&server_init).string(&key_blob).string(&q_c).string(&q_s).raw(&k_mpint);
        let h = sha256(&[&hw.finish()]);
        let session_id = *self.session_id.get_or_insert(h);
        let signature = self.host_key.sign(&h);
        let mut sig_blob = Writer::new();
        sig_blob.str(HOST_KEY).string(&signature.to_bytes());
        let mut reply = Writer::new();
        reply.byte(msg::KEX_ECDH_REPLY).string(&key_blob).string(&q_s).string(&sig_blob.finish());
        self.send(&reply.finish());

        let (c2s, s2c) = (derive_keys(&k_mpint, &h, &session_id, b'C'), derive_keys(&k_mpint, &h, &session_id, b'D'));
        // NEWKEYS goes out under the old keys; everything after it under the new ones.
        self.send(&[msg::NEWKEYS]);
        self.t.install_send(s2c, self.strict);
        let kex = self.kex.as_mut().unwrap();
        kex.sent_newkeys = true;
        kex.pending_recv = Some(c2s);
        Ok(())
    }

    fn handle_newkeys(&mut self) -> Result<(), Error> {
        let keys = match self.kex.as_mut() {
            Some(Kex { pending_recv: pending @ Some(_), sent_newkeys: true, .. }) => pending.take().unwrap(),
            _ => return Err(Error::Protocol("NEWKEYS out of order")),
        };
        self.t.install_recv(keys, self.strict);
        self.kex = None;
        if self.stage == Stage::Kex {
            self.stage = Stage::Service;
        }
        Ok(())
    }

    // ---- dispatch ----

    fn handle(&mut self, p: &[u8]) -> Result<(), Error> {
        let Some(&kind) = p.first() else { return Err(Error::Malformed) };
        self.received += 1;
        // Strict key exchange: the very first packet is KEXINIT, and nothing but key exchange
        // messages may come between KEXINIT and NEWKEYS.
        if let Some(k) = self.kex.as_mut() {
            if k.skip && kind != msg::KEXINIT && kind != msg::DISCONNECT {
                k.skip = false;
                return Ok(());
            }
            if self.strict && self.session_id.is_none() && !matches!(kind, msg::KEXINIT | msg::KEX_ECDH_INIT | msg::NEWKEYS | msg::DISCONNECT) {
                return Err(Error::Protocol("strict key exchange: unexpected message"));
            }
        }
        match kind {
            msg::DISCONNECT => {
                self.closed = true;
                self.events.push_back(Event::Closed);
                return Ok(());
            }
            msg::IGNORE | msg::DEBUG => return Ok(()),
            msg::UNIMPLEMENTED => return Ok(()),
            msg::KEXINIT => return self.handle_kexinit(p),
            msg::KEX_ECDH_INIT => return self.handle_ecdh_init(p),
            msg::NEWKEYS => return self.handle_newkeys(),
            _ => {}
        }
        if self.kex.is_some() && self.session_id.is_none() {
            return Err(Error::Protocol("message before the key exchange finished"));
        }
        match (self.stage, kind) {
            (Stage::Service, msg::SERVICE_REQUEST) => {
                let mut r = Reader::new(p);
                r.byte()?;
                let service = r.str()?;
                if service != "ssh-userauth" {
                    self.disconnect(reason::SERVICE_NOT_AVAILABLE, "service not available");
                    return Ok(());
                }
                let mut w = Writer::new();
                w.byte(msg::SERVICE_ACCEPT).str(service);
                self.send(&w.finish());
                self.stage = Stage::Auth;
                Ok(())
            }
            (Stage::Auth, msg::USERAUTH_REQUEST) => self.handle_userauth(p),
            (Stage::Connected, _) => self.handle_connection(kind, p),
            (Stage::Auth | Stage::Service, _) => {
                // Anything else before authentication: tell the client we do not know it.
                self.unimplemented();
                Ok(())
            }
            _ => Err(Error::Protocol("unexpected message")),
        }
    }

    fn unimplemented(&mut self) {
        // The number of the packet just handled.
        let seq = self.t.recv_seq().wrapping_sub(1);
        let mut w = Writer::new();
        w.byte(msg::UNIMPLEMENTED).u32(seq);
        self.send(&w.finish());
    }

    // ---- authentication ----

    fn auth_failure(&mut self) {
        let mut w = Writer::new();
        w.byte(msg::USERAUTH_FAILURE).name_list(&["publickey", "password"]).boolean(false);
        self.send(&w.finish());
    }

    fn handle_userauth(&mut self, p: &[u8]) -> Result<(), Error> {
        let mut r = Reader::new(p);
        r.byte()?;
        let user = r.str()?.to_string();
        let service = r.str()?;
        let method = r.str()?;
        if service != "ssh-connection" {
            self.disconnect(reason::SERVICE_NOT_AVAILABLE, "service not available");
            return Ok(());
        }
        self.auth_requests += 1;
        if self.auth_requests > MAX_AUTH_REQUESTS {
            self.disconnect(reason::NO_MORE_AUTH_METHODS, "too many authentication requests");
            return Ok(());
        }
        match method {
            "publickey" => {
                let signed = r.boolean()?;
                let algorithm = r.str()?;
                let blob = r.string()?;
                let key = if algorithm == keys::ALGORITHM { keys::parse_blob(blob) } else { None };
                let Some(key) = key else {
                    self.auth_failure();
                    return Ok(());
                };
                let allowed = self.auth.public_key(&user, &key);
                if !signed {
                    // A question: would this key do? Say so without bothering the client for a
                    // signature if the answer is no.
                    if allowed {
                        let mut w = Writer::new();
                        w.byte(msg::USERAUTH_PK_OK).str(algorithm).string(blob);
                        self.send(&w.finish());
                    } else {
                        self.auth_failure();
                    }
                    return Ok(());
                }
                // The signature covers the session id and what is being asked, so it cannot be
                // replayed on another connection or for another user.
                let sig_blob = r.string()?;
                let mut sr = Reader::new(sig_blob);
                let valid = allowed && sr.str()? == keys::ALGORITHM && {
                    let data = auth_signed_data(&self.session_id.unwrap_or_default(), &user, algorithm, blob);
                    match (VerifyingKey::from_bytes(&key), <[u8; 64]>::try_from(sr.string()?)) {
                        (Ok(vk), Ok(sig)) => vk.verify_strict(&data, &Signature::from_bytes(&sig)).is_ok(),
                        _ => false,
                    }
                };
                if valid {
                    self.send(&[msg::USERAUTH_SUCCESS]);
                    self.user = Some(user.clone());
                    self.stage = Stage::Connected;
                    self.events.push_back(Event::Authenticated(user));
                    return Ok(());
                }
                self.auth_failures += 1;
                if self.auth_failures >= MAX_AUTH_FAILURES {
                    self.disconnect(reason::NO_MORE_AUTH_METHODS, "too many authentication failures");
                    return Ok(());
                }
                self.auth_failure();
            }
            "password" => {
                let change = r.boolean()?;
                let password = r.str()?.to_string();
                if !change && self.auth.password(&user, &password) {
                    self.send(&[msg::USERAUTH_SUCCESS]);
                    self.user = Some(user.clone());
                    self.stage = Stage::Connected;
                    self.events.push_back(Event::Authenticated(user));
                    return Ok(());
                }
                self.auth_failures += 1;
                if self.auth_failures >= MAX_AUTH_FAILURES {
                    self.disconnect(reason::NO_MORE_AUTH_METHODS, "too many authentication failures");
                    return Ok(());
                }
                self.auth_failure();
            }
            // "none" and "publickey" (not supported yet) are how clients ask what is possible.
            _ => self.auth_failure(),
        }
        Ok(())
    }

    // ---- the connection protocol ----

    fn handle_connection(&mut self, kind: u8, p: &[u8]) -> Result<(), Error> {
        let mut r = Reader::new(p);
        r.byte()?;
        match kind {
            msg::USERAUTH_REQUEST => {
                // Already authenticated: the answer is success again.
                self.send(&[msg::USERAUTH_SUCCESS]);
            }
            msg::GLOBAL_REQUEST => {
                let _name = r.str()?;
                if r.boolean()? {
                    self.send(&[msg::REQUEST_FAILURE]);
                }
            }
            msg::CHANNEL_OPEN => {
                let kind = r.str()?;
                let (peer, window, max) = (r.u32()?, r.u32()?, r.u32()?);
                if kind != "session" || self.channel.is_some() {
                    let mut w = Writer::new();
                    // Unknown channel type, or administratively prohibited: one session only.
                    w.byte(msg::CHANNEL_OPEN_FAILURE).u32(peer).u32(if kind == "session" { 1 } else { 3 }).str("only one session channel").str("");
                    self.send(&w.finish());
                    return Ok(());
                }
                self.channel = Some(Channel { peer, peer_window: window as u64, peer_max: max.clamp(1, 1 << 20), window: WINDOW, pty: None, started: false, pending: VecDeque::new(), pending_err: VecDeque::new(), closing: None, sent_close: false, got_close: false });
                let mut w = Writer::new();
                w.byte(msg::CHANNEL_OPEN_CONFIRMATION).u32(peer).u32(0).u32(WINDOW).u32(MAX_DATA);
                self.send(&w.finish());
            }
            msg::CHANNEL_WINDOW_ADJUST => {
                let (_, add) = (r.u32()?, r.u32()?);
                if let Some(c) = self.channel.as_mut() {
                    c.peer_window += add as u64;
                }
            }
            msg::CHANNEL_DATA => {
                let _ = r.u32()?;
                let data = r.string()?;
                if data.len() as u32 > MAX_DATA || data.len() as u32 > self.channel.as_ref().map_or(0, |c| c.window) {
                    return Err(Error::Protocol("data beyond the window"));
                }
                if let Some(c) = self.channel.as_mut() {
                    c.window -= data.len() as u32;
                    let adjust = if c.window < ADJUST_BELOW {
                        let add = WINDOW - c.window;
                        c.window = WINDOW;
                        Some((c.peer, add))
                    } else {
                        None
                    };
                    self.events.push_back(Event::Data(data.to_vec()));
                    if let Some((peer, add)) = adjust {
                        let mut w = Writer::new();
                        w.byte(msg::CHANNEL_WINDOW_ADJUST).u32(peer).u32(add);
                        self.send(&w.finish());
                    }
                }
            }
            msg::CHANNEL_EXTENDED_DATA => {} // stderr from a client: nobody wants it
            msg::CHANNEL_EOF => {
                if self.channel.is_some() {
                    self.events.push_back(Event::Eof);
                }
            }
            msg::CHANNEL_CLOSE => {
                if let Some(c) = self.channel.as_mut() {
                    c.got_close = true;
                    if !c.sent_close {
                        c.sent_close = true;
                        let mut w = Writer::new();
                        w.byte(msg::CHANNEL_CLOSE).u32(c.peer);
                        let b = w.finish();
                        self.events.push_back(Event::Closed);
                        self.send(&b);
                    }
                    self.channel = None;
                }
            }
            msg::CHANNEL_REQUEST => self.handle_channel_request(&mut r)?,
            msg::CHANNEL_SUCCESS | msg::CHANNEL_FAILURE | msg::REQUEST_SUCCESS | msg::REQUEST_FAILURE => {}
            _ => self.unimplemented(),
        }
        Ok(())
    }

    fn handle_channel_request(&mut self, r: &mut Reader<'_>) -> Result<(), Error> {
        let _recipient = r.u32()?;
        let name = r.str()?;
        let want_reply = r.boolean()?;
        let Some(peer) = self.channel.as_ref().map(|c| c.peer) else { return Err(Error::Protocol("request for a channel that is not open")) };
        let mut ok = false;
        match name {
            "pty-req" => {
                let term = r.str()?.to_string();
                let (cols, rows) = (r.u32()?, r.u32()?);
                let c = self.channel.as_mut().unwrap();
                if !c.started {
                    c.pty = Some(Pty { term: term.chars().filter(|c| c.is_ascii_alphanumeric() || "-_.".contains(*c)).take(32).collect(), cols: cols.clamp(1, 1000), rows: rows.clamp(1, 1000) });
                    ok = true;
                }
            }
            "shell" | "exec" => {
                let exec = if name == "exec" { Some(r.str()?.to_string()) } else { None };
                let c = self.channel.as_mut().unwrap();
                if !c.started {
                    c.started = true;
                    let pty = c.pty.clone();
                    self.events.push_back(Event::Session { exec, pty });
                    ok = true;
                }
            }
            "window-change" => {
                let (cols, rows) = (r.u32()?, r.u32()?);
                if let Some(pty) = self.channel.as_mut().and_then(|c| c.pty.as_mut()) {
                    pty.cols = cols.clamp(1, 1000);
                    pty.rows = rows.clamp(1, 1000);
                    self.events.push_back(Event::WindowChange { cols: pty.cols, rows: pty.rows });
                }
                return Ok(()); // never answered
            }
            // "env" (we pass none on), "signal", "subsystem" (no sftp), forwarding: not offered.
            _ => {}
        }
        if want_reply {
            let mut w = Writer::new();
            w.byte(if ok { msg::CHANNEL_SUCCESS } else { msg::CHANNEL_FAILURE }).u32(peer);
            self.send(&w.finish());
        }
        Ok(())
    }

    // ---- sending on the session channel ----

    /// Queue terminal output for the client.
    pub fn send_data(&mut self, data: &[u8]) {
        if let Some(c) = self.channel.as_mut() {
            c.pending.extend(data);
        }
        self.pump();
    }

    /// Queue output for the client's standard error (a command without a terminal; with one
    /// there is no difference).
    pub fn send_stderr(&mut self, data: &[u8]) {
        if let Some(c) = self.channel.as_mut() {
            c.pending_err.extend(data);
        }
        self.pump();
    }

    /// Finish the session: once everything queued is out, send the exit status, end of file and
    /// close the channel.
    pub fn finish_session(&mut self, status: u32) {
        if let Some(c) = self.channel.as_mut() {
            c.closing.get_or_insert(status);
        }
        self.pump();
    }

    /// Send what the window and the state of the key exchange allow.
    pub fn pump(&mut self) {
        if self.kex.is_some() || self.closed || self.stage != Stage::Connected {
            return;
        }
        loop {
            let Some(c) = self.channel.as_mut() else { return };
            if c.sent_close {
                return;
            }
            let n = c.pending.len().min(c.peer_window.min(c.peer_max as u64) as usize);
            if n > 0 {
                let chunk: Vec<u8> = c.pending.drain(..n).collect();
                c.peer_window -= n as u64;
                let mut w = Writer::new();
                w.byte(msg::CHANNEL_DATA).u32(c.peer).string(&chunk);
                let b = w.finish();
                self.send(&b);
                continue;
            }
            let n = c.pending_err.len().min(c.peer_window.min(c.peer_max as u64) as usize);
            if n > 0 {
                let chunk: Vec<u8> = c.pending_err.drain(..n).collect();
                c.peer_window -= n as u64;
                let mut w = Writer::new();
                w.byte(msg::CHANNEL_EXTENDED_DATA).u32(c.peer).u32(1).string(&chunk);
                let b = w.finish();
                self.send(&b);
                continue;
            }
            if c.pending.is_empty() && c.pending_err.is_empty() {
                if let Some(status) = c.closing.take() {
                    let peer = c.peer;
                    c.sent_close = true;
                    let mut w = Writer::new();
                    w.byte(msg::CHANNEL_REQUEST).u32(peer).str("exit-status").boolean(false).u32(status);
                    self.send(&w.finish());
                    let mut w = Writer::new();
                    w.byte(msg::CHANNEL_EOF).u32(peer);
                    self.send(&w.finish());
                    let mut w = Writer::new();
                    w.byte(msg::CHANNEL_CLOSE).u32(peer);
                    self.send(&w.finish());
                }
            }
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};

    struct Passwords;
    impl Auth for Passwords {
        fn password(&mut self, user: &str, password: &str) -> bool {
            user == "alice" && password == "wonderland"
        }
    }

    fn rng(seed: u32) -> Box<dyn FnMut(&mut [u8])> {
        let mut x = seed | 1;
        Box::new(move |b: &mut [u8]| {
            for v in b {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                *v = (x >> 3) as u8;
            }
        })
    }

    /// An SSH client, just enough to drive the server: written from the RFCs and not sharing any
    /// logic with the server except the packet layer and the wire encoding.
    struct Client {
        t: Transport,
        random: Box<dyn FnMut(&mut [u8])>,
        out: Vec<u8>,
        strict: bool,
        session_id: Option<[u8; 32]>,
        client_init: Vec<u8>,
        banner: Vec<u8>,
        inbuf_banner_done: bool,
        host_key: Option<Vec<u8>>,
        /// Packets decoded and not yet looked at.
        got: VecDeque<Vec<u8>>,
    }

    impl Client {
        fn new(strict: bool) -> Client {
            let mut c = Client { t: Transport::new(), random: rng(77), out: Vec::new(), strict, session_id: None, client_init: Vec::new(), banner: Vec::new(), inbuf_banner_done: false, host_key: None, got: VecDeque::new() };
            c.out.extend_from_slice(b"SSH-2.0-testclient\r\n");
            c.kexinit();
            c
        }

        fn send(&mut self, p: &[u8]) {
            self.t.encode(p, &mut self.random, &mut self.out);
        }

        fn kexinit(&mut self) {
            let mut w = Writer::new();
            let mut cookie = [0u8; 16];
            (self.random)(&mut cookie);
            w.byte(msg::KEXINIT).raw(&cookie);
            let mut kex = vec!["curve25519-sha256"];
            if self.strict {
                kex.push("kex-strict-c-v00@openssh.com");
            }
            w.name_list(&kex).name_list(&["ssh-ed25519"]);
            w.name_list(&["chacha20-poly1305@openssh.com"]).name_list(&["chacha20-poly1305@openssh.com"]);
            w.name_list(&["hmac-sha2-256"]).name_list(&["hmac-sha2-256"]);
            w.name_list(&["none"]).name_list(&["none"]).name_list(&[]).name_list(&[]);
            w.boolean(false).u32(0);
            self.client_init = w.finish();
            let p = self.client_init.clone();
            self.send(&p);
        }

        /// Bytes from the server.
        fn feed(&mut self, mut data: &[u8]) {
            if !self.inbuf_banner_done {
                let n = data.iter().position(|&b| b == b'\n').map_or(data.len(), |i| i + 1);
                self.banner.extend_from_slice(&data[..n]);
                data = &data[n..];
                if self.banner.last() == Some(&b'\n') {
                    self.inbuf_banner_done = true;
                }
            }
            self.t.feed(data);
        }

        fn poll(&mut self) -> Result<(), Error> {
            while let Some(p) = self.t.decode()? {
                self.got.push_back(p);
            }
            Ok(())
        }

        fn expect(&mut self, kind: u8) -> Vec<u8> {
            self.poll().unwrap();
            loop {
                let p = self.got.pop_front().unwrap_or_else(|| panic!("no packet, wanted {kind}"));
                if p[0] == msg::IGNORE || p[0] == msg::CHANNEL_WINDOW_ADJUST {
                    continue;
                }
                assert_eq!(p[0], kind, "wanted message {kind}, got {}", p[0]);
                return p;
            }
        }

        /// The key exchange, after both sides sent their lists.
        fn key_exchange(&mut self, server: &mut Server<Passwords>) {
            let reply = server.take_output();
            self.feed(&reply);
            let server_init = self.expect(msg::KEXINIT);
            let secret: [u8; 32] = core::array::from_fn(|i| (i * 5 + 1) as u8);
            let q_c = x25519(secret, X25519_BASEPOINT_BYTES);
            let mut w = Writer::new();
            w.byte(msg::KEX_ECDH_INIT).string(&q_c);
            self.send(&w.finish());
            let out = std::mem::take(&mut self.out);
            server.receive(&out).unwrap();
            self.feed(&server.take_output());
            let rep = self.expect(msg::KEX_ECDH_REPLY);
            let mut r = Reader::new(&rep);
            r.byte().unwrap();
            let key_blob = r.string().unwrap().to_vec();
            let q_s: [u8; 32] = r.string().unwrap().try_into().unwrap();
            let sig_blob = r.string().unwrap().to_vec();
            let k = x25519(secret, q_s);
            let mut kb = Writer::new();
            kb.mpint(&k);
            let k_mpint = kb.finish();
            let mut hw = Writer::new();
            hw.string(&self.banner[..self.banner.len() - 2]).string(b"SSH-2.0-testclient").string(&server_init).string(&self.client_init).string(&key_blob).string(&q_c).string(&q_s).raw(&k_mpint);
            // The client's own identification and list go first.
            let mut hw2 = Writer::new();
            hw2.string(b"SSH-2.0-testclient").string(&self.banner[..self.banner.len() - 2]).string(&self.client_init).string(&server_init).string(&key_blob).string(&q_c).string(&q_s).raw(&k_mpint);
            let _ = hw;
            let h = sha256(&[&hw2.finish()]);
            // The signature must verify against the key the server announced.
            let mut kr = Reader::new(&key_blob);
            assert_eq!(kr.str().unwrap(), "ssh-ed25519");
            let vk = VerifyingKey::from_bytes(kr.string().unwrap().try_into().unwrap()).unwrap();
            let mut sr = Reader::new(&sig_blob);
            assert_eq!(sr.str().unwrap(), "ssh-ed25519");
            let sig = Signature::from_bytes(sr.string().unwrap().try_into().unwrap());
            vk.verify(&h, &sig).expect("host key signature");
            self.host_key = Some(key_blob);
            let session_id = *self.session_id.get_or_insert(h);
            let derive = |letter: u8| -> Keys {
                let first = sha256(&[&k_mpint, &h, &[letter], &session_id]);
                let second = sha256(&[&k_mpint, &h, &first]);
                let mut out = [0u8; 64];
                out[..32].copy_from_slice(&first);
                out[32..].copy_from_slice(&second);
                Keys::from_bytes(&out)
            };
            self.expect(msg::NEWKEYS);
            self.send(&[msg::NEWKEYS]);
            let strict = self.strict;
            self.t.install_recv(derive(b'D'), strict);
            self.t.install_send(derive(b'C'), strict);
            let out = std::mem::take(&mut self.out);
            server.receive(&out).unwrap();
        }

        /// Send a packet and let the server handle it; returns what it answered.
        fn call(&mut self, server: &mut Server<Passwords>, p: &[u8]) -> Result<(), Error> {
            self.send(p);
            let out = std::mem::take(&mut self.out);
            let r = server.receive(&out);
            let reply = server.take_output();
            self.feed(&reply);
            r
        }

        fn service_and_login(&mut self, server: &mut Server<Passwords>, user: &str, pw: &str) -> bool {
            let mut w = Writer::new();
            w.byte(msg::SERVICE_REQUEST).str("ssh-userauth");
            self.call(server, &w.finish()).unwrap();
            self.expect(msg::SERVICE_ACCEPT);
            let mut w = Writer::new();
            w.byte(msg::USERAUTH_REQUEST).str(user).str("ssh-connection").str("password").boolean(false).str(pw);
            self.call(server, &w.finish()).unwrap();
            self.poll().unwrap();
            let p = self.got.pop_front().unwrap();
            p[0] == msg::USERAUTH_SUCCESS
        }
    }

    fn connected() -> (Server<Passwords>, Client) {
        let mut s = Server::new(&[9u8; 32], Passwords, rng(5));
        let mut c = Client::new(true);
        let out = std::mem::take(&mut c.out);
        s.receive(&out).unwrap();
        c.key_exchange(&mut s);
        (s, c)
    }

    #[test]
    fn the_key_exchange_authenticates_the_server_and_agrees_on_keys() {
        let (mut s, mut c) = connected();
        assert!(c.strict && s.strict, "strict key exchange was negotiated");
        assert!(c.service_and_login(&mut s, "alice", "wonderland"));
        assert_eq!(s.next_event(), Some(Event::Authenticated("alice".into())));
        assert_eq!(s.user(), Some("alice"));
        // The announced key is the one the library reports.
        assert_eq!(c.host_key.as_deref(), Some(&s.host_key_blob()[..]));
    }

    #[test]
    fn without_strict_mode_it_works_too() {
        let mut s = Server::new(&[9u8; 32], Passwords, rng(5));
        let mut c = Client::new(false);
        let out = std::mem::take(&mut c.out);
        s.receive(&out).unwrap();
        c.key_exchange(&mut s);
        assert!(!s.strict);
        assert!(c.service_and_login(&mut s, "alice", "wonderland"));
    }

    #[test]
    fn wrong_passwords_are_refused_and_limited() {
        let (mut s, mut c) = connected();
        assert!(!c.service_and_login(&mut s, "alice", "nope"));
        for _ in 0..3 {
            let mut w = Writer::new();
            w.byte(msg::USERAUTH_REQUEST).str("mallory").str("ssh-connection").str("password").boolean(false).str("x");
            c.call(&mut s, &w.finish()).unwrap();
        }
        assert!(s.is_closed(), "after {MAX_AUTH_FAILURES} failures the connection ends");
        assert_eq!(s.next_event(), None, "nobody was authenticated");
        c.poll().unwrap();
        assert_eq!(c.got.back().unwrap()[0], msg::DISCONNECT);
    }

    #[test]
    fn connection_messages_before_login_are_not_acted_on() {
        let (mut s, mut c) = connected();
        let mut w = Writer::new();
        w.byte(msg::SERVICE_REQUEST).str("ssh-userauth");
        c.call(&mut s, &w.finish()).unwrap();
        let mut w = Writer::new();
        w.byte(msg::CHANNEL_OPEN).str("session").u32(0).u32(1000).u32(1000);
        c.call(&mut s, &w.finish()).unwrap();
        c.poll().unwrap();
        let kinds: Vec<u8> = c.got.iter().map(|p| p[0]).collect();
        assert_eq!(kinds, vec![msg::SERVICE_ACCEPT, msg::UNIMPLEMENTED]);
        assert!(s.channel.is_none());
    }

    fn open_shell(s: &mut Server<Passwords>, c: &mut Client) {
        assert!(c.service_and_login(s, "alice", "wonderland"));
        s.next_event();
        let mut w = Writer::new();
        w.byte(msg::CHANNEL_OPEN).str("session").u32(7).u32(100).u32(50);
        c.call(s, &w.finish()).unwrap();
        let conf = c.expect(msg::CHANNEL_OPEN_CONFIRMATION);
        let mut r = Reader::new(&conf);
        r.byte().unwrap();
        assert_eq!(r.u32().unwrap(), 7);
        let mut w = Writer::new();
        w.byte(msg::CHANNEL_REQUEST).u32(0).str("pty-req").boolean(true).str("xterm-256color").u32(100).u32(30).u32(0).u32(0).string(b"");
        c.call(s, &w.finish()).unwrap();
        c.expect(msg::CHANNEL_SUCCESS);
        let mut w = Writer::new();
        w.byte(msg::CHANNEL_REQUEST).u32(0).str("shell").boolean(true);
        c.call(s, &w.finish()).unwrap();
        c.expect(msg::CHANNEL_SUCCESS);
    }

    #[test]
    fn a_shell_session_moves_data_both_ways_within_the_windows() {
        let (mut s, mut c) = connected();
        open_shell(&mut s, &mut c);
        assert_eq!(s.next_event(), Some(Event::Session { exec: None, pty: Some(Pty { term: "xterm-256color".into(), cols: 100, rows: 30 }) }));
        // Keystrokes in.
        let mut w = Writer::new();
        w.byte(msg::CHANNEL_DATA).u32(0).string(b"ls\r");
        c.call(&mut s, &w.finish()).unwrap();
        assert_eq!(s.next_event(), Some(Event::Data(b"ls\r".to_vec())));
        // Output out: the client's window is 100 bytes and its packets 50.
        s.send_data(&[b'x'; 130]);
        let out = s.take_output();
        c.feed(&out);
        c.poll().unwrap();
        let sizes: Vec<usize> = c.got.iter().map(|p| Reader::new(&p[5..]).string().unwrap().len()).collect();
        assert_eq!(sizes, vec![50, 50], "the window allows 100 bytes in packets of at most 50");
        assert_eq!(s.pending_len(), 30);
        c.got.clear();
        // The client makes room.
        let mut w = Writer::new();
        w.byte(msg::CHANNEL_WINDOW_ADJUST).u32(0).u32(1000);
        c.call(&mut s, &w.finish()).unwrap();
        c.poll().unwrap();
        assert_eq!(c.got.len(), 1);
        assert_eq!(s.pending_len(), 0);
        // A window change.
        let mut w = Writer::new();
        w.byte(msg::CHANNEL_REQUEST).u32(0).str("window-change").boolean(false).u32(120).u32(40).u32(0).u32(0);
        c.call(&mut s, &w.finish()).unwrap();
        assert_eq!(s.next_event(), Some(Event::WindowChange { cols: 120, rows: 40 }));
    }

    #[test]
    fn finishing_sends_the_status_after_the_output_and_closes() {
        let (mut s, mut c) = connected();
        open_shell(&mut s, &mut c);
        s.send_data(b"bye\r\n");
        s.finish_session(3);
        c.feed(&s.take_output());
        c.poll().unwrap();
        let kinds: Vec<u8> = c.got.iter().map(|p| p[0]).collect();
        assert_eq!(kinds, vec![msg::CHANNEL_DATA, msg::CHANNEL_REQUEST, msg::CHANNEL_EOF, msg::CHANNEL_CLOSE]);
        let req = &c.got[1];
        let mut r = Reader::new(req);
        r.byte().unwrap();
        r.u32().unwrap();
        assert_eq!(r.str().unwrap(), "exit-status");
        r.boolean().unwrap();
        assert_eq!(r.u32().unwrap(), 3);
    }

    #[test]
    fn data_beyond_the_window_ends_the_connection() {
        let (mut s, mut c) = connected();
        open_shell(&mut s, &mut c);
        let mut w = Writer::new();
        w.byte(msg::CHANNEL_DATA).u32(0).string(&vec![0u8; (MAX_DATA + 1) as usize]);
        assert!(c.call(&mut s, &w.finish()).is_err());
        assert!(s.is_closed());
    }

    #[test]
    fn only_one_session_and_no_other_channel_types() {
        let (mut s, mut c) = connected();
        open_shell(&mut s, &mut c);
        let mut w = Writer::new();
        w.byte(msg::CHANNEL_OPEN).str("session").u32(8).u32(100).u32(50);
        c.call(&mut s, &w.finish()).unwrap();
        c.expect(msg::CHANNEL_OPEN_FAILURE);
        let mut w = Writer::new();
        w.byte(msg::CHANNEL_OPEN).str("direct-tcpip").u32(9).u32(100).u32(50);
        c.call(&mut s, &w.finish()).unwrap();
        c.expect(msg::CHANNEL_OPEN_FAILURE);
    }

    #[test]
    fn a_rekey_in_the_middle_of_a_session_works() {
        let (mut s, mut c) = connected();
        open_shell(&mut s, &mut c);
        s.next_event();
        // The client starts a new exchange; the server answers with its list and the
        // output queued meanwhile waits for the new keys.
        c.kexinit();
        let out = std::mem::take(&mut c.out);
        s.receive(&out).unwrap();
        s.send_data(b"during");
        assert_eq!(s.pending_len(), 6, "held back while the keys change");
        c.key_exchange(&mut s);
        s.pump();
        c.feed(&s.take_output());
        c.poll().unwrap();
        let data = c.got.iter().find(|p| p[0] == msg::CHANNEL_DATA).expect("the held output was sent");
        assert_eq!(Reader::new(&data[5..]).string().unwrap(), b"during");
        assert_eq!(s.user(), Some("alice"));
    }

    #[test]
    fn a_client_that_offers_nothing_in_common_is_told_so() {
        let mut s = Server::new(&[9u8; 32], Passwords, rng(5));
        let mut w = Writer::new();
        w.byte(msg::KEXINIT).raw(&[0; 16]);
        w.name_list(&["diffie-hellman-group1-sha1"]).name_list(&["ssh-rsa"]).name_list(&["3des-cbc"]).name_list(&["3des-cbc"]);
        w.name_list(&["hmac-sha1"]).name_list(&["hmac-sha1"]).name_list(&["none"]).name_list(&["none"]).name_list(&[]).name_list(&[]);
        w.boolean(false).u32(0);
        let mut t = Transport::new();
        let mut out = b"SSH-2.0-old\r\n".to_vec();
        t.encode(&w.finish(), &mut rng(1), &mut out);
        assert!(matches!(s.receive(&out), Err(Error::NoCommonAlgorithm(_))));
        assert!(s.is_closed());
    }

    #[test]
    fn garbage_instead_of_a_banner_is_refused() {
        let mut s = Server::new(&[9u8; 32], Passwords, rng(5));
        assert!(s.receive(b"GET / HTTP/1.1\r\n").is_err());
        let mut s = Server::new(&[9u8; 32], Passwords, rng(5));
        assert!(s.receive(&[b'A'; 300]).is_err(), "no line feed in 255 bytes");
    }

    #[test]
    fn a_small_order_point_is_rejected() {
        let mut s = Server::new(&[9u8; 32], Passwords, rng(5));
        let mut c = Client::new(true);
        let out = std::mem::take(&mut c.out);
        s.receive(&out).unwrap();
        c.feed(&s.take_output());
        let mut w = Writer::new();
        w.byte(msg::KEX_ECDH_INIT).string(&[0u8; 32]);
        assert!(c.call(&mut s, &w.finish()).is_err());
    }

    #[test]
    fn strict_mode_refuses_a_packet_injected_before_kexinit() {
        // Terrapin: an attacker slips an IGNORE in before the client's KEXINIT.
        let mut c = Client::new(true);
        let kexinit = std::mem::take(&mut c.out);
        let banner_len = b"SSH-2.0-testclient\r\n".len();
        let mut w = Writer::new();
        w.byte(msg::IGNORE).string(b"injected");
        let mut t = Transport::new();
        let mut injected = Vec::new();
        t.encode(&w.finish(), &mut rng(2), &mut injected);
        let mut stream = kexinit[..banner_len].to_vec();
        stream.extend(injected);
        stream.extend(&kexinit[banner_len..]);
        let mut s = Server::new(&[9u8; 32], Passwords, rng(5));
        assert!(matches!(s.receive(&stream), Err(Error::Protocol(_))));
        assert!(s.is_closed());
        // The same stream without the injection is fine.
        let mut s = Server::new(&[9u8; 32], Passwords, rng(5));
        assert!(s.receive(&kexinit).is_ok());
        assert!(s.strict);
    }

    #[test]
    fn strict_mode_refuses_ignore_during_the_first_exchange() {
        let mut s = Server::new(&[9u8; 32], Passwords, rng(5));
        let mut c = Client::new(true);
        let out = std::mem::take(&mut c.out);
        s.receive(&out).unwrap();
        let mut w = Writer::new();
        w.byte(msg::IGNORE).string(b"x");
        assert!(c.call(&mut s, &w.finish()).is_err());
    }
}
