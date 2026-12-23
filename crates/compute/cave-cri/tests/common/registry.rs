// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A small registry on 127.0.0.1 for the tests.
//!
//! It speaks as much of the distribution specification as a pull needs:
//! manifests by tag and by digest, blobs, a token service, and a redirect
//! of blobs to another server. What it serves is put in by the test, so it
//! can also serve what a registry should not. Every request is written down
//! with its `Authorization` header.

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::header;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use sha2::{Digest as _, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub const OCI_MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
pub const OCI_INDEX: &str = "application/vnd.oci.image.index.v1+json";
pub const DOCKER_MANIFEST: &str = "application/vnd.docker.distribution.manifest.v2+json";
pub const DOCKER_LIST: &str = "application/vnd.docker.distribution.manifest.list.v2+json";
pub const OCI_CONFIG: &str = "application/vnd.oci.image.config.v1+json";
pub const OCI_LAYER_GZIP: &str = "application/vnd.oci.image.layer.v1.tar+gzip";

/// `sha256:<hex>` of `data`.
pub fn digest_of(data: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(data)))
}

/// One request as the server saw it.
#[derive(Debug, Clone)]
pub struct Seen {
    pub path: String,
    pub query: String,
    pub authorization: Option<String>,
}

/// How the registry wants to be asked.
#[derive(Debug, Clone, Default)]
pub enum Access {
    #[default]
    Open,
    /// A token from the token service of this server. `account` is the
    /// `Authorization` value the token service asks for, `None` for a
    /// token that anybody gets.
    Token {
        account: Option<String>,
        /// Leave the scope out of the challenge.
        without_scope: bool,
    },
    /// User name and password with every request.
    Basic { authorization: String },
}

type StreamedBody = Box<dyn Fn() -> Body + Send + Sync>;

#[derive(Default)]
struct Content {
    /// `<repository>/manifests/<tag or digest>` and `<repository>/blobs/<digest>`.
    items: HashMap<String, (String, Bytes)>,
    streamed: HashMap<String, StreamedBody>,
    /// Blobs are answered with a redirect to this address.
    blobs_at: Option<String>,
    access: Access,
    /// Where tokens are said to be; `None`: here.
    token_service: Option<String>,
    tokens_given: u32,
    /// How many requests a token is good for; `None`: any number.
    token_uses: Option<u32>,
    uses_left: HashMap<String, u32>,
    seen: Vec<Seen>,
}

pub struct TestRegistry {
    /// `127.0.0.1:<port>`.
    pub address: String,
    content: Arc<Mutex<Content>>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for TestRegistry {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl TestRegistry {
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let content = Arc::new(Mutex::new(Content::default()));
        let app = Router::new()
            .fallback(serve)
            .with_state((address.clone(), content.clone()));
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            address,
            content,
            server,
        }
    }

    fn content(&self) -> std::sync::MutexGuard<'_, Content> {
        self.content.lock().unwrap()
    }

    /// `<address>/<repository>:<tag>`.
    pub fn reference(&self, repository: &str, tag: &str) -> String {
        format!("{}/{repository}:{tag}", self.address)
    }

    pub fn set_access(&self, access: Access) {
        self.content().access = access;
    }

    /// Say that tokens are at `url`.
    pub fn set_token_service(&self, url: &str) {
        self.content().token_service = Some(url.into());
    }

    pub fn set_token_uses(&self, uses: u32) {
        self.content().token_uses = Some(uses);
    }

    /// Answer requests for blobs with a redirect to `server`.
    pub fn redirect_blobs_to(&self, server: &TestRegistry) {
        self.content().blobs_at = Some(format!("http://{}", server.address));
    }

    /// Serve `data` as a manifest under `name`, a tag or a digest.
    pub fn put_manifest(&self, repository: &str, name: &str, media_type: &str, data: &[u8]) {
        self.content().items.insert(
            format!("{repository}/manifests/{name}"),
            (media_type.into(), Bytes::copy_from_slice(data)),
        );
    }

    /// Serve `data` as the blob `digest`, whether it is that blob or not.
    pub fn put_blob_as(&self, repository: &str, digest: &str, data: &[u8]) {
        self.content().items.insert(
            format!("{repository}/blobs/{digest}"),
            (
                "application/octet-stream".into(),
                Bytes::copy_from_slice(data),
            ),
        );
    }

    /// Serve `data` as a blob and return its digest.
    pub fn put_blob(&self, repository: &str, data: &[u8]) -> String {
        let digest = digest_of(data);
        self.put_blob_as(repository, &digest, data);
        digest
    }

    /// Serve the body `make` returns as the blob `digest`.
    pub fn put_streamed_blob(
        &self,
        repository: &str,
        digest: &str,
        make: impl Fn() -> Body + Send + Sync + 'static,
    ) {
        self.content()
            .streamed
            .insert(format!("{repository}/blobs/{digest}"), Box::new(make));
    }

    /// Everything that was asked for so far.
    pub fn seen(&self) -> Vec<Seen> {
        self.content().seen.clone()
    }

    pub fn seen_below(&self, prefix: &str) -> Vec<Seen> {
        let mut seen = self.seen();
        seen.retain(|s| s.path.starts_with(prefix));
        seen
    }
}

async fn serve(
    State((address, content)): State<(String, Arc<Mutex<Content>>)>,
    request: Request,
) -> Response {
    let path = request.uri().path().to_string();
    let query = request.uri().query().unwrap_or("").to_string();
    let authorization = authorization(request.headers());
    let mut content = content.lock().unwrap();
    content.seen.push(Seen {
        path: path.clone(),
        query: query.clone(),
        authorization: authorization.clone(),
    });

    if path == "/token" {
        return token(&mut content, authorization.as_deref());
    }
    let Some(item) = path.strip_prefix("/v2/") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Some(challenge) = refused(&mut content, &address, item, authorization.as_deref()) {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, challenge)],
            r#"{"errors":[{"code":"UNAUTHORIZED","message":"authentication required"}]}"#,
        )
            .into_response();
    }
    if let (Some(at), true) = (&content.blobs_at, item.contains("/blobs/")) {
        return (
            StatusCode::TEMPORARY_REDIRECT,
            [(header::LOCATION, format!("{at}{path}"))],
        )
            .into_response();
    }
    if let Some(make) = content.streamed.get(item) {
        return make().into_response();
    }
    match content.items.get(item) {
        Some((media_type, data)) => (
            [(header::CONTENT_TYPE, media_type.clone())],
            Body::from(data.clone()),
        )
            .into_response(),
        None => (
            StatusCode::NOT_FOUND,
            r#"{"errors":[{"code":"MANIFEST_UNKNOWN","message":"manifest unknown"}]}"#,
        )
            .into_response(),
    }
}

fn authorization(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::AUTHORIZATION)?;
    Some(value.to_str().unwrap().to_string())
}

/// The token service: a new token for each call.
fn token(content: &mut Content, authorization: Option<&str>) -> Response {
    let Access::Token { account, .. } = &content.access else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if account.is_some() && account.as_deref() != authorization {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    content.tokens_given += 1;
    let token = format!("ticket-{}", content.tokens_given);
    if let Some(uses) = content.token_uses {
        content.uses_left.insert(token.clone(), uses);
    }
    axum::Json(serde_json::json!({ "token": token, "expires_in": 300 })).into_response()
}

/// The challenge for a request that may not have `item`, `None` if it may.
fn refused(
    content: &mut Content,
    address: &str,
    item: &str,
    authorization: Option<&str>,
) -> Option<String> {
    match content.access.clone() {
        Access::Open => None,
        Access::Basic {
            authorization: expected,
        } => (authorization != Some(&expected)).then(|| r#"Basic realm="test""#.to_string()),
        Access::Token { without_scope, .. } => {
            let given = content.tokens_given;
            let token = authorization.and_then(|a| a.strip_prefix("Bearer "));
            let known = token.is_some_and(|t| (1..=given).any(|n| t == format!("ticket-{n}")));
            let usable = known
                && match content.uses_left.get_mut(token.unwrap()) {
                    None => true,
                    Some(0) => false,
                    Some(left) => {
                        *left -= 1;
                        true
                    }
                };
            if usable {
                return None;
            }
            let repository = item
                .split("/manifests/")
                .next()
                .unwrap()
                .split("/blobs/")
                .next()
                .unwrap();
            let here = format!("http://{address}/token");
            let realm = content.token_service.as_ref().unwrap_or(&here);
            let mut challenge = format!(r#"Bearer realm="{realm}",service="test registry""#);
            if !without_scope {
                challenge.push_str(&format!(r#",scope="repository:{repository}:pull""#));
            }
            Some(challenge)
        }
    }
}
