// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What a route answers whose feature is not there yet.
//!
//! A request that is not carried out must not look like one that was. The path
//! stays in the router, so that who asks learns what is missing instead of
//! "not found".

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};

/// 501, and a sentence that says what is not there.
pub fn not_there(sentence: &str) -> Response {
    let body = serde_json::json!({ "error": "not implemented", "message": sentence });
    (StatusCode::NOT_IMPLEMENTED, Json(body)).into_response()
}

/// Asks a router the way a client would, and complains about every route that
/// does not say that it carries nothing out.
#[cfg(feature = "http-testing")]
pub mod testing {
    use axum::{
        Router,
        body::{Body, to_bytes},
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    /// Status and body of one request. `{}` is the body, as JSON.
    pub async fn ask(router: &Router, method: &str, path: &str) -> (StatusCode, serde_json::Value) {
        send(router, method, path, serde_json::json!({})).await
    }

    /// The same with a body.
    pub async fn send(
        router: &Router,
        method: &str,
        path: &str,
        body: serde_json::Value,
    ) -> (StatusCode, serde_json::Value) {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .expect("a request");
        let answer = router.clone().oneshot(request).await.expect("an answer");
        let status = answer.status();
        let body = to_bytes(answer.into_body(), 1 << 20).await.expect("a body");
        (status, serde_json::from_slice(&body).unwrap_or_default())
    }

    /// `routes` are lines like `POST /api/deploy/apps`.
    pub async fn all_say_not_there(router: Router, routes: &str) {
        let mut wrong = Vec::new();
        let mut asked = 0;
        for line in routes.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let (method, path) = line.split_once(' ').expect("a method and a path");
            let (status, body) = ask(&router, method, path).await;
            asked += 1;
            let sentence = [
                &body["message"],
                &body["detail"],
                &body["errors"][0]["message"],
            ]
            .into_iter()
            .find_map(|v| v.as_str())
            .unwrap_or_default();
            if status != StatusCode::NOT_IMPLEMENTED || !sentence.ends_with('.') {
                wrong.push(format!("{line}: {status} {body}"));
            }
        }
        assert!(asked > 0, "no routes given");
        assert!(
            wrong.is_empty(),
            "{} of {asked} do not say that they are not there:\n{}",
            wrong.len(),
            wrong.join("\n")
        );
    }
}

#[cfg(all(test, feature = "http-testing"))]
mod tests {
    use super::*;
    use axum::{Router, http::StatusCode, routing::post};

    #[tokio::test]
    async fn the_answer_has_the_status_and_the_sentence() {
        let router = Router::new().route(
            "/tags",
            post(|| async { not_there("Rules for tags are not kept yet.") }),
        );
        let (status, body) = testing::ask(&router, "POST", "/tags").await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
        assert_eq!(body["error"], "not implemented");
        assert_eq!(body["message"], "Rules for tags are not kept yet.");
        testing::all_say_not_there(router, "POST /tags").await;
    }

    #[tokio::test]
    #[should_panic(expected = "1 of 1 do not say")]
    async fn a_route_that_answers_success_is_found() {
        let router = Router::new().route("/tags", post(|| async { StatusCode::OK }));
        testing::all_say_not_there(router, "POST /tags").await;
    }
}
