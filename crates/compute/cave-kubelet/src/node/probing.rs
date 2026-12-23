// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Asking a pod over the network how it is: HTTP, HTTPS, TCP and gRPC
//! (`pkg/probe`).
//!
//! A pod with an address is asked there, from the node, as others would. One
//! without has nothing but its own loopback interface, so the connection is
//! made in its network. Either way it goes to the pod and never to a port of
//! the computer that happens to have the same number.

use crate::probe::{http_status_to_result, HttpScheme, ProbeAction, ProbeResult, ProbeSpec};
use bytes::Bytes;
use http::{header, HeaderMap, Method, Request, StatusCode, Uri};
use http_body_util::{BodyExt, Full, Limited};
use hyper_util::rt::{TokioExecutor, TokioIo};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;

/// As much of an answer is read.
const MAX_ANSWER: usize = 10 * 1024;
const MAX_REDIRECTS: usize = 10;

/// Where a pod can be reached.
#[derive(Debug, Clone, Default)]
pub struct Target {
    /// Its address, if it has one.
    pub ip: Option<IpAddr>,
    /// The file of its network; `None` if that is the one of the computer.
    pub netns: Option<PathBuf>,
}

type Answer = (ProbeResult, String);

fn failure(why: impl std::fmt::Display) -> Answer {
    (ProbeResult::Failure, why.to_string())
}

/// Ask once. Commands are not the business of this module.
pub async fn ask(spec: &ProbeSpec, target: &Target) -> Answer {
    let patience = Duration::from_secs(spec.timeout_seconds.max(1).into());
    let answer = async {
        match &spec.action {
            ProbeAction::TcpSocket { host, port } => {
                match connect(target, host.as_deref(), *port).await {
                    Ok(_) => (ProbeResult::Success, String::new()),
                    Err(why) => failure(why),
                }
            }
            ProbeAction::HttpGet {
                scheme,
                host,
                port,
                path,
                http_headers,
            } => {
                let headers = http_headers.as_slice();
                http(target, *scheme, host.as_deref(), *port, path, headers).await
            }
            ProbeAction::Grpc { port, service } => {
                grpc(target, *port, service.as_deref().unwrap_or("")).await
            }
            ProbeAction::Exec { .. } => failure("a command is not run here"),
        }
    };
    let answer = tokio::time::timeout(patience, answer).await;
    answer.unwrap_or_else(|_| failure(format!("no answer within {} s", patience.as_secs())))
}

/// Connect to a port of the pod, or to `host` if the pod names one.
async fn connect(target: &Target, host: Option<&str>, port: u16) -> Result<TcpStream, String> {
    let named = host.filter(|host| !host.is_empty());
    let address: Option<IpAddr> = named.and_then(|host| host.parse().ok());
    let is_loopback = named == Some("localhost") || address.is_some_and(|ip| ip.is_loopback());
    let text = |e: std::io::Error| format!("port {port}: {e}");
    match (&target.netns, named, target.ip) {
        // The loopback interface of a pod is its own.
        (Some(netns), Some(_), _) if is_loopback => inside(netns.clone(), port).await,
        (_, Some(host), _) => TcpStream::connect((host, port)).await,
        (_, None, Some(ip)) => TcpStream::connect((ip, port)).await,
        (Some(netns), None, None) => inside(netns.clone(), port).await,
        (None, None, None) => TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await,
    }
    .map_err(text)
}

/// Connect to a loopback port in the network `netns`. A thread goes there
/// and ends, and the connection stays where it was made.
async fn inside(netns: PathBuf, port: u16) -> std::io::Result<TcpStream> {
    use rustix::thread::{move_into_link_name_space, LinkNameSpaceType};
    use std::os::fd::AsFd;
    let (sender, receiver) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("probe".into())
        .spawn(move || {
            let connected = std::fs::File::open(netns).and_then(|file| {
                move_into_link_name_space(file.as_fd(), Some(LinkNameSpaceType::Network))?;
                let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
                let patience = Duration::from_secs(10);
                std::net::TcpStream::connect_timeout(&address, patience)
            });
            sender.send(connected).ok();
        })?;
    let stream = receiver.await.map_err(std::io::Error::other)??;
    stream.set_nonblocking(true)?;
    TcpStream::from_std(stream)
}

/// A connection that may be encrypted.
trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}

/// Encrypt without asking who the other side is: that it answers is what
/// matters, and its certificate is rarely for its address.
async fn encrypted(stream: TcpStream, host: &str) -> Result<Box<dyn Stream>, String> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyCertificate(provider)))
        .with_no_client_auth();
    let name = rustls::pki_types::ServerName::try_from(host.to_string());
    let name = name.map_err(|e| e.to_string())?;
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    let stream = connector.connect(name, stream).await;
    Ok(Box::new(stream.map_err(|e| e.to_string())?))
}

#[derive(Debug)]
struct AnyCertificate(Arc<rustls::crypto::CryptoProvider>);

impl rustls::client::danger::ServerCertVerifier for AnyCertificate {
    fn verify_server_cert(
        &self,
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &[rustls::pki_types::CertificateDer<'_>],
        _: &rustls::pki_types::ServerName<'_>,
        _: &[u8],
        _: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.0.signature_verification_algorithms;
        rustls::crypto::verify_tls12_signature(message, cert, dss, algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.0.signature_verification_algorithms;
        rustls::crypto::verify_tls13_signature(message, cert, dss, algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// `GET` once. Returns the status, the headers and the start of the body.
async fn get(
    target: &Target,
    scheme: HttpScheme,
    host: Option<&str>,
    port: u16,
    path: &str,
    headers: &HeaderMap,
) -> Result<(StatusCode, HeaderMap, String), String> {
    let stream = connect(target, host, port).await?;
    let named = host.filter(|host| !host.is_empty()).map(str::to_string);
    let shown = named.or(target.ip.map(|ip| ip.to_string()));
    let shown = shown.unwrap_or_else(|| "localhost".into());
    let stream: Box<dyn Stream> = match scheme {
        HttpScheme::Http => Box::new(stream),
        HttpScheme::Https => encrypted(stream, &shown).await?,
    };
    let text = |e: hyper::Error| e.to_string();
    let io = TokioIo::new(stream);
    let (mut client, connection) = hyper::client::conn::http1::handshake(io)
        .await
        .map_err(text)?;
    let connection = tokio::spawn(connection);
    let shown = match shown.contains(':') {
        true => format!("[{shown}]:{port}"),
        false => format!("{shown}:{port}"),
    };
    let mut request = Request::builder()
        .method(Method::GET)
        .uri(path)
        .header(header::HOST, shown)
        .header(header::USER_AGENT, "kube-probe/1.36")
        .header(header::ACCEPT, "*/*")
        .header(header::CONNECTION, "close")
        .body(Full::new(Bytes::new()))
        .map_err(|e| e.to_string())?;
    for (name, value) in headers {
        request.headers_mut().insert(name, value.clone());
    }
    let answer = client.send_request(request).await.map_err(text)?;
    let (parts, body) = answer.into_parts();
    // One that is longer than is read is as good as another.
    let body = Limited::new(body, MAX_ANSWER).collect().await;
    let body = body.map(|body| body.to_bytes()).unwrap_or_default();
    connection.abort();
    let body = String::from_utf8_lossy(&body).into_owned();
    Ok((parts.status, parts.headers, body))
}

async fn http(
    target: &Target,
    scheme: HttpScheme,
    host: Option<&str>,
    port: u16,
    path: &str,
    headers: &[(String, String)],
) -> Answer {
    let mut wanted = HeaderMap::new();
    for (name, value) in headers {
        let name = header::HeaderName::try_from(name.as_str());
        let value = header::HeaderValue::try_from(value.as_str());
        match (name, value) {
            (Ok(name), Ok(value)) => wanted.insert(name, value),
            _ => return failure("a header of the probe is malformed"),
        };
    }
    let mut path = match path.starts_with('/') {
        true => path.to_string(),
        false => format!("/{path}"),
    };
    let (mut scheme, mut port) = (scheme, port);
    for _ in 0..=MAX_REDIRECTS {
        let answer = get(target, scheme, host, port, &path, &wanted).await;
        let (status, headers, body) = match answer {
            Ok(answer) => answer,
            Err(why) => return failure(format!("Get \"{path}\": {why}")),
        };
        let place = headers
            .get(header::LOCATION)
            .and_then(|place| place.to_str().ok());
        let place = place.filter(|_| status.is_redirection());
        let Some(place) = place.and_then(|place| place.parse::<Uri>().ok()) else {
            let text = match status.is_success() || status.is_redirection() {
                true => body,
                false => format!("HTTP probe failed with statuscode: {}", status.as_u16()),
            };
            return (http_status_to_result(status.as_u16()), text);
        };
        let own = host
            .map(str::to_string)
            .or(target.ip.map(|ip| ip.to_string()));
        let own = own.unwrap_or_else(|| "localhost".into());
        if let Some(there) = place.host() {
            if there.trim_matches(['[', ']']) != own {
                // Where others are is not what was asked.
                return (ProbeResult::Success, format!("redirected to {place}"));
            }
            scheme = match place.scheme_str() {
                Some("https") => HttpScheme::Https,
                _ => HttpScheme::Http,
            };
            let usual = if scheme == HttpScheme::Https { 443 } else { 80 };
            port = place.port_u16().unwrap_or(usual);
        }
        path = place
            .path_and_query()
            .map_or("/", |path| path.as_str())
            .into();
    }
    failure("too many redirects")
}

/// `grpc.health.v1.Health/Check` in the few bytes it takes.
async fn grpc(target: &Target, port: u16, service: &str) -> Answer {
    match check(target, port, service).await {
        Ok(1) => (ProbeResult::Success, "service healthy".into()),
        Ok(2) => failure("service unhealthy (responded with \"NOT_SERVING\")"),
        Ok(3) => failure("service unhealthy (responded with \"SERVICE_UNKNOWN\")"),
        Ok(_) => failure("service unhealthy (responded with \"UNKNOWN\")"),
        Err(why) => failure(why),
    }
}

async fn check(target: &Target, port: u16, service: &str) -> Result<u8, String> {
    let stream = connect(target, None, port).await?;
    let text = |e: hyper::Error| e.to_string();
    let io = TokioIo::new(stream);
    let made = hyper::client::conn::http2::handshake(TokioExecutor::new(), io).await;
    let (mut client, connection) = made.map_err(text)?;
    let connection = tokio::spawn(connection);
    // A message with one field, the string number 1, in a frame of five
    // bytes that says how long it is.
    let mut message = Vec::new();
    if !service.is_empty() {
        let length = u8::try_from(service.len())
            .ok()
            .filter(|length| *length < 128);
        let length = length.ok_or("the name of the service is too long")?;
        message.extend([0x0a, length]);
        message.extend(service.as_bytes());
    }
    let mut frame = vec![0];
    frame.extend((message.len() as u32).to_be_bytes());
    frame.extend(message);
    let host = target.ip.map_or("localhost".into(), |ip| match ip {
        IpAddr::V6(ip) => format!("[{ip}]"),
        ip => ip.to_string(),
    });
    let request = Request::builder()
        .method(Method::POST)
        .uri(format!("http://{host}:{port}/grpc.health.v1.Health/Check"))
        .header(header::CONTENT_TYPE, "application/grpc")
        .header(header::TE, "trailers")
        .header(header::USER_AGENT, "kube-probe/1.36")
        .body(Full::new(Bytes::from(frame)))
        .map_err(|e| e.to_string())?;
    let answer = client.send_request(request).await.map_err(text)?;
    let status = answer.status();
    let mut code = answer.headers().get("grpc-status").cloned();
    let body = Limited::new(answer.into_body(), MAX_ANSWER);
    let body = body.collect().await.map_err(|e| e.to_string())?;
    if let Some(trailers) = body.trailers() {
        code = trailers.get("grpc-status").cloned().or(code);
    }
    let body = body.to_bytes();
    connection.abort();
    if status != StatusCode::OK {
        return Err(format!("the server answered {status}"));
    }
    match code.as_ref().and_then(|code| code.to_str().ok()) {
        Some("0") => {}
        Some("12") => return Err("this server does not implement the grpc health protocol".into()),
        code => {
            return Err(format!(
                "the call failed with the code {}",
                code.unwrap_or("?")
            ))
        }
    }
    // The field 1 of the answer; nothing at all stands for zero.
    Ok(match body.get(5..) {
        Some([0x08, status, ..]) => *status,
        _ => 0,
    })
}
