// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Who is at the other end of a connection of a cluster.
//!
//! The ports of a cluster check the certificate of a client against the
//! authority of the cluster, `pki/ca.crt`, and against nothing else, while the
//! connection is made. What the certificate says goes with every request of the
//! connection as a [`Caller`], beside the request and not in it: nothing that a
//! client writes into a request can say who it is.
//!
//! A certificate says who somebody is like in Kubernetes: the common name is
//! the user, and the organizations are the groups ("Authenticating", "X509
//! client certificates").

use anyhow::{Context as _, Result, anyhow, bail};
use axum::extract::{Extension, Request};
use axum::middleware::AddExtension;
use axum_server::accept::Accept;
use axum_server::tls_rustls::{RustlsAcceptor, RustlsConfig};
use cave_apiserver::access::Identity;
use rustls::RootCertStore;
use rustls::crypto::{CryptoProvider, ring};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer, UnixTime};
use rustls::server::{NoServerSessionStorage, WebPkiClientVerifier};
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::time::Sleep;
use tower::Layer;
use x509_parser::prelude::{FromDer, X509Certificate};

/// How long a connection of nobody lasts, whatever it does.
pub const NOBODYS_TIME: Duration = Duration::from_secs(30);

// ── The authority ────────────────────────────────────────────────────────────

/// The authority of a cluster: whose certificates count.
#[derive(Clone)]
pub struct Authority {
    /// `pki/ca.crt` as it is.
    pub pem: String,
    certificates: Vec<CertificateDer<'static>>,
}

impl Authority {
    pub fn read(folder: &Path) -> Result<Self> {
        let file = folder.join("pki/ca.crt");
        let failed = || {
            format!(
                "cannot read the authority of the cluster, {}",
                file.display()
            )
        };
        let pem = std::fs::read_to_string(&file).with_context(failed)?;
        Self::from_pem(pem).with_context(failed)
    }

    fn from_pem(pem: String) -> Result<Self> {
        let certificates: Vec<_> = certificates(pem.as_bytes())?;
        let this = Self { pem, certificates };
        this.roots()?;
        Ok(this)
    }

    /// Who somebody with the certificate in `pem` is at the ports of the
    /// cluster, `later` than now.
    pub fn recognizes(&self, pem: &str, later: Duration) -> Result<Identity> {
        let chain = certificates(pem.as_bytes())?;
        let now = UnixTime::now().as_secs() + later.as_secs();
        WebPkiClientVerifier::builder_with_provider(self.roots()?, provider())
            .build()?
            .verify_client_cert(
                &chain[0],
                &chain[1..],
                UnixTime::since_unix_epoch(Duration::from_secs(now)),
            )?;
        let caller = Caller::with(&chain[0])?;
        let identity = caller.identity.ok_or_else(|| anyhow!("it names nobody"))?;
        Ok(Arc::unwrap_or_clone(identity))
    }

    fn roots(&self) -> Result<Arc<RootCertStore>> {
        let mut roots = RootCertStore::empty();
        for certificate in &self.certificates {
            roots.add(certificate.clone())?;
        }
        Ok(Arc::new(roots))
    }
}

/// The certificates in a PEM text, at least one.
fn certificates(pem: &[u8]) -> Result<Vec<CertificateDer<'static>>> {
    let found = rustls_pemfile::certs(&mut &*pem).collect::<io::Result<Vec<_>>>()?;
    if found.is_empty() {
        bail!("there is no certificate in it");
    }
    Ok(found)
}

/// The cryptography of this process: ring, unless something was faster.
pub fn provider() -> Arc<CryptoProvider> {
    if CryptoProvider::get_default().is_none() {
        // This fails only if somebody else has done it in the meantime.
        let _ = ring::default_provider().install_default();
    }
    CryptoProvider::get_default()
        .expect("there is one now")
        .clone()
}

// ── The side of the server ───────────────────────────────────────────────────

/// What a port does with a client that has no certificate.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WithoutCertificate {
    /// There is no connection.
    Refused,
    /// There is one, and it is nobody's.
    Nobody,
}

/// TLS for a port of the cluster in `folder` with the certificate
/// `pki/<name>.crt`.
pub fn server(
    folder: &Path,
    name: &str,
    authority: &Authority,
    without: WithoutCertificate,
) -> Result<RustlsConfig> {
    let file = |extension| folder.join("pki").join(format!("{name}.{extension}"));
    let read = |file: &PathBuf| {
        std::fs::read(file).with_context(|| format!("cannot read {}", file.display()))
    };
    let (certificate, key) = (file("crt"), file("key"));
    let chain = certificates(&read(&certificate)?)
        .with_context(|| format!("cannot use {}", certificate.display()))?;
    let secret = rustls_pemfile::pkcs8_private_keys(&mut &*read(&key)?)
        .next()
        .transpose()?
        .ok_or_else(|| anyhow!("no PKCS#8 private key found in {}", key.display()))?;
    let config = server_config(chain, secret, authority, without)
        .with_context(|| format!("cannot use {}", certificate.display()))?;
    Ok(RustlsConfig::from_config(Arc::new(config)))
}

/// The same for a port that speaks HTTP/2 too, for gRPC. Its clients ask for it
/// during the handshake.
pub fn with_http2(config: &RustlsConfig) -> RustlsConfig {
    let mut config = rustls::ServerConfig::clone(&config.get_inner());
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    RustlsConfig::from_config(Arc::new(config))
}

fn server_config(
    chain: Vec<CertificateDer<'static>>,
    key: PrivatePkcs8KeyDer<'static>,
    authority: &Authority,
    without: WithoutCertificate,
) -> Result<rustls::ServerConfig> {
    let clients = WebPkiClientVerifier::builder_with_provider(authority.roots()?, provider());
    let clients = match without {
        WithoutCertificate::Refused => clients,
        WithoutCertificate::Nobody => clients.allow_unauthenticated(),
    };
    let mut config = rustls::ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()?
        .with_client_cert_verifier(clients.build()?)
        .with_single_cert(chain, key.into())?;
    // A session that is taken up again would bring its certificate along
    // unchecked, also one that has ended since.
    config.session_storage = Arc::new(NoServerSessionStorage {});
    config.send_tls13_tickets = 0;
    Ok(config)
}

/// Who is at the other end of the connection a request came over.
#[derive(Clone, Debug)]
pub struct Caller {
    identity: Option<Arc<Identity>>,
    /// When the certificate ends, in seconds since 1970.
    until: i64,
}

impl Caller {
    const NOBODY: Self = Self {
        identity: None,
        until: 0,
    };

    /// Who sent `request`. One that came some other way than over a connection
    /// of [`Doorkeeper`] is nobody's.
    pub fn of(request: &Request) -> Self {
        let caller = request.extensions().get::<Self>();
        caller.cloned().unwrap_or(Self::NOBODY)
    }

    /// The identity, or `None` for nobody. A connection can be open for longer
    /// than its certificate lasts.
    pub fn identity(&self) -> Option<&Identity> {
        self.identity_at(chrono::Utc::now().timestamp())
    }

    /// Somebody who is known, for tests that make no connection.
    #[cfg(test)]
    pub fn who_is(identity: Identity) -> Self {
        Self {
            identity: Some(Arc::new(identity)),
            until: i64::MAX,
        }
    }

    fn identity_at(&self, now: i64) -> Option<&Identity> {
        self.identity.as_deref().filter(|_| now <= self.until)
    }

    /// What a certificate says that has been checked already.
    fn with(certificate: &CertificateDer<'_>) -> io::Result<Self> {
        let invalid = |why: String| io::Error::new(io::ErrorKind::InvalidData, why);
        let (_, certificate) =
            X509Certificate::from_der(certificate).map_err(|e| invalid(e.to_string()))?;
        let texts = |entries: Vec<&x509_parser::x509::AttributeTypeAndValue<'_>>| {
            let texts = entries
                .iter()
                .map(|entry| entry.as_str().map(str::to_owned));
            let texts: Result<Vec<String>, _> = texts.collect();
            texts.map_err(|e| invalid(e.to_string()))
        };
        let subject = certificate.subject();
        let names = texts(subject.iter_common_name().collect())?;
        let groups = texts(subject.iter_organization().collect())?;
        // Without a name it is nobody's, as in Kubernetes, and with two of them
        // it does not say which one is meant.
        let user = match <[String; 1]>::try_from(names) {
            Ok([user]) if !user.is_empty() => user,
            _ => return Ok(Self::NOBODY),
        };
        Ok(Self {
            identity: Some(Arc::new(Identity { user, groups })),
            until: certificate.validity().not_after.timestamp(),
        })
    }
}

/// Accepts the connections of a port: does the handshake, in which the
/// certificate is checked, and tells every request who is there.
#[derive(Clone)]
pub struct Doorkeeper {
    tls: RustlsAcceptor,
    nobodys_time: Duration,
}

impl Doorkeeper {
    pub fn new(config: RustlsConfig, nobodys_time: Duration) -> Self {
        Self {
            // This one gives a handshake ten seconds.
            tls: RustlsAcceptor::new(config),
            nobodys_time,
        }
    }
}

type OverTls<S> = <RustlsAcceptor as Accept<TcpStream, S>>::Stream;

impl<S: Send + 'static> Accept<TcpStream, S> for Doorkeeper {
    type Stream = Limited<OverTls<S>>;
    type Service = AddExtension<S, Caller>;
    type Future = Pin<Box<dyn Future<Output = io::Result<(Self::Stream, Self::Service)>> + Send>>;

    fn accept(&self, stream: TcpStream, service: S) -> Self::Future {
        let address = stream.peer_addr().ok();
        // An answer goes out at once. One that has to wait is still an answer.
        if let Err(e) = stream.set_nodelay(true) {
            tracing::debug!(from = ?address, error = %e, "no TCP_NODELAY");
        }
        let accepted = self.tls.accept(stream, service);
        let nobodys_time = self.nobodys_time;
        Box::pin(async move {
            let accepted = accepted.await;
            let (stream, service) = accepted.inspect_err(|e| {
                tracing::debug!(from = ?address, error = %e, "no connection");
            })?;
            let (_, connection) = stream.get_ref();
            let caller = match connection.peer_certificates().and_then(<[_]>::first) {
                Some(certificate) => Caller::with(certificate)?,
                None => Caller::NOBODY,
            };
            let nobody = caller.identity.is_none();
            let stream = Limited {
                stream,
                end: nobody.then(|| Box::pin(tokio::time::sleep(nobodys_time))),
            };
            Ok((stream, Extension(caller).layer(service)))
        })
    }
}

/// A connection that can have an end of its own: a client that has not said who
/// it is does not keep one open.
pub struct Limited<S> {
    stream: S,
    end: Option<Pin<Box<Sleep>>>,
}

impl<S> Limited<S> {
    fn in_time(&mut self, context: &mut Context<'_>) -> io::Result<()> {
        let end = self.end.as_mut().map(|end| end.as_mut().poll(context));
        match end {
            Some(Poll::Ready(())) => Err(io::ErrorKind::TimedOut.into()),
            _ => Ok(()),
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Limited<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.in_time(context)?;
        Pin::new(&mut self.stream).poll_read(context, buffer)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Limited<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.in_time(context)?;
        Pin::new(&mut self.stream).poll_write(context, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.in_time(context)?;
        Pin::new(&mut self.stream).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.in_time(context)?;
        Pin::new(&mut self.stream).poll_shutdown(context)
    }
}

// ── The side of the client ───────────────────────────────────────────────────

/// A client that talks to the ports of a cluster as `identity`, a certificate
/// and its key in PEM.
///
/// It checks the other side: its certificate is one of the authority of the
/// cluster and of no other, not one of those the computer trusts, and it names
/// the host in the address (`generate_leaf` puts the address into it that the
/// node advertises).
pub fn client(
    authority: &str,
    identity: Option<&str>,
    timeout: Duration,
) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .use_rustls_tls()
        .tls_built_in_root_certs(false)
        .https_only(true)
        .timeout(timeout);
    for certificate in reqwest::Certificate::from_pem_bundle(authority.as_bytes())
        .context("the authority of the cluster")?
    {
        builder = builder.add_root_certificate(certificate);
    }
    if let Some(identity) = identity {
        let identity = reqwest::Identity::from_pem(identity.as_bytes())
            .context("the certificate to show and its key")?;
        builder = builder.identity(identity);
    }
    builder.build().context("a client for the cluster")
}

/// Why a request had no answer, with what is behind it: a certificate that does
/// not count, or a host that it does not name.
pub fn reason(error: &reqwest::Error) -> String {
    let mut details = error.to_string();
    let mut current: &dyn std::error::Error = error;
    while let Some(source) = current.source() {
        details += &format!(": {source}");
        current = source;
    }
    details
}

#[cfg(test)]
mod tests {
    use super::*;
    use rcgen::{CertificateParams, DnType, KeyPair};

    /// A connection can outlive its certificate, and is nobody's from then on.
    #[test]
    fn a_certificate_counts_until_its_end() {
        let mut params = CertificateParams::default();
        params.distinguished_name.push(DnType::CommonName, "alice");
        params
            .distinguished_name
            .push(DnType::OrganizationName, "developers");
        params.not_after = time::OffsetDateTime::from_unix_timestamp(1_900_000_000).unwrap();
        let certificate = params.self_signed(&KeyPair::generate().unwrap()).unwrap();
        let caller = Caller::with(certificate.der()).unwrap();
        let alice = Identity {
            user: "alice".into(),
            groups: vec!["developers".into()],
        };
        assert_eq!(caller.identity_at(0), Some(&alice));
        assert_eq!(caller.identity_at(1_900_000_000), Some(&alice));
        assert_eq!(caller.identity_at(1_900_000_001), None);
        assert_eq!(Caller::NOBODY.identity_at(0), None);
    }

    /// A request that has not come over a connection of the cluster is nobody's.
    #[test]
    fn a_request_without_a_connection_is_nobodys() {
        assert!(Caller::of(&Request::default()).identity().is_none());
    }
}
