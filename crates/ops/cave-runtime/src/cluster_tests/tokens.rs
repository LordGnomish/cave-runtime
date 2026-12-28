// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The token for new nodes.

use super::{Running, code, new_cluster, send};
use crate::cluster_runtime::JoinTokens;
use rcgen::{CertificateParams, KeyPair};
use reqwest::Method;
use serde_json::{Value, json};
use std::fs;
use tempfile::TempDir;

const ROUTES: [&str; 2] = [
    "/api/v1/bootstrap/join",
    "/api/v1/certificatesigningrequests",
];

/// A request for either of the two routes, which is right but for the token.
fn request(token: &str) -> Value {
    let request = CertificateParams::default();
    let request =
        request.serialize_request(&KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap());
    json!({
        "token": token, "node_name": "worker-1", "csr_pem": request.unwrap().pem().unwrap(),
        "usage": "kubelet-client",
    })
}

/// An answer as a client can see it, but for the time.
async fn all_of_it(cluster: &Running, path: &str, body: &Value) -> (u16, Vec<String>, String) {
    let request = cluster.client(None).post(cluster.api(path)).json(body);
    let answer = request.send().await.unwrap();
    let headers = answer.headers().iter();
    let headers = headers.filter(|(name, _)| *name != "date");
    let headers = headers.map(|(name, value)| format!("{name}: {value:?}"));
    let headers = headers.collect();
    (
        answer.status().as_u16(),
        headers,
        answer.text().await.unwrap(),
    )
}

/// It does not matter how much of it is right, how long it is, or what else is
/// wrong with the request.
#[tokio::test]
async fn every_wrong_token_is_answered_the_same_way() {
    let cluster = Running::new().await;
    let right = cluster.runtime.bootstrap_tokens[0].clone();
    let one_off = |i: usize| {
        let mut token = right.clone().into_bytes();
        token[i] = if token[i] == b'0' { b'1' } else { b'0' };
        String::from_utf8(token).unwrap()
    };
    let wrong = [
        String::new(),
        "x".into(),
        " ".into(),
        one_off(0),
        one_off(right.len() - 1),
        right[1..].into(),
        right[..right.len() - 1].into(),
        format!("{right}0"),
        format!("{right} "),
        format!("{right}\n"),
        format!("{right}\0"),
        right.to_uppercase() + "A",
        "0".repeat(right.len()),
        "0".repeat(10_000),
        "ü".repeat(16),
    ];
    for path in ROUTES {
        let expected = all_of_it(&cluster, path, &request("wrong")).await;
        assert_eq!(expected.0, 401, "{path}");
        for token in &wrong {
            let body = request(token);
            assert_eq!(
                all_of_it(&cluster, path, &body).await,
                expected,
                "{token:?}"
            );
            // The token is looked at before anything else.
            let mut body = body;
            body["node_name"] = "Not A Name".into();
            body["usage"] = "something else".into();
            body["csr_pem"] = "".into();
            assert_eq!(
                all_of_it(&cluster, path, &body).await,
                expected,
                "{token:?}"
            );
        }
        let nobody = cluster.client(None);
        let taken = send(&nobody, Method::POST, &cluster.api(path), &request(&right)).await;
        assert_eq!(code(taken), 200, "{path}");
    }
}

#[test]
fn a_token_is_recognized_among_several() {
    let [one, two, three] = ["1", "2", "3"].map(|digit| digit.repeat(16));
    let tokens = JoinTokens::new([one.clone(), two.clone()]);
    assert!(tokens.have(&one) && tokens.have(&two));
    assert!(!tokens.have(&three) && !tokens.have("") && !tokens.have(&one[1..]));
    let none = JoinTokens::new([]);
    assert!(!none.have("") && !none.have(&one));
    // One that somebody could guess is none.
    let short = JoinTokens::new([String::new(), "0".repeat(15)]);
    assert!(!short.have("") && !short.have(&"0".repeat(15)));
}

/// The cluster runs without the file, or with one that has no good token in it.
/// No node can join it then.
#[tokio::test]
async fn without_a_token_in_the_file_no_node_can_join() {
    let empty = r#"{"tokens": [{"token": "", "created_at": "2026-01-01T00:00:00Z"}]}"#;
    for text in [None, Some(""), Some(empty)] {
        let folder = TempDir::new().unwrap();
        new_cluster(folder.path());
        let file = folder.path().join("bootstrap-tokens.json");
        match text {
            Some(text) => fs::write(file, text).unwrap(),
            None => fs::remove_file(file).unwrap(),
        }
        let cluster = Running::on(folder).await;
        for path in ROUTES {
            let (status, ..) = all_of_it(&cluster, path, &request("")).await;
            assert_eq!(status, 401, "{path} {text:?}");
        }
    }
}
