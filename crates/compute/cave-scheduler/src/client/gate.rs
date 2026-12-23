// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The gate in front of every write. A client that goes through it writes only
//! while the gate is open; when the lease is lost it closes, requests on the
//! way are given up and no new one is sent. Reading stays possible.
//!
//! The gate also knows until when the lease was surely held. A program that
//! was stopped for a while and wakes up later does not write either, even if
//! nothing in it had the time to notice.

use http::{header, HeaderValue, Method, Request, Response, StatusCode};
use kube::client::Body;
use kube::Client;
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tower::{BoxError, Service};

/// The write was not sent, or given up, because this program does not lead.
#[derive(Debug, thiserror::Error)]
#[error("this program does not hold the lease, nothing is written")]
pub struct NotLeading;

struct Inner {
    closed: CancellationToken,
    until: Mutex<Option<Instant>>,
    counts: Mutex<BTreeMap<String, u64>>,
}

/// See the module. A clone is the same gate.
#[derive(Clone)]
pub struct WriteGate(Arc<Inner>);

impl WriteGate {
    fn new(until: Option<Instant>) -> Self {
        WriteGate(Arc::new(Inner {
            closed: CancellationToken::new(),
            until: Mutex::new(until),
            counts: Mutex::default(),
        }))
    }

    /// A gate that is open until somebody closes it.
    pub fn open() -> Self {
        Self::new(None)
    }

    /// A gate that is open until `t`, unless it is extended.
    pub fn open_until(t: Instant) -> Self {
        Self::new(Some(t))
    }

    pub(crate) fn extend(&self, t: Instant) {
        *self.0.until.lock().unwrap_or_else(|e| e.into_inner()) = Some(t);
    }

    pub fn close(&self) {
        self.0.closed.cancel();
    }

    pub fn may_write(&self) -> bool {
        let until = *self.0.until.lock().unwrap_or_else(|e| e.into_inner());
        !self.0.closed.is_cancelled() && until.is_none_or(|t| Instant::now() < t)
    }

    /// Returns when the gate is closed.
    pub async fn lost(&self) {
        self.0.closed.cancelled().await
    }

    /// A token that is cancelled when the gate closes.
    pub fn token(&self) -> CancellationToken {
        self.0.closed.clone()
    }

    /// How many requests went through, by method and resource.
    pub fn counts(&self) -> BTreeMap<String, u64> {
        self.0
            .counts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn count(&self, req: &Request<Body>) {
        let mut parts = req.uri().path().trim_matches('/').split('/');
        let skip = if parts.next() == Some("api") { 1 } else { 2 };
        let mut rest: Vec<&str> = parts.skip(skip).collect();
        if rest.first() == Some(&"namespaces") && rest.len() > 2 {
            rest.drain(..2);
        }
        let watch = req.uri().query().is_some_and(|q| q.contains("watch=true"));
        let method = if watch {
            "WATCH"
        } else {
            req.method().as_str()
        };
        let resource = rest.first().copied().unwrap_or("");
        let sub = rest.get(2).map(|s| format!("/{s}")).unwrap_or_default();
        let mut c = self.0.counts.lock().unwrap_or_else(|e| e.into_inner());
        *c.entry(format!("{method} {resource}{sub}")).or_insert(0) += 1;
    }
}

/// How long a request may take until its answer begins.
const ANSWER: Duration = Duration::from_secs(60);
/// How often a request is repeated when the server asks for patience.
const TRIES: u32 = 10;

#[derive(Clone)]
struct Gated {
    client: Client,
    gate: WriteGate,
}

/// `client` behind `gate`. When the server answers 429, or an error with a
/// `Retry-After`, the request is repeated after that time.
pub fn gated(client: Client, gate: WriteGate) -> Client {
    let ns = client.default_namespace().to_string();
    Client::new(Gated { client, gate }, ns)
}

fn wait_of(res: &Response<Body>) -> Option<Duration> {
    let code = res.status();
    if code != StatusCode::TOO_MANY_REQUESTS && !code.is_server_error() {
        return None;
    }
    let after = res.headers().get(header::RETRY_AFTER);
    let secs = after.and_then(|v: &HeaderValue| v.to_str().ok()?.parse::<u64>().ok());
    match secs {
        Some(s) => Some(Duration::from_secs(s.min(30))),
        None if code == StatusCode::TOO_MANY_REQUESTS => Some(Duration::from_secs(1)),
        None => None,
    }
}

impl Gated {
    async fn send(self, req: Request<Body>) -> Result<Response<Body>, BoxError> {
        let (head, body) = req.into_parts();
        let bytes = body.collect_bytes().await?;
        let writes = head.method != Method::GET;
        let mut tries = 0;
        loop {
            if writes && !self.gate.may_write() {
                return Err(NotLeading.into());
            }
            let req = Request::from_parts(head.clone(), Body::from(bytes.clone()));
            self.gate.count(&req);
            let answer = tokio::time::timeout(ANSWER, self.client.send(req));
            let res = tokio::select! {
                biased;
                _ = self.gate.lost(), if writes => return Err(NotLeading.into()),
                r = answer => r.map_err(BoxError::from)?.map_err(BoxError::from)?,
            };
            tries += 1;
            match wait_of(&res) {
                Some(pause) if tries < TRIES => {
                    // Not all at the same moment again.
                    let more = Duration::from_millis(rand::random::<u64>() % 100);
                    tokio::time::sleep(pause + more).await;
                }
                _ => return Ok(res),
            }
        }
    }
}

impl Service<Request<Body>> for Gated {
    type Response = Response<Body>;
    type Error = BoxError;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: Request<Body>) -> Self::Future {
        Box::pin(self.clone().send(req))
    }
}
