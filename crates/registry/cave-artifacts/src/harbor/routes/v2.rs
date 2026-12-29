// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
// Ported in part from goharbor/harbor, Apache-2.0: Copyright Project Harbor Authors
// Source: goharbor/harbor@c80058d52f555c9bd4552ea14c9d3e73ba0e4b12 src/server/registry/handler.go + OCI distribution-spec v1.1
//! Docker Registry V2 + OCI Distribution Spec 1.1 routes.
//!
//! All repository-scoped endpoints are dispatched through a single
//! catch-all handler because axum cannot place wildcards in the middle
//! of a path (e.g. `/v2/{*name}/manifests/{ref}` is not legal).

use axum::{
    Extension, Router,
    body::Body,
    extract::{Path, Query, State},
    http::{Method, StatusCode, header},
    response::Response,
    routing::{any, get},
};
use std::{collections::HashMap, sync::Arc};

use crate::harbor::{
    RegistryState, Writer,
    models::{
        Catalog, ERR_BLOB_UNKNOWN, ERR_BLOB_UPLOAD_INVALID, ERR_BLOB_UPLOAD_UNKNOWN, ERR_DENIED,
        ERR_DIGEST_INVALID, ERR_MANIFEST_UNKNOWN, ERR_NAME_UNKNOWN, ERR_SIZE_INVALID,
        ERR_TOO_MANY_REQUESTS, ERR_UNSUPPORTED, ReferrersResponse, RegistryErrors, TagList, V2Op,
        classify_v2_path,
    },
    storage::UploadError,
};

// ── Router ────────────────────────────────────────────────────────────────────

/// The longest manifest, in bytes: 4 MiB, what the distribution specification
/// wants every registry to take.
const LARGEST_MANIFEST: usize = 4 << 20;

pub fn router(state: Arc<RegistryState>) -> Router {
    Router::new()
        .route("/v2/", get(version_check))
        .route("/v2/_catalog", get(catalog))
        .route("/v2/{*path}", any(dispatch))
        .with_state(state)
}

// ── Response helpers ──────────────────────────────────────────────────────────

fn json_response(status: StatusCode, body: String) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(body))
        .unwrap()
}

fn registry_error(status: StatusCode, code: &str, message: &str) -> Response {
    json_response(status, RegistryErrors::new(code, message).to_json())
}

fn method_not_allowed() -> Response {
    registry_error(
        StatusCode::METHOD_NOT_ALLOWED,
        ERR_UNSUPPORTED,
        "method not allowed",
    )
}

fn no_such_upload() -> Response {
    registry_error(
        StatusCode::NOT_FOUND,
        ERR_BLOB_UPLOAD_UNKNOWN,
        "upload session not found",
    )
}

// ── Version check ─────────────────────────────────────────────────────────────

/// GET /v2/  — Docker Distribution API version check.
async fn version_check() -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header("Docker-Distribution-API-Version", "registry/2.0")
        .header(header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from("{}"))
        .unwrap()
}

// ── Catalog ───────────────────────────────────────────────────────────────────

#[derive(serde::Deserialize)]
struct PaginationQuery {
    n: Option<usize>,
    last: Option<String>,
}

/// GET /v2/_catalog  — list repositories.
async fn catalog(
    State(state): State<Arc<RegistryState>>,
    Query(q): Query<PaginationQuery>,
) -> Response {
    let mut repos = state.storage.list_repos().await;

    if let Some(ref last) = q.last {
        repos = repos
            .into_iter()
            .skip_while(|r| r != last)
            .skip(1)
            .collect();
    }
    if let Some(n) = q.n {
        repos.truncate(n);
    }

    let cat = Catalog {
        repositories: repos,
    };
    json_response(StatusCode::OK, serde_json::to_string(&cat).unwrap())
}

// ── Dispatcher ────────────────────────────────────────────────────────────────

async fn dispatch(
    method: Method,
    Path(path): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    State(state): State<Arc<RegistryState>>,
    writer: Option<Extension<Writer>>,
    headers: axum::http::HeaderMap,
    body: Body,
) -> Response {
    match classify_v2_path(&path) {
        V2Op::TagsList(name) => tags_list(state, &name, &query).await,

        V2Op::Manifest(name, reference) => match method {
            Method::GET => get_manifest(state, &name, &reference, false).await,
            Method::HEAD => get_manifest(state, &name, &reference, true).await,
            Method::PUT => put_manifest(state, &name, &reference, headers, body).await,
            Method::DELETE => delete_manifest(state, &name, &reference).await,
            _ => method_not_allowed(),
        },

        V2Op::Blob(name, digest) => match method {
            Method::GET => get_blob(state, &name, &digest, false).await,
            Method::HEAD => get_blob(state, &name, &digest, true).await,
            Method::DELETE => delete_blob(state, &name, &digest).await,
            _ => method_not_allowed(),
        },

        V2Op::BlobUploadInitiate(name) if method == Method::POST => {
            let writer = writer.map_or_else(Writer::default, |Extension(writer)| writer);
            initiate_upload(state, &name, &query, &writer).await
        }

        V2Op::BlobUploadSession(name, uuid) if !state.storage.is_upload_of(&uuid, &name).await => {
            no_such_upload()
        }

        V2Op::BlobUploadSession(name, uuid) => match method {
            Method::PATCH => patch_upload(state, &name, &uuid, body).await,
            Method::PUT => complete_upload(state, &name, &uuid, &query, body).await,
            Method::DELETE => cancel_upload(state, &name, &uuid).await,
            _ => method_not_allowed(),
        },

        V2Op::Referrers(name, digest) if method == Method::GET => {
            get_referrers(state, &name, &digest, &query).await
        }

        _ => registry_error(
            StatusCode::NOT_FOUND,
            ERR_NAME_UNKNOWN,
            "resource not found",
        ),
    }
}

// ── Tags ──────────────────────────────────────────────────────────────────────

async fn tags_list(
    state: Arc<RegistryState>,
    name: &str,
    query: &HashMap<String, String>,
) -> Response {
    let mut tags = state.storage.list_tags(name).await;

    if let Some(last) = query.get("last") {
        tags = tags.into_iter().skip_while(|t| t != last).skip(1).collect();
    }
    if let Some(n) = query.get("n").and_then(|v| v.parse::<usize>().ok()) {
        tags.truncate(n);
    }

    let list = TagList {
        name: name.to_string(),
        tags,
    };
    json_response(StatusCode::OK, serde_json::to_string(&list).unwrap())
}

// ── Manifests ────────────────────────────────────────────────────────────────

async fn get_manifest(
    state: Arc<RegistryState>,
    name: &str,
    reference: &str,
    head_only: bool,
) -> Response {
    match state.storage.get_manifest(name, reference).await {
        None => registry_error(
            StatusCode::NOT_FOUND,
            ERR_MANIFEST_UNKNOWN,
            "manifest unknown",
        ),
        Some(entry) => {
            let size = entry.data.len();
            let builder = Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, entry.content_type.clone())
                .header("Docker-Content-Digest", entry.digest.clone())
                .header(header::CONTENT_LENGTH, size)
                .header("Docker-Distribution-API-Version", "registry/2.0");

            if head_only {
                builder.body(axum::body::Body::empty()).unwrap()
            } else {
                builder.body(axum::body::Body::from(entry.data)).unwrap()
            }
        }
    }
}

async fn put_manifest(
    state: Arc<RegistryState>,
    name: &str,
    reference: &str,
    headers: axum::http::HeaderMap,
    body: Body,
) -> Response {
    let Ok(body) = axum::body::to_bytes(body, LARGEST_MANIFEST).await else {
        return registry_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            ERR_SIZE_INVALID,
            "the manifest is longer than 4 MiB, or broke off",
        );
    };
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/vnd.oci.image.manifest.v1+json")
        .to_string();

    // Extract subject_digest and artifact_type from the manifest for OCI 1.1 referrers
    let (subject_digest, artifact_type) = extract_oci_fields(&body);

    let digest = state
        .storage
        .store_manifest(
            name,
            reference,
            content_type,
            body,
            subject_digest,
            artifact_type,
        )
        .await;

    Response::builder()
        .status(StatusCode::CREATED)
        .header(
            header::LOCATION,
            format!("/v2/{}/manifests/{}", name, reference),
        )
        .header("Docker-Content-Digest", &digest)
        .header(header::CONTENT_LENGTH, 0)
        .body(axum::body::Body::empty())
        .unwrap()
}

async fn delete_manifest(state: Arc<RegistryState>, name: &str, reference: &str) -> Response {
    if state.storage.delete_manifest(name, reference).await {
        Response::builder()
            .status(StatusCode::ACCEPTED)
            .body(axum::body::Body::empty())
            .unwrap()
    } else {
        registry_error(
            StatusCode::NOT_FOUND,
            ERR_MANIFEST_UNKNOWN,
            "manifest unknown",
        )
    }
}

/// Pull subject + artifactType from a raw OCI manifest JSON (best-effort).
fn extract_oci_fields(data: &[u8]) -> (Option<String>, Option<String>) {
    let v: serde_json::Value = match serde_json::from_slice(data) {
        Ok(v) => v,
        Err(_) => return (None, None),
    };
    let subject = v
        .get("subject")
        .and_then(|s| s.get("digest"))
        .and_then(|d| d.as_str())
        .map(|s| s.to_string());
    let artifact_type = v
        .get("artifactType")
        .and_then(|a| a.as_str())
        .map(|s| s.to_string());
    (subject, artifact_type)
}

// ── Blobs ─────────────────────────────────────────────────────────────────────

async fn get_blob(
    state: Arc<RegistryState>,
    name: &str,
    digest: &str,
    head_only: bool,
) -> Response {
    let unknown = || registry_error(StatusCode::NOT_FOUND, ERR_BLOB_UNKNOWN, "blob unknown");
    if !state.storage.repo_has_blob(digest, name).await {
        return unknown();
    }
    let Some(length) = state.storage.blob_length(digest).await else {
        return unknown();
    };
    let body = if head_only {
        Body::empty()
    } else {
        match state.storage.blob_body(digest).await {
            Some(body) => body,
            None => return unknown(),
        }
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_LENGTH, length)
        .header("Docker-Content-Digest", digest)
        .body(body)
        .unwrap()
}

async fn delete_blob(state: Arc<RegistryState>, name: &str, digest: &str) -> Response {
    if state.storage.delete_blob(digest, name).await {
        Response::builder()
            .status(StatusCode::ACCEPTED)
            .body(axum::body::Body::empty())
            .unwrap()
    } else {
        registry_error(StatusCode::NOT_FOUND, ERR_BLOB_UNKNOWN, "blob unknown")
    }
}

// ── Blob uploads ──────────────────────────────────────────────────────────────

async fn initiate_upload(
    state: Arc<RegistryState>,
    name: &str,
    query: &HashMap<String, String>,
    Writer(writer): &Writer,
) -> Response {
    // Cross-repo mount
    if let (Some(mount), Some(from)) = (query.get("mount"), query.get("from")) {
        if state.storage.mount_blob(mount, from, name).await {
            return Response::builder()
                .status(StatusCode::CREATED)
                .header(header::LOCATION, format!("/v2/{}/blobs/{}", name, mount))
                .header("Docker-Content-Digest", mount.as_str())
                .header(header::CONTENT_LENGTH, 0)
                .body(axum::body::Body::empty())
                .unwrap();
        }
        // Mount failed — fall through to normal upload
    }

    let uuid = match state.storage.begin_upload(name, writer).await {
        Ok(uuid) => uuid,
        Err(error) => return upload_error(&error),
    };
    Response::builder()
        .status(StatusCode::ACCEPTED)
        .header(
            header::LOCATION,
            format!("/v2/{}/blobs/uploads/{}", name, uuid),
        )
        .header("Docker-Upload-UUID", uuid.as_str())
        .header("Range", "0-0")
        .header(header::CONTENT_LENGTH, 0)
        .body(axum::body::Body::empty())
        .unwrap()
}

fn upload_error(error: &UploadError) -> Response {
    let (status, code) = match error {
        UploadError::Unknown => (StatusCode::NOT_FOUND, ERR_BLOB_UPLOAD_UNKNOWN),
        UploadError::TooLong(_) => (StatusCode::PAYLOAD_TOO_LARGE, ERR_SIZE_INVALID),
        UploadError::TooMuch(_) => (StatusCode::TOO_MANY_REQUESTS, ERR_TOO_MANY_REQUESTS),
        UploadError::ProjectFull(_) => (StatusCode::FORBIDDEN, ERR_DENIED),
        UploadError::BrokenOff => (StatusCode::BAD_REQUEST, ERR_BLOB_UPLOAD_INVALID),
        UploadError::Digest => {
            let message = "digest mismatch — blob corrupted";
            return registry_error(StatusCode::BAD_REQUEST, ERR_BLOB_UPLOAD_INVALID, message);
        }
        UploadError::Storage(error) => {
            tracing::error!(%error, "a layer cannot be stored");
            let message = "the layer cannot be stored";
            let status = StatusCode::INTERNAL_SERVER_ERROR;
            return registry_error(status, ERR_BLOB_UPLOAD_INVALID, message);
        }
    };
    registry_error(status, code, &error.to_string())
}

async fn patch_upload(state: Arc<RegistryState>, name: &str, uuid: &str, body: Body) -> Response {
    let sent = state.storage.append_upload(uuid, body.into_data_stream());
    match sent.await {
        Err(error) => upload_error(&error),
        Ok(length) => Response::builder()
            .status(StatusCode::ACCEPTED)
            .header(
                header::LOCATION,
                format!("/v2/{}/blobs/uploads/{}", name, uuid),
            )
            .header("Docker-Upload-UUID", uuid)
            .header("Range", format!("0-{}", length.saturating_sub(1)))
            .header(header::CONTENT_LENGTH, 0)
            .body(Body::empty())
            .unwrap(),
    }
}

async fn complete_upload(
    state: Arc<RegistryState>,
    name: &str,
    uuid: &str,
    query: &HashMap<String, String>,
    body: Body,
) -> Response {
    let Some(digest) = query.get("digest") else {
        return registry_error(
            StatusCode::BAD_REQUEST,
            ERR_DIGEST_INVALID,
            "digest query parameter required",
        );
    };
    let sent = state.storage.append_upload(uuid, body.into_data_stream());
    if let Err(error) = sent.await {
        return upload_error(&error);
    }
    match state.storage.finish_upload(uuid, digest).await {
        Err(error) => upload_error(&error),
        Ok(digest) => Response::builder()
            .status(StatusCode::CREATED)
            .header(header::LOCATION, format!("/v2/{}/blobs/{}", name, digest))
            .header("Docker-Content-Digest", digest.as_str())
            .header(header::CONTENT_LENGTH, 0)
            .body(Body::empty())
            .unwrap(),
    }
}

async fn cancel_upload(state: Arc<RegistryState>, _name: &str, uuid: &str) -> Response {
    state.storage.cancel_upload(uuid).await;
    Response::builder()
        .status(StatusCode::NO_CONTENT)
        .body(axum::body::Body::empty())
        .unwrap()
}

// ── OCI 1.1 Referrers ─────────────────────────────────────────────────────────

async fn get_referrers(
    state: Arc<RegistryState>,
    name: &str,
    digest: &str,
    query: &HashMap<String, String>,
) -> Response {
    let artifact_type_filter = query.get("artifactType").map(|s| s.as_str());
    let manifests = state
        .storage
        .get_referrers_in(name, digest, artifact_type_filter)
        .await;
    let resp = ReferrersResponse::new(manifests);
    Response::builder()
        .status(StatusCode::OK)
        .header(
            header::CONTENT_TYPE,
            "application/vnd.oci.image.index.v1+json",
        )
        .header("OCI-Referrers-State", "enabled")
        .body(axum::body::Body::from(
            serde_json::to_string(&resp).unwrap(),
        ))
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harbor::storage::compute_digest;
    use bytes::Bytes;

    fn make_state() -> Arc<RegistryState> {
        Arc::new(RegistryState::default())
    }

    #[tokio::test]
    async fn version_check_returns_200() {
        let resp = version_check().await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get("docker-distribution-api-version")
                .unwrap(),
            "registry/2.0"
        );
    }

    /// A layer comes in one request, and most have more than the 2 MB that a
    /// handler takes when nobody says otherwise.
    #[tokio::test]
    async fn a_layer_of_some_megabytes_is_pushed_and_pulled() {
        use axum::http::Request;
        use tower::ServiceExt;
        let app = router(make_state());
        let layer = Bytes::from(vec![7; 5 * 1024 * 1024]);
        let digest = compute_digest(&layer);
        let ask = |method: &str, path: &str, body: Bytes| {
            let request = Request::builder().method(method).uri(path);
            app.clone()
                .oneshot(request.body(axum::body::Body::from(body)).unwrap())
        };
        let begun = ask("POST", "/v2/a/b/blobs/uploads/", Bytes::new()).await;
        let place = begun.unwrap().headers()[header::LOCATION]
            .to_str()
            .unwrap()
            .to_owned();
        let sent = ask("PATCH", &place, layer.clone()).await.unwrap();
        assert_eq!(sent.status(), StatusCode::ACCEPTED);
        let end = format!("{place}?digest={digest}");
        let ended = ask("PUT", &end, Bytes::new()).await.unwrap();
        assert_eq!(ended.status(), StatusCode::CREATED);
        let path = format!("/v2/a/b/blobs/{digest}");
        let pulled = ask("GET", &path, Bytes::new()).await.unwrap();
        let pulled = axum::body::to_bytes(pulled.into_body(), usize::MAX).await;
        assert!(pulled.unwrap() == layer);
    }

    /// A token names a repository, so what is asked for by the name of one is
    /// what that one has.
    #[tokio::test]
    async fn a_repository_answers_with_what_it_has() {
        use axum::http::Request;
        use tower::ServiceExt;
        let app = router(make_state());
        let ask = |method: &str, path: String, body: &'static str| {
            let request = Request::builder().method(method).uri(path);
            app.clone()
                .oneshot(request.body(axum::body::Body::from(body)).unwrap())
        };
        let status = |method: &'static str, path: String, body: &'static str| async move {
            ask(method, path, body).await.unwrap().status().as_u16()
        };
        let place = |begun: Response| {
            let place = begun.headers()[header::LOCATION].to_str().unwrap();
            place.rsplit('/').next().unwrap().to_owned()
        };
        let begun = ask("POST", "/v2/a/b/blobs/uploads/".into(), "").await;
        let upload = place(begun.unwrap());
        let digest = compute_digest(b"a layer");

        // An upload that somebody has begun in one is not there in another.
        let there = format!("/v2/c/d/blobs/uploads/{upload}");
        assert_eq!(status("PATCH", there.clone(), "x").await, 404);
        let end = format!("{there}?digest={digest}");
        assert_eq!(status("PUT", end, "a layer").await, 404);
        assert_eq!(status("DELETE", there, "").await, 404);
        let here = format!("/v2/a/b/blobs/uploads/{upload}?digest={digest}");
        assert_eq!(status("PUT", here, "a layer").await, 201);

        let blob = |name: &str| format!("/v2/{name}/blobs/{digest}");
        for method in ["HEAD", "GET", "DELETE"] {
            assert_eq!(status(method, blob("c/d"), "").await, 404, "{method}");
        }
        assert_eq!(status("GET", blob("a/b"), "").await, 200);
        // Until it is mounted there.
        let mount = format!("/v2/c/d/blobs/uploads/?mount={digest}&from=a/b");
        assert_eq!(status("POST", mount, "").await, 201);
        assert_eq!(status("GET", blob("c/d"), "").await, 200);
        assert_eq!(status("DELETE", blob("a/b"), "").await, 202);
        assert_eq!(status("GET", blob("a/b"), "").await, 404);
        assert_eq!(status("GET", blob("c/d"), "").await, 200);
    }

    #[tokio::test]
    async fn a_repository_names_the_referrers_it_has() {
        let state = make_state();
        let subject = compute_digest(b"an image");
        let manifest = format!(r#"{{"subject":{{"digest":"{subject}"}}}}"#);
        let headers = axum::http::HeaderMap::new();
        put_manifest(state.clone(), "a/b", "sbom", headers, manifest.into()).await;
        for (name, count) in [("a/b", 1), ("c/d", 0)] {
            let answer = get_referrers(state.clone(), name, &subject, &HashMap::new()).await;
            let body = axum::body::to_bytes(answer.into_body(), 1 << 20).await;
            let body: serde_json::Value = serde_json::from_slice(&body.unwrap()).unwrap();
            assert_eq!(body["manifests"].as_array().unwrap().len(), count, "{name}");
        }
    }

    #[tokio::test]
    async fn catalog_empty() {
        let state = make_state();
        let resp = catalog(
            State(state),
            Query(PaginationQuery {
                n: None,
                last: None,
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn blob_round_trip() {
        let state = make_state();
        let data = Bytes::from_static(b"hello blob");
        let digest = compute_digest(&data);
        state
            .storage
            .store_blob(digest.clone(), data.clone(), "testrepo")
            .await;

        let resp = get_blob(Arc::clone(&state), "testrepo", &digest, false).await;
        assert_eq!(resp.status(), StatusCode::OK);

        let resp = get_blob(Arc::clone(&state), "testrepo", "sha256:notfound", false).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }
}
