// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! How long the body of a request to the S3 side can be, where a URL of the
//! store leads, and what is left of a store in memory.

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use cave_store::s3::Admitted;
use cave_store::{StoreState, router};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const MIB: usize = 1 << 20;

async fn send(app: &Router, request: Request<Body>) -> (u16, String, String) {
    let answer = app.clone().oneshot(request).await.unwrap();
    let status = answer.status().as_u16();
    let etag = answer.headers().get("etag");
    let etag = etag.map_or("", |etag| etag.to_str().unwrap()).to_owned();
    let body = axum::body::to_bytes(answer.into_body(), usize::MAX).await;
    let body = String::from_utf8_lossy(&body.unwrap()).into_owned();
    (status, body, etag)
}

/// A request that the server in front has let in.
fn admitted(method: &str, path: &str, body: impl Into<Body>) -> Request<Body> {
    let request = Request::builder().method(method).uri(path);
    let request = request.extension(Admitted).header("host", "localhost");
    request.body(body.into()).unwrap()
}

async fn with_bucket() -> Router {
    let app = router(StoreState::in_memory());
    let made = send(&app, admitted("PUT", "/s3/bucket", "")).await;
    assert_eq!(made.0, 200);
    app
}

#[tokio::test]
async fn an_object_comes_in_parts_of_more_than_five_mebibytes() {
    let app = with_bucket().await;
    let (_, begun, _) = send(&app, admitted("POST", "/s3/bucket/a?uploads", "")).await;
    let id = begun.split_once("<UploadId>").unwrap().1;
    let id = id.split_once("</UploadId>").unwrap().0;
    let mut list = String::new();
    for (number, length) in [(1, 5 * MIB), (2, 16 * MIB), (3, 1)] {
        let path = format!("/s3/bucket/a?partNumber={number}&uploadId={id}");
        let (status, answer, etag) = send(&app, admitted("PUT", &path, vec![7; length])).await;
        assert_eq!(status, 200, "{answer}");
        list += &format!("<Part><PartNumber>{number}</PartNumber><ETag>{etag}</ETag></Part>");
    }
    let path = format!("/s3/bucket/a?uploadId={id}");
    let list = format!("<CompleteMultipartUpload>{list}</CompleteMultipartUpload>");
    let (status, answer, _) = send(&app, admitted("POST", &path, list)).await;
    assert_eq!(status, 200, "{answer}");
    let (status, object, _) = send(&app, admitted("GET", "/s3/bucket/a", "")).await;
    assert_eq!((status, object.len()), (200, 21 * MIB + 1));
}

#[tokio::test]
async fn a_body_has_a_longest_length() {
    let app = with_bucket().await;
    let object = "/s3/bucket/a";
    let longest = admitted("PUT", object, vec![7; 64 * MIB]);
    assert_eq!(send(&app, longest).await.0, 200);
    let too_long = admitted("PUT", object, vec![7; 64 * MIB + 1]);
    let (status, answer, _) = send(&app, too_long).await;
    assert_eq!(status, 400);
    assert!(answer.contains("<Code>EntityTooLarge</Code>"), "{answer}");
    // What is about a bucket is short.
    let too_long = admitted("PUT", "/s3/bucket?policy", vec![b' '; 2 * MIB + 1]);
    let (status, answer, _) = send(&app, too_long).await;
    assert_eq!(status, 400);
    assert!(answer.contains("<Code>EntityTooLarge</Code>"), "{answer}");
    // Whoever may not do it hears that first.
    let request = Request::put(object).body(Body::from(vec![7; 65 * MIB]));
    assert_eq!(send(&app, request.unwrap()).await.0, 403);
}

#[tokio::test]
async fn a_url_of_the_store_leads_to_it() {
    let app = with_bucket().await;
    let put = admitted("PUT", "/s3/bucket/a%20b", "text");
    assert_eq!(send(&app, put).await.0, 200);
    let body = json!({"bucket": "bucket", "key": "a b", "method": "GET", "expires_in": 60});
    for (host, scheme, expected) in [
        (
            "127.0.0.1:8080",
            None,
            "http://127.0.0.1:8080/s3/bucket/a%20b?",
        ),
        ("[::1]:8080", None, "http://[::1]:8080/s3/bucket/a%20b?"),
        (
            "store.example.com",
            Some("https"),
            "https://store.example.com/s3/bucket/a%20b?",
        ),
        (
            "store.example.com",
            Some("ftp"),
            "http://store.example.com/s3/bucket/a%20b?",
        ),
    ] {
        let mut request = admitted("POST", "/s3/presign", body.to_string());
        let headers = request.headers_mut();
        headers.insert("content-type", "application/json".parse().unwrap());
        headers.insert("host", host.parse().unwrap());
        if let Some(scheme) = scheme {
            headers.insert("x-forwarded-proto", scheme.parse().unwrap());
        }
        let (status, answer, _) = send(&app, request).await;
        assert_eq!(status, 200, "{answer}");
        let answer: Value = serde_json::from_str(&answer).unwrap();
        let url = answer["url"].as_str().unwrap();
        assert!(url.starts_with(expected), "{url}");
        let path = &url[url.find("/s3/").unwrap()..];
        let get = Request::get(path).body(Body::empty()).unwrap();
        let (status, text, _) = send(&app, get).await;
        assert_eq!((status, text.as_str()), (200, "text"));
    }
    for host in ["", "a b", "me@example.com", "example.com/x"] {
        let mut request = admitted("POST", "/s3/presign", body.to_string());
        let headers = request.headers_mut();
        headers.insert("content-type", "application/json".parse().unwrap());
        headers.insert("host", host.parse().unwrap());
        assert_eq!(send(&app, request).await.0, 400, "{host:?}");
    }
}

#[test]
fn a_store_in_memory_takes_its_files_along() {
    let parent = TempDir::new().unwrap();
    let count = || std::fs::read_dir(parent.path()).unwrap().count();
    let store = StoreState::in_memory_with_files_in(parent.path()).unwrap();
    assert_eq!(count(), 1);
    drop(store);
    assert_eq!(count(), 0);
}
