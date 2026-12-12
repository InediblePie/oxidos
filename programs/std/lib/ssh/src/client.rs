//! The client side of SSH-2, the counterpart of [`crate::server`]: a sans-IO state machine for
//! one connection with one session channel (a shell, or one command). Feed it what the server
//! sends ([`Client::receive`]), send what it produces ([`Client::take_output`]) and read what
//! happened from [`Client::next_event`].
//!
//! Same algorithms as the server (curve25519-sha256, ssh-ed25519, chacha20-poly1305, strict key
//! exchange when the server offers it). Authentication tries the identity keys, then asks for a
//! password up to three times. Whether the server's host key is the right one is not for the
//! library to say: [`Credentials::host_key`] decides (`ssh` looks in `known_hosts`).

use crate::common::{auth_signed_data, derive_keys, sha256};
use crate::keys;
use crate::packet::Transport;
use crate::server::Pty;
use crate::wire::{Reader, Writer};
use crate::{Error, msg, reason};
use ed25519_dalek::ed25519::signature::Signer;
use ed25519_dalek::{Signature, SigningKey, VerifyingKey};
use std::collections::VecDeque;
use x25519_dalek::{X25519_BASEPOINT_BYTES, x25519};

pub const CLIENT_VERSION: &str = "SSH-2.0-rustos_0.1";
const KEX: &str = "curve25519-sha256";
const HOST_KEY: &str = "ssh-ed25519";
const CIPHER: &str = "chacha20-poly1305@openssh.com";
const STRICT_SERVER: &str = "kex-strict-s-v00@openssh.com";
const STRICT_CLIENT: &str = "kex-strict-c-v00@openssh.com";
const PASSWORD_TRIES: u32 = 3;
const WINDOW: u32 = 1 << 20;
const MAX_DATA: u32 = 32 * 1024;
const ADJUST_BELOW: u32 = WINDOW / 2;

/// What the user supplies: whom to trust and how to prove who they are.
pub trait Credentials {
    /// Is `key` the server's host key? `false` ends the connection.
    fn host_key(&mut self, key: &[u8; 32]) -> bool;
    /// The keys to offer, in order (read lazily, once, when authentication starts).
    fn identities(&mut self) -> Vec<SigningKey>;
    /// The password of `user@host`, or `None` to give up. `attempt` counts from 0.
    fn password(&mut self, user: &str, attempt: u32) -> Option<String>;
}

#[derive(Debug, PartialEq, Eq, Clone)]
pub enum Event {
    /// The server's message before login (`/etc/issue.net` and the like).
    Banner(String),
    /// Logged in; the channel is being opened.
    Authenticated,
    /// The shell or command is running: data may flow.
    Started,
    Data(Vec<u8>),
    Stderr(Vec<u8>),
    ExitStatus(u32),
    /// The command ended on a signal (its name, without `SIG`).
    ExitSignal(String),
    Eof,
    /// The channel is closed; the connection ends with it.
    Closed,
}

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
enum Stage {
    Banner,
    Kex,
    /// Waiting for the answer to the request for the `ssh-userauth` service.
    Service,
    /// An authentication request is out.
    Auth(AuthStep),
    Connected,
}

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
enum AuthStep {
    /// Asked whether the server takes this key.
    Query,
    /// Sent the signature.
    Signed,
    Password,
}

struct Kex {
    client_init: Vec<u8>,
    server_init: Option<Vec<u8>>,
    secret: [u8; 32],
    sent_init: bool,
    sent_newkeys: bool,
    got_newkeys_keys: Option<crate::packet::Keys>,
}

struct Channel {
    /// The server's number for it, once confirmed.
    peer: Option<u32>,
    peer_window: u64,
    peer_max: u32,
    window: u32,
    /// Replies still expected to `pty-req`, `shell`, `exec`.
    requests: u32,
    started: bool,
    pending: VecDeque<u8>,
    eof_wanted: bool,
    sent_eof: bool,
    sent_close: bool,
    resize: Option<(u32, u32)>,
}

pub struct Client<C: Credentials> {
    user: String,
    creds: C,
    pty: Option<Pty>,
    command: Option<String>,
    random: Box<dyn FnMut(&mut [u8])>,
    stage: Stage,
    t: Transport,
    out: Vec<u8>,
    events: VecDeque<Event>,
    ident: Vec<u8>,
    server_version: Vec<u8>,
    kex: Option<Kex>,
    session_id: Option<[u8; 32]>,
    host_key_seen: Option<[u8; 32]>,
    strict: bool,
    received: u64,
    /// Keys still to offer, the one being asked about, and the methods the server still allows.
    keys_left: VecDeque<SigningKey>,
    offered: Option<SigningKey>,
    methods: Vec<String>,
    password_tries: u32,
    channel: Channel,
    closed: bool,
    failure: Option<String>,
}

impl<C: Credentials> Client<C> {
    /// `pty`: ask for a terminal. `command`: run it instead of a shell.
    pub fn new(user: &str, pty: Option<Pty>, command: Option<String>, creds: C, random: Box<dyn FnMut(&mut [u8])>) -> Client<C> {
        let mut c = Client {
            user: user.to_string(),
            creds,
            pty,
            command,
            random,
            stage: Stage::Banner,
            t: Transport::new(),
            out: Vec::new(),
            events: VecDeque::new(),
            ident: Vec::new(),
            server_version: Vec::new(),
            kex: None,
            session_id: None,
            host_key_seen: None,
            strict: false,
            received: 0,
            keys_left: VecDeque::new(),
            offered: None,
            methods: vec!["publickey".into(), "password".into()],
            password_tries: 0,
            channel: Channel { peer: None, peer_window: 0, peer_max: 0, window: WINDOW, requests: 0, started: false, pending: VecDeque::new(), eof_wanted: false, sent_eof: false, sent_close: false, resize: None },
            closed: false,
            failure: None,
        };
        c.out.extend_from_slice(CLIENT_VERSION.as_bytes());
        c.out.extend_from_slice(b"\r\n");
        c.start_kex();
        c
    }

    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.out)
    }
    pub fn has_output(&self) -> bool {
        !self.out.is_empty()
    }
    pub fn next_event(&mut self) -> Option<Event> {
        self.events.pop_front()
    }
    pub fn is_closed(&self) -> bool {
        self.closed
    }
    /// Why the connection ended badly (login refused, host key rejected, protocol error); `None`
    /// after a normal end.
    pub fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }
    /// Bytes of input queued for the server (to stop reading the keyboard for a while).
    pub fn pending_len(&self) -> usize {
        self.channel.pending.len()
    }

    fn rand(&mut self, n: usize) -> Vec<u8> {
        let mut b = vec![0u8; n];
        (self.random)(&mut b);
        b
    }

    fn send(&mut self, payload: &[u8]) {
        self.t.encode(payload, &mut self.random, &mut self.out);
    }

    fn give_up(&mut self, code: u32, why: &str) {
        if self.failure.is_none() {
            self.failure = Some(why.to_string());
        }
        self.disconnect(code, why);
    }

    pub fn disconnect(&mut self, code: u32, text: &str) {
        if !self.closed {
            let mut w = Writer::new();
            w.byte(msg::DISCONNECT).u32(code).str(text).str("");
            self.send(&w.finish());
            self.closed = true;
        }
    }

    /// Bytes arrived from the server. An error means the connection has been closed.
    pub fn receive(&mut self, mut data: &[u8]) -> Result<(), Error> {
        if self.closed {
            return Err(Error::Disconnected);
        }
        while self.stage == Stage::Banner {
            if data.is_empty() {
                return Ok(());
            }
            // Servers may send text lines before the identification line.
            let take = data.iter().position(|&b| b == b'\n').map_or(data.len(), |i| i + 1);
            self.ident.extend_from_slice(&data[..take]);
            data = &data[take..];
            if self.ident.len() > 8192 {
                return Err(self.fail("identification line too long"));
            }
            if self.ident.last() != Some(&b'\n') {
                return Ok(());
            }
            let line = String::from_utf8_lossy(&self.ident).trim_end_matches(['\r', '\n']).to_string();
            self.ident.clear();
            if line.starts_with("SSH-2.0-") || line.starts_with("SSH-1.99-") {
                self.server_version = line.into_bytes();
                self.stage = Stage::Kex;
            } else if line.starts_with("SSH-") {
                return Err(self.fail("the server does not speak SSH 2"));
            }
        }
        self.t.feed(data);
        loop {
            match self.t.decode() {
                Ok(Some(p)) => {
                    if let Err(e) = self.handle(&p) {
                        return Err(self.fail_with(e));
                    }
                    if self.closed {
                        return Ok(());
                    }
                }
                Ok(None) => break,
                Err(e) => return Err(self.fail_with(e)),
            }
        }
        self.pump();
        Ok(())
    }

    fn fail(&mut self, why: &'static str) -> Error {
        self.fail_with(Error::Protocol(why))
    }

    fn fail_with(&mut self, e: Error) -> Error {
        let code = match e {
            Error::NoCommonAlgorithm(_) => reason::KEY_EXCHANGE_FAILED,
            Error::BadMac => reason::MAC_ERROR,
            _ => reason::PROTOCOL_ERROR,
        };
        self.give_up(code, &e.to_string());
        e
    }

    // ---- key exchange ----

    fn start_kex(&mut self) {
        let mut w = Writer::new();
        w.byte(msg::KEXINIT).raw(&self.rand(16));
        let mut kex = vec![KEX];
        if self.session_id.is_none() {
            kex.push(STRICT_CLIENT);
        }
        w.name_list(&kex).name_list(&[HOST_KEY]);
        w.name_list(&[CIPHER]).name_list(&[CIPHER]);
        w.name_list(&["hmac-sha2-256"]).name_list(&["hmac-sha2-256"]);
        w.name_list(&["none"]).name_list(&["none"]);
        w.name_list(&[]).name_list(&[]);
        w.boolean(false).u32(0);
        let init = w.finish();
        self.send(&init);
        let secret: [u8; 32] = self.rand(32).try_into().unwrap();
        self.kex = Some(Kex { client_init: init, server_init: None, secret, sent_init: false, sent_newkeys: false, got_newkeys_keys: None });
    }

    fn handle_kexinit(&mut self, payload: &[u8]) -> Result<(), Error> {
        if self.kex.is_none() {
            self.start_kex(); // the server starts a new exchange
        }
        let first = self.session_id.is_none();
        let mut r = Reader::new(payload);
        r.byte()?;
        r.raw(16)?;
        let kex = r.name_list()?;
        let host = r.name_list()?;
        let (enc_c2s, enc_s2c) = (r.name_list()?, r.name_list()?);
        r.name_list()?;
        r.name_list()?;
        let (comp_c2s, comp_s2c) = (r.name_list()?, r.name_list()?);
        for (what, list, ours) in [("key exchange method", &kex, KEX), ("host key algorithm", &host, HOST_KEY), ("cipher", &enc_c2s, CIPHER), ("cipher", &enc_s2c, CIPHER), ("compression", &comp_c2s, "none"), ("compression", &comp_s2c, "none")] {
            if !list.contains(&ours) {
                return Err(Error::NoCommonAlgorithm(what));
            }
        }
        if first && kex.contains(&STRICT_SERVER) {
            if self.received != 1 {
                return Err(Error::Protocol("strict key exchange: the first packet must be KEXINIT"));
            }
            self.strict = true;
        }
        self.kex.as_mut().unwrap().server_init = Some(payload.to_vec());
        // The server's list is in: our key exchange packet can go.
        let k = self.kex.as_mut().unwrap();
        if !k.sent_init {
            k.sent_init = true;
            let q_c = x25519(k.secret, X25519_BASEPOINT_BYTES);
            let mut w = Writer::new();
            w.byte(msg::KEX_ECDH_INIT).string(&q_c);
            let p = w.finish();
            self.send(&p);
        }
        Ok(())
    }

    fn handle_ecdh_reply(&mut self, payload: &[u8]) -> Result<(), Error> {
        let (client_init, server_init, secret) = match &self.kex {
            Some(Kex { server_init: Some(s), client_init, secret, sent_init: true, .. }) => (client_init.clone(), s.clone(), *secret),
            _ => return Err(Error::Protocol("key exchange packet out of order")),
        };
        let mut r = Reader::new(payload);
        r.byte()?;
        let key_blob = r.string()?.to_vec();
        let q_s: [u8; 32] = r.string()?.try_into().map_err(|_| Error::Malformed)?;
        let sig_blob = r.string()?.to_vec();
        let q_c = x25519(secret, X25519_BASEPOINT_BYTES);
        let k = x25519(secret, q_s);
        if k.iter().all(|&b| b == 0) {
            return Err(Error::Protocol("invalid key exchange value"));
        }
        let mut kb = Writer::new();
        kb.mpint(&k);
        let k_mpint = kb.finish();
        let mut hw = Writer::new();
        hw.string(CLIENT_VERSION.as_bytes()).string(&self.server_version).string(&client_init).string(&server_init).string(&key_blob).string(&q_c).string(&q_s).raw(&k_mpint);
        let h = sha256(&[&hw.finish()]);
        // The server proves it holds the host key by signing the exchange hash.
        let host_key = keys::parse_blob(&key_blob).ok_or(Error::Protocol("the host key is not an Ed25519 key"))?;
        let mut sr = Reader::new(&sig_blob);
        if sr.str()? != HOST_KEY {
            return Err(Error::Protocol("unexpected host key signature type"));
        }
        let sig: [u8; 64] = sr.string()?.try_into().map_err(|_| Error::Malformed)?;
        let vk = VerifyingKey::from_bytes(&host_key).map_err(|_| Error::Protocol("invalid host key"))?;
        vk.verify_strict(&h, &Signature::from_bytes(&sig)).map_err(|_| Error::Protocol("the host key signature is wrong"))?;
        // Trust is decided on the first exchange only: a re-key must show the same key.
        if self.session_id.is_none() {
            if !self.creds.host_key(&host_key) {
                self.failure = Some("host key verification failed".into());
                return Err(Error::Protocol("host key verification failed"));
            }
            self.host_key_seen = Some(host_key);
        } else if self.host_key_seen != Some(host_key) {
            return Err(Error::Protocol("the host key changed during a re-key"));
        }
        let session_id = *self.session_id.get_or_insert(h);
        let (c2s, s2c) = (derive_keys(&k_mpint, &h, &session_id, b'C'), derive_keys(&k_mpint, &h, &session_id, b'D'));
        self.send(&[msg::NEWKEYS]);
        self.t.install_send(c2s, self.strict);
        let kex = self.kex.as_mut().unwrap();
        kex.sent_newkeys = true;
        kex.got_newkeys_keys = Some(s2c);
        Ok(())
    }

    fn handle_newkeys(&mut self) -> Result<(), Error> {
        let keys = match self.kex.as_mut() {
            Some(Kex { got_newkeys_keys: k @ Some(_), sent_newkeys: true, .. }) => k.take().unwrap(),
            _ => return Err(Error::Protocol("NEWKEYS out of order")),
        };
        self.t.install_recv(keys, self.strict);
        self.kex = None;
        if self.stage == Stage::Kex {
            let mut w = Writer::new();
            w.byte(msg::SERVICE_REQUEST).str("ssh-userauth");
            self.send(&w.finish());
            self.stage = Stage::Service;
        }
        Ok(())
    }

    // ---- dispatch ----

    fn handle(&mut self, p: &[u8]) -> Result<(), Error> {
        let Some(&kind) = p.first() else { return Err(Error::Malformed) };
        self.received += 1;
        if self.strict && self.session_id.is_none() && !matches!(kind, msg::KEXINIT | msg::KEX_ECDH_REPLY | msg::NEWKEYS | msg::DISCONNECT) {
            return Err(Error::Protocol("strict key exchange: unexpected message"));
        }
        match kind {
            msg::DISCONNECT => {
                let mut r = Reader::new(p);
                r.byte()?;
                let code = r.u32().unwrap_or(0);
                let text = r.str().unwrap_or("").to_string();
                if self.failure.is_none() && code != reason::BY_APPLICATION && !self.channel.sent_close {
                    self.failure = Some(if text.is_empty() { "the server ended the connection".into() } else { text });
                }
                self.closed = true;
                self.events.push_back(Event::Closed);
                return Ok(());
            }
            msg::IGNORE | msg::DEBUG | msg::UNIMPLEMENTED => return Ok(()),
            msg::KEXINIT => return self.handle_kexinit(p),
            msg::KEX_ECDH_REPLY => return self.handle_ecdh_reply(p),
            msg::NEWKEYS => return self.handle_newkeys(),
            _ => {}
        }
        if self.kex.is_some() && self.session_id.is_none() {
            return Err(Error::Protocol("message before the key exchange finished"));
        }
        match (self.stage, kind) {
            (Stage::Service, msg::SERVICE_ACCEPT) => {
                self.keys_left = self.creds.identities().into();
                self.next_auth();
                Ok(())
            }
            (Stage::Auth(_), msg::USERAUTH_BANNER) => {
                let mut r = Reader::new(p);
                r.byte()?;
                // Terminal control characters from a server we have not logged in to yet are
                // not shown.
                let text: String = r.str()?.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t')).collect();
                self.events.push_back(Event::Banner(text));
                Ok(())
            }
            (Stage::Auth(step), msg::USERAUTH_PK_OK) if step == AuthStep::Query => {
                let key = self.offered.clone().ok_or(Error::Protocol("unexpected key answer"))?;
                self.send_signed(&key);
                self.stage = Stage::Auth(AuthStep::Signed);
                Ok(())
            }
            (Stage::Auth(_), msg::USERAUTH_FAILURE) => {
                let mut r = Reader::new(p);
                r.byte()?;
                self.methods = r.name_list()?.into_iter().map(String::from).collect();
                self.offered = None;
                self.next_auth();
                Ok(())
            }
            (Stage::Auth(_), msg::USERAUTH_SUCCESS) => {
                self.offered = None;
                self.stage = Stage::Connected;
                self.events.push_back(Event::Authenticated);
                let mut w = Writer::new();
                w.byte(msg::CHANNEL_OPEN).str("session").u32(0).u32(WINDOW).u32(MAX_DATA);
                self.send(&w.finish());
                Ok(())
            }
            (Stage::Connected, _) => self.handle_connection(kind, p),
            (Stage::Auth(_) | Stage::Service, _) => Err(Error::Protocol("unexpected message during login")),
            _ => Err(Error::Protocol("unexpected message")),
        }
    }

    // ---- authentication ----

    fn send_signed(&mut self, key: &SigningKey) {
        let blob = keys::public_blob(&key.verifying_key().to_bytes());
        let session_id = self.session_id.unwrap_or_default();
        let sig = key.sign(&auth_signed_data(&session_id, &self.user, keys::ALGORITHM, &blob));
        let mut sb = Writer::new();
        sb.str(keys::ALGORITHM).string(&sig.to_bytes());
        let mut w = Writer::new();
        w.byte(msg::USERAUTH_REQUEST).str(&self.user).str("ssh-connection").str("publickey").boolean(true).str(keys::ALGORITHM).string(&blob).string(&sb.finish());
        self.send(&w.finish());
    }

    /// The next thing to try: another key, then the password, then nothing.
    fn next_auth(&mut self) {
        if self.methods.iter().any(|m| m == "publickey")
            && let Some(key) = self.keys_left.pop_front()
        {
            let blob = keys::public_blob(&key.verifying_key().to_bytes());
            let mut w = Writer::new();
            w.byte(msg::USERAUTH_REQUEST).str(&self.user).str("ssh-connection").str("publickey").boolean(false).str(keys::ALGORITHM).string(&blob);
            self.send(&w.finish());
            self.offered = Some(key);
            self.stage = Stage::Auth(AuthStep::Query);
            return;
        }
        if self.methods.iter().any(|m| m == "password") && self.password_tries < PASSWORD_TRIES {
            let user = self.user.clone();
            if let Some(pw) = self.creds.password(&user, self.password_tries) {
                self.password_tries += 1;
                let mut w = Writer::new();
                w.byte(msg::USERAUTH_REQUEST).str(&user).str("ssh-connection").str("password").boolean(false).str(&pw);
                self.send(&w.finish());
                self.stage = Stage::Auth(AuthStep::Password);
                return;
            }
        }
        let tried = self.methods.join(",");
        self.give_up(reason::NO_MORE_AUTH_METHODS, &format!("Permission denied ({tried})."));
    }

    // ---- the connection protocol ----

    fn handle_connection(&mut self, kind: u8, p: &[u8]) -> Result<(), Error> {
        let mut r = Reader::new(p);
        r.byte()?;
        match kind {
            msg::CHANNEL_OPEN_CONFIRMATION => {
                let (_, peer, window, max) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?);
                let c = &mut self.channel;
                c.peer = Some(peer);
                c.peer_window = window as u64;
                c.peer_max = max.clamp(1, 1 << 20);
                let mut reqs = Vec::new();
                if let Some(pty) = &self.pty {
                    let mut w = Writer::new();
                    w.byte(msg::CHANNEL_REQUEST).u32(peer).str("pty-req").boolean(true).str(&pty.term).u32(pty.cols).u32(pty.rows).u32(0).u32(0).string(&[0]);
                    reqs.push(w.finish());
                }
                let mut w = Writer::new();
                w.byte(msg::CHANNEL_REQUEST).u32(peer);
                match &self.command {
                    Some(cmd) => w.str("exec").boolean(true).str(cmd),
                    None => w.str("shell").boolean(true),
                };
                reqs.push(w.finish());
                self.channel.requests = reqs.len() as u32;
                for q in reqs {
                    self.send(&q);
                }
            }
            msg::CHANNEL_OPEN_FAILURE => {
                let _ = r.u32()?;
                let _ = r.u32()?;
                let why = r.str().unwrap_or("").to_string();
                self.give_up(reason::BY_APPLICATION, &format!("the server refused the session: {why}"));
            }
            msg::CHANNEL_SUCCESS => {
                let c = &mut self.channel;
                c.requests = c.requests.saturating_sub(1);
                if c.requests == 0 && !c.started {
                    c.started = true;
                    self.events.push_back(Event::Started);
                }
            }
            msg::CHANNEL_FAILURE => {
                self.give_up(reason::BY_APPLICATION, "the server refused to start the session");
            }
            msg::CHANNEL_WINDOW_ADJUST => {
                let (_, add) = (r.u32()?, r.u32()?);
                self.channel.peer_window += add as u64;
            }
            msg::CHANNEL_DATA | msg::CHANNEL_EXTENDED_DATA => {
                let _ = r.u32()?;
                let stderr = if kind == msg::CHANNEL_EXTENDED_DATA { r.u32()? == 1 } else { false };
                let data = r.string()?;
                if data.len() as u32 > MAX_DATA || data.len() as u32 > self.channel.window {
                    return Err(Error::Protocol("data beyond the window"));
                }
                let c = &mut self.channel;
                c.window -= data.len() as u32;
                let adjust = if c.window < ADJUST_BELOW {
                    let add = WINDOW - c.window;
                    c.window = WINDOW;
                    c.peer.map(|peer| (peer, add))
                } else {
                    None
                };
                self.events.push_back(if stderr { Event::Stderr(data.to_vec()) } else { Event::Data(data.to_vec()) });
                if let Some((peer, add)) = adjust {
                    let mut w = Writer::new();
                    w.byte(msg::CHANNEL_WINDOW_ADJUST).u32(peer).u32(add);
                    self.send(&w.finish());
                }
            }
            msg::CHANNEL_EOF => self.events.push_back(Event::Eof),
            msg::CHANNEL_CLOSE => {
                if !self.channel.sent_close {
                    self.channel.sent_close = true;
                    if let Some(peer) = self.channel.peer {
                        let mut w = Writer::new();
                        w.byte(msg::CHANNEL_CLOSE).u32(peer);
                        self.send(&w.finish());
                    }
                }
                self.events.push_back(Event::Closed);
                self.disconnect(reason::BY_APPLICATION, "bye");
            }
            msg::CHANNEL_REQUEST => {
                let _ = r.u32()?;
                let name = r.str()?;
                let want_reply = r.boolean()?;
                match name {
                    "exit-status" => self.events.push_back(Event::ExitStatus(r.u32()?)),
                    "exit-signal" => self.events.push_back(Event::ExitSignal(r.str()?.to_string())),
                    _ => {
                        if want_reply && let Some(peer) = self.channel.peer {
                            let mut w = Writer::new();
                            w.byte(msg::CHANNEL_FAILURE).u32(peer);
                            self.send(&w.finish());
                        }
                    }
                }
            }
            msg::GLOBAL_REQUEST => {
                let _ = r.str()?;
                if r.boolean()? {
                    self.send(&[msg::REQUEST_FAILURE]);
                }
            }
            msg::CHANNEL_OPEN => {
                // The server opening channels (forwarding): not offered.
                let _kind = r.str()?;
                let peer = r.u32()?;
                let mut w = Writer::new();
                w.byte(msg::CHANNEL_OPEN_FAILURE).u32(peer).u32(1).str("not supported").str("");
                self.send(&w.finish());
            }
            msg::SERVICE_ACCEPT | msg::USERAUTH_SUCCESS | msg::USERAUTH_FAILURE | msg::USERAUTH_BANNER => {}
            _ => {
                let seq = self.t.recv_seq().wrapping_sub(1);
                let mut w = Writer::new();
                w.byte(msg::UNIMPLEMENTED).u32(seq);
                self.send(&w.finish());
            }
        }
        Ok(())
    }

    // ---- sending on the session channel ----

    /// Queue keyboard input for the server.
    pub fn send_data(&mut self, data: &[u8]) {
        self.channel.pending.extend(data);
        self.pump();
    }

    /// No more input: once what is queued is out, the server is told.
    pub fn send_eof(&mut self) {
        self.channel.eof_wanted = true;
        self.pump();
    }

    /// The terminal changed size.
    pub fn window_change(&mut self, cols: u32, rows: u32) {
        self.channel.resize = Some((cols, rows));
        self.pump();
    }

    /// Start a new key exchange (OpenSSH does this every gigabyte or hour; useful in tests).
    pub fn rekey(&mut self) {
        if self.kex.is_none() && self.stage == Stage::Connected {
            self.start_kex();
        }
    }

    /// Send what the window and the state of the key exchange allow.
    pub fn pump(&mut self) {
        if self.kex.is_some() || self.closed || self.stage != Stage::Connected || !self.channel.started || self.channel.sent_close {
            return;
        }
        let Some(peer) = self.channel.peer else { return };
        if let Some((cols, rows)) = self.channel.resize.take() {
            let mut w = Writer::new();
            w.byte(msg::CHANNEL_REQUEST).u32(peer).str("window-change").boolean(false).u32(cols).u32(rows).u32(0).u32(0);
            self.send(&w.finish());
        }
        loop {
            let c = &mut self.channel;
            let n = c.pending.len().min(c.peer_window.min(c.peer_max as u64) as usize);
            if n == 0 {
                break;
            }
            let chunk: Vec<u8> = c.pending.drain(..n).collect();
            c.peer_window -= n as u64;
            let mut w = Writer::new();
            w.byte(msg::CHANNEL_DATA).u32(peer).string(&chunk);
            self.send(&w.finish());
        }
        let c = &mut self.channel;
        if c.eof_wanted && !c.sent_eof && c.pending.is_empty() {
            c.sent_eof = true;
            let mut w = Writer::new();
            w.byte(msg::CHANNEL_EOF).u32(peer);
            self.send(&w.finish());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::{Auth, Event as ServerEvent, Server};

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

    fn key(n: u8) -> SigningKey {
        SigningKey::from_bytes(&[n; 32])
    }

    struct Users;
    impl Auth for Users {
        fn password(&mut self, user: &str, password: &str) -> bool {
            user == "alice" && password == "wonderland"
        }
        fn public_key(&mut self, user: &str, k: &[u8; 32]) -> bool {
            user == "alice" && *k == key(1).verifying_key().to_bytes()
        }
    }

    struct Creds {
        trust: bool,
        keys: Vec<SigningKey>,
        passwords: Vec<&'static str>,
        asked: u32,
        host_key: Option<[u8; 32]>,
    }
    impl Creds {
        fn new(keys: Vec<SigningKey>, passwords: Vec<&'static str>) -> Creds {
            Creds { trust: true, keys, passwords, asked: 0, host_key: None }
        }
    }
    impl Credentials for Creds {
        fn host_key(&mut self, k: &[u8; 32]) -> bool {
            self.host_key = Some(*k);
            self.trust
        }
        fn identities(&mut self) -> Vec<SigningKey> {
            self.keys.clone()
        }
        fn password(&mut self, _user: &str, attempt: u32) -> Option<String> {
            self.asked += 1;
            assert_eq!(attempt as usize, self.asked as usize - 1);
            self.passwords.get(attempt as usize).map(|p| p.to_string())
        }
    }

    /// Move bytes both ways until nothing is left to send.
    fn run(s: &mut Server<Users>, c: &mut Client<Creds>) {
        for _ in 0..10_000 {
            let mut moved = false;
            if c.has_output() {
                let o = c.take_output();
                let _ = s.receive(&o);
                moved = true;
            }
            if s.has_output() {
                let o = s.take_output();
                let _ = c.receive(&o);
                moved = true;
            }
            if !moved {
                return;
            }
        }
        panic!("the two sides never went quiet");
    }

    fn pair(user: &str, pty: Option<Pty>, command: Option<&str>, creds: Creds) -> (Server<Users>, Client<Creds>) {
        let mut s = Server::new(&[9u8; 32], Users, rng(5));
        let mut c = Client::new(user, pty, command.map(String::from), creds, rng(6));
        run(&mut s, &mut c);
        let _ = &mut s;
        (s, c)
    }

    fn events(c: &mut Client<Creds>) -> Vec<Event> {
        std::iter::from_fn(|| c.next_event()).collect()
    }

    #[test]
    fn a_command_with_output_stderr_and_a_status() {
        let (mut s, mut c) = pair("alice", None, Some("ls /"), Creds::new(vec![], vec!["wonderland"]));
        assert_eq!(s.next_event(), Some(ServerEvent::Authenticated("alice".into())));
        assert_eq!(s.next_event(), Some(ServerEvent::Session { exec: Some("ls /".into()), pty: None }));
        s.send_data(b"out\n");
        s.send_stderr(b"err\n");
        s.finish_session(5);
        run(&mut s, &mut c);
        let ev = events(&mut c);
        assert_eq!(ev[..3], [Event::Authenticated, Event::Started, Event::Data(b"out\n".to_vec())][..]);
        assert!(ev.contains(&Event::Stderr(b"err\n".to_vec())));
        assert!(ev.contains(&Event::ExitStatus(5)) && ev.contains(&Event::Eof));
        assert_eq!(ev.last(), Some(&Event::Closed));
        assert!(c.is_closed() && c.failure().is_none(), "{:?}", c.failure());
        assert_eq!(c.creds.host_key, Some(Server::new(&[9u8; 32], Users, rng(1)).host_key_blob()[19..].try_into().unwrap()));
    }

    #[test]
    fn a_key_logs_in_without_asking_for_a_password() {
        let (mut s, mut c) = pair("alice", None, Some("id"), Creds::new(vec![key(1)], vec![]));
        assert_eq!(s.user(), Some("alice"));
        assert_eq!(c.creds.asked, 0);
        assert_eq!(events(&mut c)[0], Event::Authenticated);
        let _ = s.next_event();
    }

    #[test]
    fn the_wrong_key_falls_back_to_the_password() {
        let (s, c) = pair("alice", None, Some("id"), Creds::new(vec![key(2), key(3)], vec!["wonderland"]));
        assert_eq!(s.user(), Some("alice"));
        assert_eq!(c.creds.asked, 1);
    }

    #[test]
    fn a_stolen_signature_does_not_work_for_another_user() {
        // key(1) is authorised for alice only.
        let (s, c) = pair("bob", None, Some("id"), Creds::new(vec![key(1)], vec![]));
        assert!(s.user().is_none());
        assert!(c.is_closed());
        assert!(c.failure().unwrap().starts_with("Permission denied"), "{:?}", c.failure());
    }

    #[test]
    fn wrong_passwords_end_in_permission_denied() {
        let (s, c) = pair("alice", None, None, Creds::new(vec![], vec!["a", "b", "c", "wonderland"]));
        assert!(s.user().is_none());
        assert_eq!(c.creds.asked, 3, "three tries, then it stops asking");
        assert!(c.failure().unwrap().contains("Permission denied"));
    }

    #[test]
    fn no_password_to_give_ends_the_login() {
        let (_, c) = pair("alice", None, None, Creds::new(vec![], vec![]));
        assert!(c.is_closed() && c.failure().unwrap().contains("Permission denied"));
    }

    #[test]
    fn a_host_key_that_is_not_trusted_ends_the_connection() {
        let mut creds = Creds::new(vec![key(1)], vec![]);
        creds.trust = false;
        let (s, c) = pair("alice", None, None, creds);
        assert!(s.user().is_none());
        assert_eq!(c.failure(), Some("host key verification failed"));
    }

    #[test]
    fn a_terminal_session_with_resizes_and_end_of_input() {
        let pty = Pty { term: "xterm".into(), cols: 80, rows: 24 };
        let (mut s, mut c) = pair("alice", Some(pty.clone()), None, Creds::new(vec![key(1)], vec![]));
        assert_eq!(s.next_event(), Some(ServerEvent::Authenticated("alice".into())));
        assert_eq!(s.next_event(), Some(ServerEvent::Session { exec: None, pty: Some(pty) }));
        c.send_data(b"ls\r");
        c.window_change(132, 50);
        c.send_eof();
        run(&mut s, &mut c);
        assert_eq!(s.next_event(), Some(ServerEvent::Data(b"ls\r".to_vec())));
        assert_eq!(s.next_event(), Some(ServerEvent::WindowChange { cols: 132, rows: 50 }));
        assert_eq!(s.next_event(), Some(ServerEvent::Eof));
        s.send_data(b"bye");
        s.finish_session(0);
        run(&mut s, &mut c);
        assert!(events(&mut c).contains(&Event::Data(b"bye".to_vec())));
        assert!(c.is_closed() && c.failure().is_none());
    }

    #[test]
    fn three_megabytes_each_way_through_the_windows() {
        let (mut s, mut c) = pair("alice", None, Some("cat"), Creds::new(vec![key(1)], vec![]));
        let up: Vec<u8> = (0..3_000_000u32).map(|i| (i.wrapping_mul(2654435761) >> 11) as u8).collect();
        let down: Vec<u8> = up.iter().rev().copied().collect();
        c.send_data(&up);
        s.send_data(&down);
        let (mut got_up, mut got_down) = (Vec::new(), Vec::new());
        for _ in 0..10_000 {
            run(&mut s, &mut c);
            while let Some(e) = s.next_event() {
                if let ServerEvent::Data(d) = e {
                    got_up.extend(d);
                }
            }
            while let Some(e) = c.next_event() {
                if let Event::Data(d) = e {
                    got_down.extend(d);
                }
            }
            if got_up.len() == up.len() && got_down.len() == down.len() {
                break;
            }
        }
        assert!(got_up == up, "upload differs ({} of {})", got_up.len(), up.len());
        assert!(got_down == down, "download differs ({} of {})", got_down.len(), down.len());
        assert_eq!((c.pending_len(), s.pending_len()), (0, 0));
    }

    #[test]
    fn a_rekey_keeps_the_session_going() {
        let (mut s, mut c) = pair("alice", None, Some("cat"), Creds::new(vec![key(1)], vec![]));
        while s.next_event().is_some() {}
        c.send_data(b"before ");
        run(&mut s, &mut c);
        c.rekey();
        c.send_data(b"during ");
        run(&mut s, &mut c);
        c.rekey();
        c.rekey();
        c.send_data(b"after");
        run(&mut s, &mut c);
        let mut got = Vec::new();
        while let Some(e) = s.next_event() {
            if let ServerEvent::Data(d) = e {
                got.extend(d);
            }
        }
        assert_eq!(got, b"before during after");
        assert!(!c.is_closed() && !s.is_closed());
    }
}
