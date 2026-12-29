// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! An upload in parts belongs to its bucket and key, and an access list that
//! nobody would ask is not taken.

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use cave_store::s3::Admitted;
use cave_store::{StoreState, router};
use tower::ServiceExt;

const EVERYBODY: &str = r#"<AccessControlPolicy><AccessControlList><Grant><Grantee><URI>http://acs.amazonaws.com/groups/global/AllUsers</URI></Grantee><Permission>READ</Permission></Grant></AccessControlList></AccessControlPolicy>"#;

/// Status, body and `ETag` of a request that the server in front has let in.
async fn ask(
    app: &Router,
    line: &str,
    header: Option<(&str, &str)>,
    body: &'static str,
) -> (u16, String, String) {
    let (method, path) = line.split_once(' ').unwrap();
    let request = Request::builder().method(method).uri(format!("/s3{path}"));
    let mut request = request.extension(Admitted).header("host", "localhost");
    if let Some((name, value)) = header {
        request = request.header(name, value);
    }
    let answer = app.clone().oneshot(request.body(Body::from(body)).unwrap());
    let answer = answer.await.unwrap();
    let status = answer.status().as_u16();
    let etag = answer.headers().get("etag");
    let etag = etag.map_or("", |e| e.to_str().unwrap()).to_owned();
    let body = axum::body::to_bytes(answer.into_body(), usize::MAX).await;
    let body = String::from_utf8_lossy(&body.unwrap()).into_owned();
    (status, body, etag)
}

async fn with_buckets() -> Router {
    let app = router(StoreState::in_memory());
    for bucket in ["bucket", "other"] {
        assert_eq!(ask(&app, &format!("PUT /{bucket}"), None, "").await.0, 200);
    }
    app
}

#[tokio::test]
async fn an_upload_in_parts_belongs_to_its_bucket_and_key() {
    let app = with_buckets().await;
    let (_, begun, _) = ask(&app, "POST /bucket/a?uploads", None, "").await;
    let id = begun.split_once("<UploadId>").unwrap().1;
    let id = id.split_once("</UploadId>").unwrap().0;
    let part = |at: &str| format!("PUT {at}?partNumber=1&uploadId={id}");
    let whole = |method: &str, at: &str| format!("{method} {at}?uploadId={id}");

    let (status, _, etag) = ask(&app, &part("/bucket/a"), None, "ours").await;
    assert_eq!(status, 200);
    let list = format!(
        "<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>{etag}</ETag></Part></CompleteMultipartUpload>"
    );
    let list: &'static str = list.leak();

    for elsewhere in ["/other/a", "/bucket/b"] {
        for (line, body) in [
            (part(elsewhere), "theirs"),
            (whole("POST", elsewhere), list),
            (whole("DELETE", elsewhere), ""),
        ] {
            let (status, answer, _) = ask(&app, &line, None, body).await;
            assert_eq!(status, 404, "{line}: {answer}");
            assert!(answer.contains("<Code>NoSuchUpload</Code>"), "{answer}");
        }
    }

    let (status, answer, _) = ask(&app, &whole("POST", "/bucket/a"), None, list).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(ask(&app, "GET /bucket/a", None, "").await.1, "ours");
}

/// Buckets and objects are private, and a policy says who else may: S3 calls
/// that "bucket owner enforced".
#[tokio::test]
async fn an_access_list_is_refused_that_would_say_something_else() {
    let app = with_buckets().await;
    assert_eq!(ask(&app, "PUT /bucket/a", None, "content").await.0, 200);
    let public = Some(("x-amz-acl", "public-read"));
    let grant = Some(("x-amz-grant-read", "id=\"somebody\""));
    for (line, header, body) in [
        ("PUT /bucket?acl", None, EVERYBODY),
        ("PUT /bucket?acl", public, ""),
        ("PUT /bucket?acl", grant, ""),
        ("PUT /bucket/a?acl", None, EVERYBODY),
        ("PUT /bucket/a?acl", public, ""),
        ("PUT /bucket/b", public, "content"),
        ("POST /bucket/b?uploads", public, ""),
        ("PUT /third", public, ""),
    ] {
        let (status, answer, _) = ask(&app, line, header, body).await;
        assert_eq!(status, 400, "{line}: {answer}");
        let code = "<Code>AccessControlListNotSupported</Code>";
        assert!(answer.contains(code), "{line}: {answer}");
    }
    // Nothing of it has happened, and the object is what it was.
    assert_eq!(ask(&app, "GET /bucket/a", None, "").await.1, "content");
    assert_eq!(ask(&app, "GET /bucket/b", None, "").await.0, 404);
    assert_eq!(ask(&app, "HEAD /third", None, "").await.0, 404);
}

/// What says the same as the store does is taken.
#[tokio::test]
async fn an_access_list_that_says_private_is_taken() {
    let app = with_buckets().await;
    for same in ["private", "bucket-owner-full-control"] {
        let same = Some(("x-amz-acl", same));
        for line in ["PUT /bucket/a", "PUT /bucket?acl", "PUT /bucket/a?acl"] {
            assert_eq!(ask(&app, line, same, "").await.0, 200, "{line}");
        }
    }
    assert_eq!(
        ask(&app, "PUT /nowhere?acl", Some(("x-amz-acl", "private")), "")
            .await
            .0,
        404
    );
}
