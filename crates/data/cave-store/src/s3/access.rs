// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Who may use the S3 side. Asked before every handler:
//!
//! * a request signed with the key of the store, in a header or in the URL
//!   (AWS signature version 4, see [`super::sigv4`]), may do everything. The
//!   access key id is [`ACCESS_KEY`], the secret access key the value of
//!   `CAVE_STORE_SECRET`;
//! * a URL that the store has signed (`X-Cave-…`, see [`super::presigned`])
//!   may do the one thing it was signed for;
//! * a request that the server in front has let in ([`Admitted`]) may do
//!   everything;
//! * every other request may read, write, delete or list objects as far as the
//!   policy of the bucket allows it to everybody.

use super::policy::{self, BucketPolicy, Effect, PolicyContext};
use super::sigv4::{self, Pairs, Payload, Refusal};
use super::{presigned, routes};
use crate::StoreState;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{FromRequestParts, OriginalUri, RawPathParams, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::middleware::Next;
use axum::response::Response;
use http_body_util::LengthLimitError;
use std::sync::Arc;

/// The access key id that goes with the key of the store.
pub const ACCESS_KEY: &str = "cave-access-key";

/// Put in the extensions of a request by a server that has already asked who
/// it is from and has let it in.
#[derive(Debug, Clone, Copy)]
pub struct Admitted;

/// The longest object in one request, and the longest part, in bytes: 64 MiB.
/// It is in memory while it comes in.
pub const LONGEST_OBJECT: usize = 64 << 20;
/// The longest body of a request that is not about an object: 2 MiB.
const LONGEST_SETTING: usize = 2 << 20;
/// What signed pieces have beside the object.
const AROUND_PIECES: usize = 1 << 20;

const DENIED: Refusal = Refusal(
    StatusCode::FORBIDDEN,
    "AccessDenied",
    "the request is not signed, and the bucket does not allow it to everybody",
);

/// Whether a request has a signature that this side checks, or a part of one.
/// A server in front can let it through without a token of its own.
pub fn is_signed(headers: &HeaderMap, uri: &Uri) -> bool {
    let of_the_url = |pairs: Pairs| sigv4::is_in_url(&pairs) || presigned::is_in_url(&pairs);
    sigv4::is_in_header(headers) || sigv4::pairs_of(uri).is_ok_and(of_the_url)
}

/// The names in the path of the route.
#[derive(Default)]
struct Names {
    bucket: Option<String>,
    key: Option<String>,
}

/// Runs the handler if the request may do what it asks for.
pub async fn check(State(state): State<Arc<StoreState>>, request: Request, next: Next) -> Response {
    let path = request.uri().path().to_owned();
    match look(&state, request).await {
        Ok(request) => next.run(request).await,
        Err(Refusal(status, code, message)) => routes::s3_error(status, code, message, &path),
    }
}

async fn look(state: &StoreState, request: Request) -> Result<Request, Refusal> {
    let (mut parts, body) = request.into_parts();
    // With what a router around this one has taken off.
    let original = parts.extensions.get::<OriginalUri>();
    let uri = original.map_or_else(|| parts.uri.clone(), |OriginalUri(uri)| uri.clone());
    let pairs = sigv4::pairs_of(&uri)?;
    let names = names_of(&mut parts).await;

    let by_aws = sigv4::is_in_header(&parts.headers) || sigv4::is_in_url(&pairs);
    let kinds = [
        sigv4::is_in_header(&parts.headers),
        sigv4::is_in_url(&pairs),
        presigned::is_in_url(&pairs),
    ];
    if kinds.into_iter().filter(|kind| *kind).count() > 1 {
        let text = "the request has more than one signature";
        return Err(Refusal(StatusCode::BAD_REQUEST, "InvalidRequest", text));
    }
    let secret = state.s3_secret_key.as_bytes();
    if by_aws {
        let payload = sigv4::check(&parts, &uri, &pairs, ACCESS_KEY, secret)?;
        return with_body(parts, body, payload, names.key.is_some()).await;
    }
    if presigned::is_in_url(&pairs) {
        of_the_store(&parts, &pairs, &names, secret)?;
    } else if parts.extensions.get::<Admitted>().is_none() {
        for_everybody(state, &parts, &pairs, &names).await?;
    }
    with_body(parts, body, Payload::Unsigned, names.key.is_some()).await
}

async fn names_of(parts: &mut Parts) -> Names {
    let mut names = Names::default();
    if let Ok(params) = RawPathParams::from_request_parts(parts, &()).await {
        for (name, value) in &params {
            match name {
                "bucket" => names.bucket = Some(value.to_owned()),
                "key" => names.key = Some(value.to_owned()),
                _ => {}
            }
        }
    }
    names
}

/// Reads the body of a request that may do what it asks for, compares it with
/// the signature, and gives the handler what was signed.
async fn with_body(
    mut parts: Parts,
    body: Body,
    payload: Payload,
    is_about_object: bool,
) -> Result<Request, Refusal> {
    let longest = match is_about_object {
        true => LONGEST_OBJECT,
        false => LONGEST_SETTING,
    };
    let too_large = Refusal(
        StatusCode::BAD_REQUEST,
        "EntityTooLarge",
        "the body is longer than 64 MiB, or than 2 MiB if it is not an object or a part of one",
    );
    let around = match payload {
        Payload::Pieces(_) => AROUND_PIECES,
        _ => 0,
    };
    let announced = parts.headers.get(header::CONTENT_LENGTH);
    let announced = announced.and_then(|length| length.to_str().ok()?.parse::<usize>().ok());
    if announced.is_some_and(|length| length > longest + around) {
        return Err(too_large);
    }
    let bytes =
        to_bytes(body, longest + around).await.map_err(|e| {
            match std::error::Error::source(&e).is_some_and(|e| e.is::<LengthLimitError>()) {
                true => too_large,
                false => Refusal(
                    StatusCode::BAD_REQUEST,
                    "IncompleteBody",
                    "the body broke off",
                ),
            }
        })?;
    let bytes = match payload {
        Payload::Sha256(hash) => {
            sigv4::check_hash(&bytes, &hash)?;
            bytes
        }
        Payload::Pieces(pieces) => {
            let joined = pieces.join(&bytes)?;
            parts
                .headers
                .insert(header::CONTENT_LENGTH, joined.len().into());
            Bytes::from(joined)
        }
        Payload::Unsigned => bytes,
    };
    if bytes.len() > longest {
        return Err(too_large);
    }
    Ok(Request::from_parts(parts, bytes.into()))
}

/// A URL that the store has signed is for the object and nothing beside it.
fn of_the_store(parts: &Parts, pairs: &Pairs, names: &Names, secret: &[u8]) -> Result<(), Refusal> {
    let refuse = |text| Refusal(StatusCode::BAD_REQUEST, "InvalidRequest", text);
    let [algorithm, credential, expires, signature] = presigned::parameters(pairs).ok_or(refuse(
        "the URL has each of X-Cave-Algorithm, -Credential, -Expires and -Signature once, and no \
         other parameter",
    ))?;
    if algorithm != presigned::ALGORITHM {
        return Err(refuse("X-Cave-Algorithm is not CAVE1-HMAC-SHA256"));
    }
    if parts.headers.contains_key("x-amz-copy-source") {
        return Err(refuse("the URL is not for a copy of another object"));
    }
    let expires = expires.parse();
    let expires = expires.map_err(|_| refuse("X-Cave-Expires is not a number"))?;
    let (Some(bucket), Some(key)) = (&names.bucket, &names.key) else {
        return Err(DENIED);
    };
    let method = parts.method.as_str();
    presigned::verify(method, bucket, key, credential, expires, signature, secret).map_err(
        |reason| match reason {
            crate::StoreError::RequestExpired => {
                let text = "the URL has expired";
                Refusal(StatusCode::FORBIDDEN, "AccessDenied", text)
            }
            _ => {
                let text = "the signature does not fit the request";
                Refusal(StatusCode::FORBIDDEN, "SignatureDoesNotMatch", text)
            }
        },
    )
}

/// The action that a request without a signature asks for. None: it is not one
/// that a bucket can allow to everybody.
fn action(parts: &Parts, pairs: &Pairs, has_key: bool) -> Option<&'static str> {
    let has = |name: &str| pairs.iter().any(|(one, _)| one == name);
    let is_part = has("uploads") || has("uploadId") || has("partNumber");
    if parts.headers.contains_key("x-amz-copy-source") || is_part {
        return None;
    }
    let settings = [
        "acl",
        "encryption",
        "lifecycle",
        "notification",
        "policy",
        "tagging",
        "versioning",
        "delete",
    ];
    if settings.into_iter().any(has) {
        return None;
    }
    let of_a_version = has("versionId");
    match (&parts.method, has_key) {
        (&Method::GET | &Method::HEAD, true) if of_a_version => Some("s3:GetObjectVersion"),
        (&Method::GET | &Method::HEAD, true) => Some("s3:GetObject"),
        (&Method::PUT, true) => Some("s3:PutObject"),
        (&Method::DELETE, true) if of_a_version => Some("s3:DeleteObjectVersion"),
        (&Method::DELETE, true) => Some("s3:DeleteObject"),
        (&Method::GET, false) if has("location") => Some("s3:GetBucketLocation"),
        (&Method::GET | &Method::HEAD, false) => Some("s3:ListBucket"),
        _ => None,
    }
}

async fn for_everybody(
    state: &StoreState,
    parts: &Parts,
    pairs: &Pairs,
    names: &Names,
) -> Result<(), Refusal> {
    let bucket = names.bucket.as_ref().ok_or(DENIED)?;
    let action = action(parts, pairs, names.key.is_some()).ok_or(DENIED)?;
    let known = state.s3.get_bucket(bucket).await.map_err(|_| DENIED)?;
    let policy = known.policy.ok_or(DENIED)?;
    let policy: BucketPolicy = serde_json::from_str(&policy).map_err(|_| DENIED)?;
    let resource = policy::s3_resource_arn(bucket, names.key.as_deref());
    let context = PolicyContext {
        principal: "*",
        action,
        resource: &resource,
    };
    match policy::evaluate(&policy, &context) {
        Some(Effect::Allow) => Ok(()),
        _ => Err(DENIED),
    }
}
