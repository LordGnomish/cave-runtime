// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A data source is who its certificate says, and one that nobody can ask is
//! not called healthy.

use cave_dashboard::datasource::{check_health, execute_query};
use cave_dashboard::models::{DataSource, DataSourceType, DsQuery};
use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const ANSWER: &str = r#"{"status":"success","data":{"resultType":"matrix","result":[]}}"#;

/// A Prometheus with a certificate for `name`, and the authority that signed it.
async fn prometheus(name: &str) -> (String, String) {
    let ca_key = KeyPair::generate().unwrap();
    let mut ca = CertificateParams::new(vec![]).unwrap();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = ca.self_signed(&ca_key).unwrap();
    let key = KeyPair::generate().unwrap();
    let certificate = CertificateParams::new(vec![name.to_owned()]).unwrap();
    let certificate = certificate.signed_by(&key, &ca, &ca_key).unwrap();
    let private = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(key.serialize_der()));
    let config = rustls::ServerConfig::builder_with_provider(cave_core::tls::provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![certificate.der().clone()], private)
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(mut stream) = acceptor.accept(stream).await else {
                    return;
                };
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    match stream.read_buf(&mut request).await {
                        Ok(0) | Err(_) => return,
                        Ok(_) => {}
                    }
                }
                let length = ANSWER.len();
                let head = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close";
                let answer = format!("{head}\r\ncontent-length: {length}\r\n\r\n{ANSWER}");
                let _ = stream.write_all(answer.as_bytes()).await;
                let _ = stream.shutdown().await;
                // Until the other side has closed: a connection that is dropped
                // earlier can take the answer with it.
                let _ = stream.read_to_end(&mut request).await;
            });
        }
    });
    (url, ca.pem())
}

fn source(kind: DataSourceType, url: &str) -> DataSource {
    DataSource::new(1, 1, "one", "One", kind, url)
}

fn query() -> DsQuery {
    serde_json::from_value(serde_json::json!({
        "refId": "A", "datasource": { "uid": "one", "type": "prometheus" }, "expr": "up",
    }))
    .unwrap()
}

/// What the check says, and the error of a query.
async fn asked(source: &DataSource) -> (String, Option<String>) {
    let health = check_health(source).await;
    let answer = execute_query(source, &query(), "now-1h", "now").await;
    (health.status, answer.error)
}

#[tokio::test]
async fn a_certificate_that_nobody_vouches_for_is_refused_and_named() {
    let (url, _) = prometheus("127.0.0.1").await;
    let source = source(DataSourceType::Prometheus, &url);
    let (health, error) = asked(&source).await;
    assert_eq!(health, "error");
    let error = error.unwrap();
    assert!(error.contains("certificate"), "{error}");
    let message = check_health(&source).await.message;
    assert!(message.contains("certificate"), "{message}");
}

#[tokio::test]
async fn the_authority_of_the_data_source_vouches_for_it() {
    let (url, ca) = prometheus("127.0.0.1").await;
    let mut source = source(DataSourceType::Prometheus, &url);
    source.json_data = serde_json::json!({ "tlsCACert": ca });
    let (health, error) = asked(&source).await;
    assert_eq!((health.as_str(), error), ("ok", None));
}

#[tokio::test]
async fn a_certificate_for_another_name_is_refused() {
    let (url, ca) = prometheus("prometheus.example.com").await;
    let mut source = source(DataSourceType::Prometheus, &url);
    source.json_data = serde_json::json!({ "tlsCACert": ca });
    let (health, error) = asked(&source).await;
    assert_eq!(health, "error");
    assert!(error.is_some());
}

#[tokio::test]
async fn an_authority_that_cannot_be_read_is_said_and_not_left_out() {
    let (url, _) = prometheus("127.0.0.1").await;
    let mut source = source(DataSourceType::Prometheus, &url);
    source.json_data = serde_json::json!({ "tlsCACert": "no certificate" });
    assert!(check_health(&source).await.message.contains("tlsCACert"));
    let (_, error) = asked(&source).await;
    assert!(error.unwrap().contains("tlsCACert"));
}

/// No program speaks to a database for it, and nobody has looked.
#[tokio::test]
async fn a_data_source_that_cannot_be_asked_is_neither_healthy_nor_empty() {
    let (health, error) = asked(&source(DataSourceType::Postgres, "db.example.com:5432")).await;
    assert_eq!(health, "error");
    assert!(error.unwrap().contains("cannot be asked yet"));
}

/// Prometheus and Loki know seconds and dates, not `now-6h`, and Prometheus gives
/// at most 11,000 points of a line.
#[tokio::test]
async fn a_query_is_for_the_time_that_was_asked_for() {
    use axum::{Json, Router, extract::Query, http::StatusCode, routing::get};
    let how_long = |Query(asked): Query<HashMap<String, String>>| async move {
        let number = |name: &str| {
            asked[name]
                .parse::<i64>()
                .map_err(|_| StatusCode::BAD_REQUEST)
        };
        let seconds = number("end")? - number("start")?;
        if asked.contains_key("step") && seconds / number("step")? > 11_000 {
            return Err(StatusCode::BAD_REQUEST);
        }
        let line = serde_json::json!({ "metric": { "__name__": "up" }, "stream": {},
            "values": [[seconds, "1"]] });
        Ok(Json(
            serde_json::json!({ "status": "success", "data": { "result": [line] } }),
        ))
    };
    let server = Router::new()
        .route("/api/v1/query_range", get(how_long))
        .route("/loki/api/v1/query_range", get(how_long));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, server).await });

    let loki = source(DataSourceType::Loki, &url);
    let prometheus = source(DataSourceType::Prometheus, &url);
    for (from, to, seconds) in [
        ("now-6h", "now", 6 * 3600_i64),
        ("now-90d", "now-1d", 89 * 86_400),
        ("1767225600000", "1767229200000", 3600),
        ("2026-01-01T00:00:00Z", "2026-01-01T00:05:00+00:00", 300),
    ] {
        assert_eq!(execute_query(&loki, &query(), from, to).await.error, None);
        let answer = execute_query(&prometheus, &query(), from, to).await;
        assert_eq!(answer.error, None, "{from} {to}");
        assert_eq!(answer.frames[0].data.values[0][0], seconds * 1000);
    }
    for unread in ["now/d", "now-", "now-6", "now-é", "yesterday", ""] {
        let answer = execute_query(&prometheus, &query(), unread, "now").await;
        assert_eq!((answer.status, answer.frames.len()), (400, 0), "{unread}");
        assert!(answer.error.unwrap().contains(&format!("{unread:?}")));
    }
}

/// Two questions to one data source for the same time are two questions.
#[tokio::test]
async fn an_answer_is_kept_for_its_own_query_only() {
    use axum::{Router, extract::RawQuery, routing::get};
    let prometheus = Router::new().route(
        "/api/v1/query_range",
        get(|RawQuery(query): RawQuery| async move {
            let name = if query.unwrap().contains("second") {
                "second"
            } else {
                "first"
            };
            axum::Json(
                serde_json::json!({ "status": "success", "data": { "resultType": "matrix",
                "result": [{ "metric": { "__name__": name }, "values": [[1, "1"]] }] } }),
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, prometheus).await });

    let router = cave_dashboard::router(Arc::new(cave_dashboard::DashboardState::default()));
    use cave_core::not_there::testing::send;
    let source = serde_json::json!({
        "name": "One", "type": "prometheus", "url": url, "access": "proxy", "uid": "one",
    });
    let (status, made) = send(&router, "POST", "/api/datasources", source).await;
    assert!(status.is_success(), "{made}");
    for name in ["first", "second", "first"] {
        let asked = serde_json::json!({ "from": "now-1h", "to": "now", "queries": [{
            "refId": "A", "datasource": { "uid": "one", "type": "prometheus" },
            "expr": name, "queryCachingTTL": 60_000,
        }] });
        let (_, answer) = send(&router, "POST", "/api/ds/query", asked).await;
        let got = &answer["results"]["A"]["frames"][0]["schema"]["name"];
        assert_eq!(got, name, "{answer}");
    }
}
