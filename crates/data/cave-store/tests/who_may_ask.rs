// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Who may use the S3 side: somebody who signs with the key of the store (AWS
//! signature version 4, in a header or in the URL, or a URL that the store has
//! signed), somebody the server has let in, and everybody where the policy of
//! a bucket says so.

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use cave_store::s3::{ACCESS_KEY, Admitted};
use cave_store::{StoreState, router};
use chrono::{DateTime, Duration, Utc};
use ring::{digest, hmac};
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

struct Store {
    state: Arc<StoreState>,
    app: Router,
}

/// What a client sends: the path as it is written in the request, the query as
/// pairs that are not encoded yet, and headers.
#[derive(Clone)]
struct Ask {
    method: &'static str,
    path: String,
    query: Vec<(String, String)>,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

fn ask(method: &'static str, path: &str) -> Ask {
    Ask {
        method,
        path: path.into(),
        query: Vec::new(),
        headers: vec![("host".into(), "store.example.com".into())],
        body: Vec::new(),
    }
}

impl Ask {
    fn query(mut self, name: &str, value: &str) -> Self {
        self.query.push((name.into(), value.into()));
        self
    }

    fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.retain(|(known, _)| known != name);
        self.headers.push((name.into(), value.into()));
        self
    }

    fn body(mut self, body: &[u8]) -> Self {
        self.body = body.to_vec();
        self
    }

    fn encoded_query(&self) -> String {
        let mut pairs: Vec<String> = self
            .query
            .iter()
            .map(|(name, value)| format!("{}={}", encoded(name), encoded(value)))
            .collect();
        pairs.sort();
        pairs.join("&")
    }
}

fn encoded(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                char::from(byte).to_string()
            }
            byte => format!("%{byte:02X}"),
        })
        .collect()
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(digest::digest(&digest::SHA256, bytes))
}

/// A client of AWS signature version 4, written after its description and not
/// after the store.
struct Signer {
    access_key: String,
    secret: String,
    time: DateTime<Utc>,
    service: &'static str,
}

impl Signer {
    fn of(store: &Store) -> Self {
        Self {
            access_key: ACCESS_KEY.into(),
            secret: store.state.s3_secret_key.as_str().into(),
            time: Utc::now(),
            service: "s3",
        }
    }

    fn at(mut self, seconds: i64) -> Self {
        self.time += Duration::seconds(seconds);
        self
    }

    fn date(&self) -> String {
        self.time.format("%Y%m%dT%H%M%SZ").to_string()
    }

    fn scope(&self) -> String {
        let day = self.time.format("%Y%m%d");
        format!("{day}/eu-central-1/{}/aws4_request", self.service)
    }

    fn sign(&self, text: &str) -> String {
        let mut key = format!("AWS4{}", self.secret).into_bytes();
        for part in self.scope().split('/') {
            let by = hmac::Key::new(hmac::HMAC_SHA256, &key);
            key = hmac::sign(&by, part.as_bytes()).as_ref().to_vec();
        }
        let key = hmac::Key::new(hmac::HMAC_SHA256, &key);
        hex::encode(hmac::sign(&key, text.as_bytes()))
    }

    /// The signature of a request, and the names of the headers in it.
    fn signature(&self, ask: &Ask, payload: &str) -> (String, String) {
        let mut headers = ask.headers.clone();
        headers.sort();
        let names: Vec<&str> = headers.iter().map(|(name, _)| name.as_str()).collect();
        let names = names.join(";");
        let lines: String = headers
            .iter()
            .map(|(name, value)| format!("{name}:{}\n", value.trim()))
            .collect();
        let request = format!(
            "{}\n{}\n{}\n{lines}\n{names}\n{payload}",
            ask.method,
            ask.path,
            ask.encoded_query()
        );
        let text = format!(
            "AWS4-HMAC-SHA256\n{}\n{}\n{}",
            self.date(),
            self.scope(),
            sha256(request.as_bytes())
        );
        (self.sign(&text), names)
    }

    /// Signs in the header `Authorization`.
    fn header(&self, ask: Ask) -> Ask {
        let payload = sha256(&ask.body);
        self.header_with(ask, &payload)
    }

    fn header_with(&self, ask: Ask, payload: &str) -> Ask {
        let ask = ask
            .header("x-amz-date", &self.date())
            .header("x-amz-content-sha256", payload);
        let (signature, names) = self.signature(&ask, payload);
        let value = format!(
            "AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={names}, Signature={signature}",
            self.access_key,
            self.scope()
        );
        ask.header("authorization", &value)
    }

    /// Signs in the URL.
    fn url(&self, ask: Ask, expires: &str) -> Ask {
        let ask = ask
            .query("X-Amz-Algorithm", "AWS4-HMAC-SHA256")
            .query(
                "X-Amz-Credential",
                &format!("{}/{}", self.access_key, self.scope()),
            )
            .query("X-Amz-Date", &self.date())
            .query("X-Amz-Expires", expires)
            .query("X-Amz-SignedHeaders", "host");
        let (signature, _) = self.signature(&ask, "UNSIGNED-PAYLOAD");
        ask.query("X-Amz-Signature", &signature)
    }
}

impl Store {
    /// With a bucket and the object `file.txt`, whose text is `text`.
    async fn new() -> Self {
        let state = StoreState::in_memory();
        let app = router(state.clone());
        let store = Self { state, app };
        for path in ["/s3/bucket", "/s3/bucket/file.txt"] {
            let put = ask("PUT", path).body(b"text");
            assert_eq!(store.admitted(put).await.0, 200);
        }
        store
    }

    async fn send(&self, ask: &Ask, admitted: bool) -> (u16, Vec<u8>) {
        let query = ask.encoded_query();
        let separator = if query.is_empty() { "" } else { "?" };
        let mut request = Request::builder()
            .method(ask.method)
            .uri(format!("{}{separator}{query}", ask.path));
        for (name, value) in &ask.headers {
            request = request.header(name, value);
        }
        if admitted {
            request = request.extension(Admitted);
        }
        let request = request.body(Body::from(ask.body.clone())).unwrap();
        let answer = self.app.clone().oneshot(request).await.unwrap();
        let status = answer.status().as_u16();
        let body = axum::body::to_bytes(answer.into_body(), usize::MAX).await;
        (status, body.unwrap().to_vec())
    }

    /// A request that the server has let in.
    async fn admitted(&self, ask: Ask) -> (u16, Vec<u8>) {
        self.send(&ask, true).await
    }

    async fn status(&self, ask: &Ask) -> u16 {
        self.send(ask, false).await.0
    }

    async fn text(&self, path: &str) -> String {
        let (_, body) = self.admitted(ask("GET", path)).await;
        String::from_utf8_lossy(&body).into_owned()
    }

    async fn policy(&self, statements: Value) {
        let policy = json!({"Version": "2012-10-17", "Statement": statements});
        let put = ask("PUT", "/s3/bucket")
            .query("policy", "")
            .body(policy.to_string().as_bytes());
        assert_eq!(self.admitted(put).await.0, 204);
    }
}

/// One request of each kind.
fn all_kinds() -> Vec<Ask> {
    let mut kinds: Vec<Ask> = ["GET", "HEAD", "PUT", "POST", "DELETE"]
        .into_iter()
        .flat_map(|method| {
            [
                ask(method, "/s3/bucket"),
                ask(method, "/s3/bucket/file.txt"),
            ]
        })
        .collect();
    kinds.push(ask("GET", "/s3"));
    kinds.push(
        ask("POST", "/s3/presign")
            .header("content-type", "application/json")
            .body(br#"{"bucket":"bucket","key":"file.txt","method":"GET","expires_in":60}"#),
    );
    kinds.push(ask("PUT", "/s3/bucket").query("policy", ""));
    kinds.push(ask("GET", "/s3/bucket/file.txt").query("tagging", ""));
    kinds.push(ask("POST", "/s3/bucket/other.txt").query("uploads", ""));
    kinds
}

// ── Nobody ───────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_request_without_a_signature_is_refused() {
    let store = Store::new().await;
    for kind in all_kinds() {
        let what = format!("{} {}", kind.method, kind.path);
        assert_eq!(store.status(&kind).await, 403, "{what}");
        let other = kind.clone().header("authorization", "Bearer a-token");
        assert_eq!(store.status(&other).await, 403, "{what}");
        let cut = kind.header("authorization", "AWS4-HMAC-SHA256 Credential=a");
        assert_eq!(store.status(&cut).await, 400, "{what}");
    }
    assert_eq!(store.text("/s3/bucket/file.txt").await, "text");
}

// ── A signature in the header ────────────────────────────────────────────────

#[tokio::test]
async fn a_request_signed_with_the_key_of_the_store_is_taken() {
    let store = Store::new().await;
    for kind in all_kinds() {
        let signer = Signer::of(&store);
        let what = format!("{} {}", kind.method, kind.path);
        let status = store.status(&signer.header(kind)).await;
        assert_ne!(status, 403, "{what}");
    }
    let name = "/s3/bucket/a%20b%2Bc%3D%C3%A4/d";
    let put = Signer::of(&store).header(ask("PUT", name).body(b"other"));
    assert_eq!(store.status(&put).await, 200);
    assert_eq!(store.text(name).await, "other");
    let list = ask("GET", "/s3/bucket")
        .query("prefix", "a b+c=")
        .query("list-type", "2")
        .query("delimiter", "/");
    let (status, _) = store.send(&Signer::of(&store).header(list), false).await;
    assert_eq!(status, 200);
}

#[tokio::test]
async fn a_signature_is_for_one_request_of_one_client() {
    let store = Store::new().await;
    let put = || ask("PUT", "/s3/bucket/file.txt").body(b"new");
    let good = Signer::of(&store).header(put());

    let mut wrong: Vec<(&str, Ask)> = Vec::new();
    let mut change = |what, change: &dyn Fn(&mut Ask)| {
        let mut ask = good.clone();
        change(&mut ask);
        wrong.push((what, ask));
    };
    change("method", &|ask| ask.method = "DELETE");
    change("path", &|ask| ask.path = "/s3/bucket/file.tx".into());
    change("query", &|ask| {
        ask.query.push(("tagging".into(), String::new()));
    });
    change("host", &|ask| ask.headers[0].1 = "b.example.com".into());
    change("body", &|ask| ask.body = b"old".to_vec());
    change("a header of S3 that is not signed", &|ask| {
        let header = ("x-amz-copy-source".into(), "/bucket/file.txt".into());
        ask.headers.push(header);
    });
    let signer = Signer {
        secret: "of somebody else".into(),
        ..Signer::of(&store)
    };
    wrong.push(("secret", signer.header(put())));
    let signer = Signer {
        access_key: "somebody".into(),
        ..Signer::of(&store)
    };
    wrong.push(("access key", signer.header(put())));
    let signer = Signer {
        service: "ec2",
        ..Signer::of(&store)
    };
    wrong.push(("service", signer.header(put())));
    wrong.push(("old", Signer::of(&store).at(-1000).header(put())));
    wrong.push(("not yet", Signer::of(&store).at(1000).header(put())));
    for (what, ask) in wrong {
        let status = store.status(&ask).await;
        assert!(status == 403 || status == 400, "{what}: {status}");
        assert_eq!(store.text("/s3/bucket/file.txt").await, "text", "{what}");
    }
    assert_eq!(store.status(&good).await, 200);
    assert_eq!(store.text("/s3/bucket/file.txt").await, "new");
}

#[tokio::test]
async fn a_client_can_leave_the_body_out_of_the_signature_and_says_so() {
    let store = Store::new().await;
    let put = ask("PUT", "/s3/bucket/file.txt").body(b"new");
    let signer = Signer::of(&store);
    let good = signer.header_with(put.clone(), "UNSIGNED-PAYLOAD");
    assert_eq!(store.status(&good).await, 200);
    assert_eq!(store.text("/s3/bucket/file.txt").await, "new");
    for payload in ["", "SOMETHING", "STREAMING-OF-ANOTHER-KIND"] {
        let ask = signer.header_with(put.clone(), payload);
        let status = store.status(&ask).await;
        assert!(status == 400 || status == 403, "{payload}: {status}");
    }
}

// ── A body in signed pieces ──────────────────────────────────────────────────

/// A request whose body is sent in pieces, each signed after the one before.
fn in_pieces(store: &Store, pieces: &[&[u8]], trailer: Option<&str>) -> Ask {
    let signer = Signer::of(store);
    let payload = match trailer {
        Some(_) => "STREAMING-AWS4-HMAC-SHA256-PAYLOAD-TRAILER",
        None => "STREAMING-AWS4-HMAC-SHA256-PAYLOAD",
    };
    let length: usize = pieces.iter().map(|piece| piece.len()).sum();
    let mut ask = ask("PUT", "/s3/bucket/file.txt")
        .header("content-encoding", "aws-chunked")
        .header("x-amz-decoded-content-length", &length.to_string());
    if let Some(trailer) = trailer {
        let name = trailer.split(':').next().unwrap();
        ask = ask.header("x-amz-trailer", name);
    }
    let mut ask = signer.header_with(ask, payload);
    let (_, header) = ask.headers.last().unwrap();
    let mut previous = header.rsplit_once('=').unwrap().1.to_owned();
    let mut body = Vec::new();
    for piece in pieces.iter().copied().chain([&b""[..]]) {
        previous = signer.sign(&format!(
            "AWS4-HMAC-SHA256-PAYLOAD\n{}\n{}\n{previous}\n{}\n{}",
            signer.date(),
            signer.scope(),
            sha256(b""),
            sha256(piece)
        ));
        body.extend(format!("{:x};chunk-signature={previous}\r\n", piece.len()).bytes());
        if !piece.is_empty() {
            body.extend(piece);
            body.extend(b"\r\n");
        }
    }
    if let Some(trailer) = trailer {
        let signature = signer.sign(&format!(
            "AWS4-HMAC-SHA256-TRAILER\n{}\n{}\n{previous}\n{}",
            signer.date(),
            signer.scope(),
            sha256(format!("{trailer}\n").as_bytes())
        ));
        let lines = format!("{trailer}\r\nx-amz-trailer-signature:{signature}\r\n");
        body.extend(lines.bytes());
    }
    body.extend(b"\r\n");
    ask.body = body;
    ask
}

#[tokio::test]
async fn a_body_in_signed_pieces_is_put_together() {
    let trailer = "x-amz-checksum-crc32:AAAAAA==";
    for trailer in [None, Some(trailer)] {
        let store = Store::new().await;
        let good = in_pieces(&store, &[b"one ", b"two\r\n", b"three"], trailer);
        assert_eq!(store.status(&good).await, 200, "{trailer:?}");
        assert_eq!(store.text("/s3/bucket/file.txt").await, "one two\r\nthree");
    }
}

#[tokio::test]
async fn a_piece_that_is_changed_or_missing_is_noticed() {
    let store = Store::new().await;
    let trailer = "x-amz-checksum-crc32:AAAAAA==";
    let good = in_pieces(&store, &[b"one ", b"two"], Some(trailer));
    let text = String::from_utf8(good.body.clone()).unwrap();
    let second = text.find("3;chunk-signature").unwrap();
    let last = text.find("0;chunk-signature").unwrap();
    for body in [
        text.replace("two", "six"),
        text.replace("one ", "two "),
        text[..second].to_owned(),
        text[..last].to_owned(),
        format!("{}{}", &text[..second], &text[last..]),
        text.replace("AAAAAA==", "BBBBBB=="),
        text.replace(";chunk-signature=", ";other="),
        text.replacen("4;", "ffffffffffffffff;", 1),
        text.replacen("4;", "5;", 1),
        format!("{text}more"),
        String::new(),
    ] {
        let mut ask = good.clone();
        ask.body = body.clone().into_bytes();
        let status = store.status(&ask).await;
        assert!(status == 400 || status == 403, "{status}: {body}");
        assert_eq!(store.text("/s3/bucket/file.txt").await, "text");
    }
}

#[tokio::test]
async fn a_body_in_pieces_can_come_without_signatures_if_the_request_says_so() {
    let store = Store::new().await;
    let payload = "STREAMING-UNSIGNED-PAYLOAD-TRAILER";
    let ask = ask("PUT", "/s3/bucket/file.txt")
        .header("x-amz-decoded-content-length", "3")
        .header("x-amz-trailer", "x-amz-checksum-crc32")
        .body(b"3\r\nnew\r\n0\r\nx-amz-checksum-crc32:AAAAAA==\r\n\r\n");
    let ask = Signer::of(&store).header_with(ask, payload);
    assert_eq!(store.status(&ask).await, 200);
    assert_eq!(store.text("/s3/bucket/file.txt").await, "new");
}

// ── A signature in the URL ───────────────────────────────────────────────────

#[tokio::test]
async fn a_signed_url_is_good_for_its_request_and_its_time() {
    let store = Store::new().await;
    let get = || ask("GET", "/s3/bucket/file.txt");
    let good = Signer::of(&store).url(get(), "60");
    assert_eq!(store.status(&good).await, 200);
    let later = Signer::of(&store).at(-50).url(get(), "60");
    assert_eq!(store.status(&later).await, 200);
    let put = ask("PUT", "/s3/bucket/new.txt").body(b"new");
    let put = Signer::of(&store).url(put, "604800");
    assert_eq!(store.status(&put).await, 200);

    for (what, ask) in [
        ("ended", Signer::of(&store).at(-61).url(get(), "60")),
        ("not yet", Signer::of(&store).at(1000).url(get(), "60")),
        ("too long", Signer::of(&store).url(get(), "604801")),
        ("no number", Signer::of(&store).url(get(), "x")),
        ("negative", Signer::of(&store).url(get(), "-1")),
    ] {
        let status = store.status(&ask).await;
        assert!(status == 400 || status == 403, "{what}: {status}");
    }
    let mut other = good.clone();
    other.method = "DELETE";
    assert_eq!(store.status(&other).await, 403);
    let mut other = good.clone();
    other.path = "/s3/bucket/new.txt".into();
    assert_eq!(store.status(&other).await, 403);
    let other = good.clone().query("versionId", "1");
    assert_eq!(store.status(&other).await, 403);
    let other = good.clone().header("x-amz-copy-source", "/bucket/new.txt");
    assert_eq!(store.status(&other).await, 403);

    // All of the parameters, once each, and no second signature.
    for left_out in 0..good.query.len() {
        let mut ask = good.clone();
        ask.query.remove(left_out);
        assert_eq!(store.status(&ask).await, 400, "{left_out}");
        let mut ask = good.clone();
        ask.query.push(ask.query[left_out].clone());
        assert_eq!(store.status(&ask).await, 400, "{left_out}");
    }
    let both = Signer::of(&store).header(good);
    assert_eq!(store.status(&both).await, 400);
}

// ── A URL that the store has signed ──────────────────────────────────────────

/// The path and query of a URL that the store gives out.
async fn from_the_store(store: &Store, method: &str) -> Ask {
    let body = json!({
        "bucket": "bucket", "key": "file.txt", "method": method, "expires_in": 60,
    });
    let request = ask("POST", "/s3/presign")
        .header("content-type", "application/json")
        .body(body.to_string().as_bytes());
    let (status, answer) = store.admitted(request).await;
    assert_eq!(status, 200);
    let answer: Value = serde_json::from_slice(&answer).unwrap();
    let (_, query) = answer["url"].as_str().unwrap().split_once('?').unwrap();
    let mut result = ask("GET", "/s3/bucket/file.txt");
    for pair in query.split('&') {
        let (name, value) = pair.split_once('=').unwrap();
        result = result.query(name, value);
    }
    result
}

#[tokio::test]
async fn a_url_of_the_store_is_good_for_its_method_alone() {
    let store = Store::new().await;
    let methods = ["GET", "HEAD", "PUT", "DELETE"];
    for signed in methods {
        for method in methods {
            let mut ask = from_the_store(&store, signed).await;
            ask.method = method;
            let expected = match (signed == method, method) {
                (false, _) => 403,
                (true, "DELETE") => 204,
                (true, _) => 200,
            };
            assert_eq!(store.status(&ask).await, expected, "{signed} {method}");
        }
    }
}

#[tokio::test]
async fn a_url_of_the_store_has_all_its_parameters_and_no_others() {
    let store = Store::new().await;
    for method in ["GET", "HEAD", "PUT", "DELETE"] {
        let mut good = from_the_store(&store, method).await;
        good.method = method;
        for left_out in 0..good.query.len() {
            let mut ask = good.clone();
            ask.query.remove(left_out);
            assert_eq!(store.status(&ask).await, 400, "{method} {left_out}");
        }
        for (name, value) in [("versionId", "1"), ("tagging", ""), ("uploadId", "1")] {
            let other = good.clone().query(name, value);
            assert_eq!(store.status(&other).await, 400, "{method} {name}");
        }
        let copy = good.clone().header("x-amz-copy-source", "/bucket/other");
        assert_eq!(store.status(&copy).await, 400, "{method}");
        let mut other = good.clone();
        other.path = "/s3/bucket".into();
        assert_eq!(store.status(&other).await, 403, "{method}");
    }
}

#[tokio::test]
async fn the_store_signs_only_what_it_can_read_again() {
    let store = Store::new().await;
    for body in [
        json!({"bucket": "bucket", "key": "a", "method": "PATCH", "expires_in": 60}),
        json!({"bucket": "bucket", "key": "a\n1", "method": "GET", "expires_in": 60}),
        json!({"bucket": "b\na", "key": "a", "method": "GET", "expires_in": 60}),
        json!({"bucket": "bucket", "key": "a", "method": "GET", "expires_in": 0}),
        json!({"bucket": "bucket", "key": "a", "method": "GET", "expires_in": 604_801}),
        json!({"bucket": "bucket", "key": "a", "method": "GET", "expires_in": u64::MAX}),
    ] {
        let request = ask("POST", "/s3/presign")
            .header("content-type", "application/json")
            .body(body.to_string().as_bytes());
        assert_eq!(store.admitted(request).await.0, 400, "{body}");
    }
}

// ── The policy of a bucket ───────────────────────────────────────────────────

#[tokio::test]
async fn everybody_may_do_what_the_policy_of_the_bucket_allows() {
    let store = Store::new().await;
    let get = ask("GET", "/s3/bucket/file.txt");
    let head = ask("HEAD", "/s3/bucket/file.txt");
    let list = ask("GET", "/s3/bucket");
    let put = ask("PUT", "/s3/bucket/other.txt").body(b"x");
    let delete = ask("DELETE", "/s3/bucket/other.txt");
    let one = "arn:aws:s3:::bucket/file.txt";
    let all = "arn:aws:s3:::bucket/*";
    for (statements, expected) in [
        (json!([]), [403, 403, 403, 403, 403]),
        (
            json!([{"Effect": "Allow", "Principal": "*",
                    "Action": "s3:GetObject", "Resource": one}]),
            [200, 200, 403, 403, 403],
        ),
        (
            json!([{"Effect": "Allow", "Principal": {"AWS": "*"},
                    "Action": ["s3:PutObject", "s3:DeleteObject"], "Resource": all}]),
            [403, 403, 403, 200, 204],
        ),
        (
            json!([{"Effect": "Allow", "Principal": "*",
                    "Action": "s3:ListBucket", "Resource": "arn:aws:s3:::bucket"}]),
            [403, 403, 200, 403, 403],
        ),
        (
            json!([{"Effect": "Allow", "Principal": "*", "Action": "s3:*", "Resource": all},
                   {"Effect": "Deny", "Principal": "*",
                    "Action": "s3:GetObject", "Resource": one}]),
            [403, 403, 403, 200, 204],
        ),
        // For somebody, and under a condition: not for everybody.
        (
            json!([{"Effect": "Allow", "Principal": {"AWS": "arn:aws:iam::1:root"},
                    "Action": "s3:*", "Resource": all},
                   {"Effect": "Allow", "Principal": {"Service": "*"},
                    "Action": "s3:*", "Resource": all},
                   {"Effect": "Allow", "Principal": "*", "Action": "s3:*", "Resource": all,
                    "Condition": {"Bool": {"aws:SecureTransport": "true"}}}]),
            [403, 403, 403, 403, 403],
        ),
    ] {
        store.policy(statements.clone()).await;
        for (ask, expected) in [&get, &head, &list, &put, &delete].iter().zip(expected) {
            let status = store.status(ask).await;
            assert_eq!(status, expected, "{} {} {statements}", ask.method, ask.path);
        }
    }
}

#[tokio::test]
async fn the_policy_of_a_bucket_opens_no_more_than_its_objects() {
    let store = Store::new().await;
    for path in ["/s3/closed", "/s3/closed/file.txt"] {
        let put = ask("PUT", path).body(b"closed");
        assert_eq!(store.admitted(put).await.0, 200);
    }
    let everything = ["arn:aws:s3:::bucket", "arn:aws:s3:::bucket/*"];
    store
        .policy(json!([{
            "Effect": "Allow", "Principal": "*", "Action": "s3:*", "Resource": everything,
        }]))
        .await;
    assert_eq!(store.status(&ask("GET", "/s3/bucket/file.txt")).await, 200);
    let copy = ask("PUT", "/s3/bucket/copy.txt");
    for closed in [
        ask("GET", "/s3"),
        ask("GET", "/s3/closed/file.txt"),
        copy.header("x-amz-copy-source", "/closed/file.txt"),
        ask("PUT", "/s3/bucket").query("policy", "").body(b"{}"),
        ask("GET", "/s3/bucket").query("policy", ""),
        ask("DELETE", "/s3/bucket"),
        ask("POST", "/s3/bucket").query("delete", ""),
        ask("POST", "/s3/bucket/a").query("uploads", ""),
        ask("PUT", "/s3/bucket/a")
            .query("uploadId", "1")
            .query("partNumber", "1"),
    ] {
        let status = store.status(&closed).await;
        assert_eq!(
            status, 403,
            "{} {} {:?}",
            closed.method, closed.path, closed.query
        );
    }
}

#[tokio::test]
async fn a_policy_that_is_not_understood_is_refused() {
    let store = Store::new().await;
    for statement in [
        json!({"Effect": "Allow", "Principal": "*", "Action": "s3:*",
               "Resource": "arn:aws:s3:::bucket/*", "NotAction": "s3:GetObject"}),
        json!({"Effect": "allow", "Principal": "*", "Action": "s3:*", "Resource": "*"}),
        json!({"Effect": "Allow", "Action": "s3:*", "Resource": "*"}),
    ] {
        let policy = json!({"Version": "2012-10-17", "Statement": [statement]});
        let put = ask("PUT", "/s3/bucket")
            .query("policy", "")
            .body(policy.to_string().as_bytes());
        assert_eq!(store.admitted(put).await.0, 400, "{policy}");
    }
}
