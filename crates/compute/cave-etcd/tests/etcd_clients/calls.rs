// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What a call is like: `grpcHandlerFunc` in etcd's `server/embed/serve.go`.

use super::*;
use axum::body::Body;
use axum::http::{header::CONTENT_TYPE, StatusCode, Version};
use tower::ServiceExt;

#[tokio::test]
async fn a_call_is_grpc_over_http2() {
    let server = Server::new();
    // One message, a put of `a`.
    let message = [0, 0, 0, 0, 3, 10, 1, b'a'];
    let call = |version, kind: Option<&str>| {
        let mut request = axum::http::Request::post("/etcdserverpb.KV/Put").version(version);
        if let Some(kind) = kind {
            request = request.header(CONTENT_TYPE, kind);
        }
        let request = request.body(Body::from(message.to_vec())).unwrap();
        let answer = server.routes.clone().oneshot(request);
        async move { answer.await.unwrap().status() }
    };
    for (version, kind) in [
        (Version::HTTP_11, Some("application/grpc")),
        (Version::HTTP_11, Some("text/plain")),
        (Version::HTTP_2, Some("text/plain")),
        (Version::HTTP_2, Some("application/json")),
        (Version::HTTP_2, Some("application/grpc-web")),
        (Version::HTTP_2, None),
    ] {
        let status = call(version, kind).await;
        let expected = StatusCode::UNSUPPORTED_MEDIA_TYPE;
        assert_eq!(status, expected, "{version:?} {kind:?}");
    }
    assert_eq!(server.range(all()).await.count, 0);
    for kind in ["application/grpc", "application/grpc+proto"] {
        assert_eq!(call(Version::HTTP_2, Some(kind)).await, StatusCode::OK);
        assert!(server.get("a").await.is_some());
        server.delete("a", "").await;
    }
}
