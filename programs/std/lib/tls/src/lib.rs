//! TLS 1.2/1.3 client for rust_os programs (ADR 0022): `rustls` with the pure-Rust RustCrypto
//! provider, over anything that is `Read + Write` (a `TcpStream`).
//!
//! ```no_run
//! # fn main() -> std::io::Result<()> {
//! let config = tls::client_config(&tls::Options::default())?;
//! let tcp = std::net::TcpStream::connect("example.org:443")?;
//! let mut stream = tls::connect("example.org", tcp, &config)?;
//! # Ok(()) }
//! ```
//!
//! Trust: the Mozilla root list compiled in (`webpki-roots`) plus every PEM certificate in
//! `/etc/ssl/certs`. There is no revocation checking. The clock matters: a certificate is only
//! valid between two dates, so a machine whose clock is wrong rejects every server; [`explain`]
//! says so.

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, ClientConnection, DigitallySignedStruct, Error as TlsError, RootCertStore, SignatureScheme};
use std::io::{self, Read, Write};
use std::sync::Arc;

pub use rustls::ClientConfig;

/// The directory whose `*.pem` / `*.crt` files add to the built-in roots.
pub const CERT_DIR: &str = "/etc/ssl/certs";

/// How to verify the server.
#[derive(Default)]
pub struct Options {
    /// Accept any certificate (`curl -k`): the connection is encrypted but not authenticated.
    pub insecure: bool,
    /// Trust only these PEM files (`curl --cacert`), not the built-in list or [`CERT_DIR`].
    pub ca_files: Vec<String>,
    /// Do not read [`CERT_DIR`] (tests that must not depend on the machine).
    pub no_system_dir: bool,
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls_rustcrypto::provider())
}

/// Certificates from PEM text.
pub fn parse_pem(text: &[u8]) -> Vec<CertificateDer<'static>> {
    CertificateDer::pem_slice_iter(text).filter_map(Result::ok).collect()
}

/// The roots from `/etc/ssl/certs` (empty when the directory is missing).
fn system_roots() -> Vec<CertificateDer<'static>> {
    let mut out = Vec::new();
    let Ok(dir) = std::fs::read_dir(CERT_DIR) else { return out };
    let mut paths: Vec<_> = dir.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    paths.sort();
    for p in paths {
        if matches!(p.extension().and_then(|e| e.to_str()), Some("pem" | "crt")) {
            if let Ok(text) = std::fs::read(&p) {
                out.extend(parse_pem(&text));
            }
        }
    }
    out
}

/// The set of trusted roots for `options`.
pub fn root_store(options: &Options) -> io::Result<RootCertStore> {
    let mut store = RootCertStore::empty();
    if options.ca_files.is_empty() {
        store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        if !options.no_system_dir {
            for cert in system_roots() {
                // A malformed local certificate is skipped, not fatal.
                let _ = store.add(cert);
            }
        }
    } else {
        for file in &options.ca_files {
            let text = std::fs::read(file).map_err(|e| io::Error::new(e.kind(), format!("{file}: {e}")))?;
            let certs = parse_pem(&text);
            if certs.is_empty() {
                return Err(io::Error::new(io::ErrorKind::InvalidData, format!("{file}: no certificate in it")));
            }
            for cert in certs {
                store.add(cert).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{file}: {e}")))?;
            }
        }
    }
    Ok(store)
}

/// Accepts everything: `-k`.
#[derive(Debug)]
struct AcceptAll(WebPkiSupportedAlgorithms);

impl ServerCertVerifier for AcceptAll {
    fn verify_server_cert(&self, _: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime) -> Result<ServerCertVerified, TlsError> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, TlsError> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, TlsError> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_schemes()
    }
}

/// A client configuration to share between connections.
pub fn client_config(options: &Options) -> io::Result<Arc<ClientConfig>> {
    let bad = |e: TlsError| io::Error::new(io::ErrorKind::InvalidInput, e.to_string());
    let provider = provider();
    let builder = ClientConfig::builder_with_provider(provider.clone()).with_safe_default_protocol_versions().map_err(bad)?;
    let config = if options.insecure {
        builder.dangerous().with_custom_certificate_verifier(Arc::new(AcceptAll(provider.signature_verification_algorithms))).with_no_client_auth()
    } else {
        builder.with_root_certificates(root_store(options)?).with_no_client_auth()
    };
    Ok(Arc::new(config))
}

/// A TLS connection over `S`.
pub struct TlsStream<S: Read + Write> {
    conn: ClientConnection,
    io: S,
}

/// Start TLS on `io` for the server called `host` (a name or an IP address) and finish the
/// handshake.
pub fn connect<S: Read + Write>(host: &str, mut io: S, config: &Arc<ClientConfig>) -> io::Result<TlsStream<S>> {
    let name = ServerName::try_from(host.to_string()).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, format!("'{host}' is not a valid server name")))?;
    let mut conn = ClientConnection::new(config.clone(), name).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))?;
    while conn.is_handshaking() {
        conn.complete_io(&mut io)?;
    }
    Ok(TlsStream { conn, io })
}

impl<S: Read + Write> TlsStream<S> {
    /// "TLSv1.3" or "TLSv1.2".
    pub fn protocol(&self) -> String {
        use rustls::ProtocolVersion as V;
        match self.conn.protocol_version() {
            Some(V::TLSv1_3) => "TLSv1.3".into(),
            Some(V::TLSv1_2) => "TLSv1.2".into(),
            Some(other) => format!("{other:?}"),
            None => "?".into(),
        }
    }

    /// The negotiated cipher suite, e.g. "TLS13_AES_128_GCM_SHA256".
    pub fn cipher(&self) -> String {
        self.conn.negotiated_cipher_suite().map_or_else(|| "?".into(), |s| format!("{:?}", s.suite()))
    }

    /// The subject names of the server's certificate chain, in DER (leaf first).
    pub fn peer_certificates(&self) -> Vec<Vec<u8>> {
        self.conn.peer_certificates().map(|c| c.iter().map(|d| d.as_ref().to_vec()).collect()).unwrap_or_default()
    }

    /// Send close_notify and flush.
    pub fn close(&mut self) -> io::Result<()> {
        self.conn.send_close_notify();
        while self.conn.wants_write() {
            self.conn.write_tls(&mut self.io)?;
        }
        self.io.flush()
    }

    pub fn get_ref(&self) -> &S {
        &self.io
    }
}

impl<S: Read + Write> Read for TlsStream<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.conn.reader().read(buf) {
                Ok(n) => return Ok(n),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    // No plaintext yet: take more records from the socket.
                    if self.conn.complete_io(&mut self.io)?.0 == 0 && !self.conn.wants_read() {
                        return Ok(0);
                    }
                }
                // The peer closed the TCP connection without close_notify: treat it as the end
                // (HTTP/1.1 with `Connection: close` servers often do), as curl does.
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(0),
                Err(e) => return Err(e),
            }
        }
    }
}

impl<S: Read + Write> Write for TlsStream<S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.conn.writer().write(buf)?;
        while self.conn.wants_write() {
            self.conn.write_tls(&mut self.io)?;
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.conn.writer().flush()?;
        while self.conn.wants_write() {
            self.conn.write_tls(&mut self.io)?;
        }
        self.io.flush()
    }
}

/// What kind of failure `e` was.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Failure {
    /// The certificate is not yet valid or has expired: the clock may be the culprit.
    Time,
    /// Not signed by a trusted root (or by a chain we can complete).
    Untrusted,
    /// Valid, but for another name.
    WrongName,
    /// Other certificate problems.
    Certificate,
    /// The peer does not speak TLS, or sent something wrong.
    Protocol,
    /// Not a TLS error (network, I/O).
    Other,
}

fn tls_error(e: &io::Error) -> Option<&TlsError> {
    e.get_ref()?.downcast_ref::<TlsError>()
}

pub fn classify(e: &io::Error) -> Failure {
    match tls_error(e) {
        Some(TlsError::InvalidCertificate(c)) => match c {
            CertificateError::NotValidYet | CertificateError::Expired | CertificateError::NotValidYetContext { .. } | CertificateError::ExpiredContext { .. } => Failure::Time,
            CertificateError::UnknownIssuer => Failure::Untrusted,
            CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. } => Failure::WrongName,
            _ => Failure::Certificate,
        },
        Some(TlsError::NoCertificatesPresented) => Failure::Certificate,
        Some(_) => Failure::Protocol,
        None => Failure::Other,
    }
}

/// A one-line explanation of a handshake failure, in plain words.
pub fn explain(e: &io::Error) -> String {
    match tls_error(e) {
        Some(TlsError::InvalidCertificate(c)) => match c {
            CertificateError::NotValidYet | CertificateError::NotValidYetContext { .. } => "the server's certificate is not valid yet (is this machine's clock too early? try `sntp -s`)".into(),
            CertificateError::Expired | CertificateError::ExpiredContext { .. } => "the server's certificate has expired (or this machine's clock is too late: try `sntp -s`)".into(),
            CertificateError::UnknownIssuer => "the server's certificate was not issued by a trusted authority".into(),
            CertificateError::NotValidForName => "the server's certificate is for a different host name".into(),
            CertificateError::NotValidForNameContext { presented, .. } => format!("the server's certificate is for a different host name (it names {})", presented.join(", ")),
            CertificateError::BadSignature => "the certificate's signature does not verify".into(),
            other => format!("the server's certificate was rejected ({other:?})"),
        },
        Some(TlsError::AlertReceived(a)) => format!("the server refused the connection ({a:?})"),
        Some(TlsError::InvalidMessage(_)) | Some(TlsError::PeerMisbehaved(_)) => "the peer does not speak TLS (or sent a damaged message)".into(),
        Some(other) => other.to_string(),
        None => e.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_a_config_with_the_builtin_roots() {
        let o = Options { no_system_dir: true, ..Options::default() };
        let store = root_store(&o).unwrap();
        assert!(store.roots.len() > 100, "{} roots", store.roots.len());
        assert!(client_config(&o).is_ok());
        assert!(client_config(&Options { insecure: true, ..Options::default() }).is_ok());
    }

    #[test]
    fn a_missing_ca_file_is_an_error() {
        let o = Options { ca_files: vec!["/nonexistent/ca.pem".into()], ..Options::default() };
        assert!(root_store(&o).is_err());
    }

    #[test]
    fn bad_names_are_refused_before_any_traffic() {
        let config = client_config(&Options { no_system_dir: true, ..Options::default() }).unwrap();
        let sink = io::Cursor::new(Vec::new());
        struct Rw(io::Cursor<Vec<u8>>);
        impl Read for Rw {
            fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
                self.0.read(b)
            }
        }
        impl Write for Rw {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                self.0.write(b)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        assert!(connect("not a host!", Rw(sink), &config).is_err());
    }

    #[test]
    fn garbage_from_the_server_is_a_protocol_failure() {
        let config = client_config(&Options { no_system_dir: true, ..Options::default() }).unwrap();
        struct Garbage(usize);
        impl Read for Garbage {
            fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
                let msg = b"HTTP/1.1 400 Bad Request\r\n\r\n";
                let n = msg.len().min(b.len());
                b[..n].copy_from_slice(&msg[..n]);
                self.0 += n;
                Ok(n)
            }
        }
        impl Write for Garbage {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                Ok(b.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let e = connect("example.org", Garbage(0), &config).err().expect("a plain HTTP answer is not TLS");
        assert_eq!(classify(&e), Failure::Protocol, "{e}");
        assert!(explain(&e).contains("TLS"), "{}", explain(&e));
    }

    fn wrapped(e: TlsError) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidData, e)
    }

    #[test]
    fn certificate_failures_are_told_apart() {
        use CertificateError as C;
        let cases = [
            (C::Expired, Failure::Time, "expired"),
            (C::NotValidYet, Failure::Time, "not valid yet"),
            (C::ExpiredContext { time: UnixTime::since_unix_epoch(std::time::Duration::from_secs(10)), not_after: UnixTime::since_unix_epoch(std::time::Duration::from_secs(5)) }, Failure::Time, "expired"),
            (C::NotValidYetContext { time: UnixTime::since_unix_epoch(std::time::Duration::from_secs(1)), not_before: UnixTime::since_unix_epoch(std::time::Duration::from_secs(5)) }, Failure::Time, "not valid yet"),
            (C::UnknownIssuer, Failure::Untrusted, "trusted authority"),
            (C::NotValidForName, Failure::WrongName, "different host name"),
            (C::BadSignature, Failure::Certificate, "signature"),
        ];
        for (c, kind, words) in cases {
            let e = wrapped(TlsError::InvalidCertificate(c));
            assert_eq!(classify(&e), kind, "{e}");
            assert!(explain(&e).contains(words), "{}", explain(&e));
        }
        let e = io::Error::new(io::ErrorKind::ConnectionReset, "reset");
        assert_eq!(classify(&e), Failure::Other);
        assert_eq!(explain(&e), "reset");
    }

    #[test]
    fn pem_parsing_skips_junk() {
        assert!(parse_pem(b"nothing here").is_empty());
    }
}
