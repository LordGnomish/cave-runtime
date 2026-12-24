// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Somebody signs in at a provider elsewhere: `cave_auth::outside`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::extract::Form;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use cave_auth::outside::{Answer, Provider, Sent};
use serde_json::{Value, json};

use crate::{header, key, now, with};

const CLIENT: &str = "cave";
const CALLBACK: &str = "https://portal.example.com/auth/outside/callback";

/// What the token endpoint has got: the form, and `Authorization`.
type Got = Arc<Mutex<Vec<(HashMap<String, String>, Option<String>)>>>;

/// A provider at this computer. `document` changes what it says about itself,
/// `claims` the ID token, and `tokens` the answer around that.
struct Fake {
    issuer: String,
    got: Got,
}

impl Fake {
    async fn start(document: Value, claims: Value, tokens: Value) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await;
        let listener = listener.expect("a port");
        let address = listener.local_addr().expect("the address");
        let issuer = format!("http://{address}/realms/r");
        let about = json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{issuer}/auth?kc=1"),
            "token_endpoint": format!("{issuer}/token"),
            "jwks_uri": format!("{issuer}/certs"),
            "id_token_signing_alg_values_supported": ["RS256"],
            "token_endpoint_auth_methods_supported": ["client_secret_basic", "client_secret_post"],
        });
        let about = with(about, document);
        let id = with(
            json!({
                "iss": issuer, "aud": CLIENT, "sub": "user-1", "nonce": "n",
                "email": "ada@example.com", "iat": now(), "exp": now() + 300,
            }),
            claims,
        );
        let id = key(0).token(&header(Some("a")), &id);
        // Neither `scope` nor `expires_in` has to be there (RFC 6749, 5.1).
        let answer = json!({"access_token": "opaque", "token_type": "Bearer", "id_token": id});
        let answer = with(answer, tokens);
        let keys = json!({"keys": [key(0).jwk(json!({"kid": "a"}))]});
        let got = Got::default();
        let seen = got.clone();
        let token = move |headers: HeaderMap, Form(form): Form<HashMap<String, String>>| {
            let who = headers.get("authorization");
            let who = who.map(|who| who.to_str().expect("text").to_owned());
            seen.lock().expect("what it has got").push((form, who));
            let answer = answer.clone();
            async move { Json(answer) }
        };
        let path = "/realms/r";
        let app = Router::new()
            .route(
                &format!("{path}/.well-known/openid-configuration"),
                get(move || async move { Json(about) }),
            )
            .route(
                &format!("{path}/certs"),
                get(move || async move { Json(keys) }),
            )
            .route(&format!("{path}/token"), post(token));
        tokio::spawn(async move { axum::serve(listener, app).await });
        Self { issuer, got }
    }

    fn provider(&self, secret: Option<&str>) -> Provider {
        Provider::new(&self.issuer, CLIENT, secret).expect("the settings are right")
    }

    /// What comes of an answer to the callback.
    async fn redeem(&self, iss: Option<&str>) -> Result<cave_auth::people::Account, String> {
        let provider = self.provider(Some("s:e cret"));
        let answer = Answer { code: "c", iss };
        let sent = Sent {
            callback: CALLBACK,
            nonce: "n",
            verifier: "v",
        };
        let account = provider.redeem(answer, sent).await;
        account.map_err(|error| error.to_string())
    }
}

async fn plain() -> Fake {
    Fake::start(json!({}), json!({}), json!({})).await
}

#[tokio::test]
async fn an_account_is_the_issuer_and_the_subject() {
    let fake = plain().await;
    let account = fake.redeem(None).await.expect("all of it is right");
    assert_eq!(account.issuer, fake.issuer);
    assert_eq!(account.subject, "user-1");
    let got = fake.got.lock().expect("what it has got");
    let (form, who) = &got[0];
    let form = |name: &str| form.get(name).map(String::as_str);
    assert_eq!(form("grant_type"), Some("authorization_code"));
    assert_eq!(form("code"), Some("c"));
    assert_eq!(form("redirect_uri"), Some(CALLBACK));
    assert_eq!(form("code_verifier"), Some("v"));
    // RFC 6749, section 2.3.1: written as a form writes it, and at one place.
    assert_eq!(who.as_deref(), Some("Basic Y2F2ZTpzJTNBZStjcmV0"));
    assert_eq!(form("client_secret"), None);
}

#[tokio::test]
async fn the_secret_is_where_the_provider_reads_it() {
    let methods = json!({"token_endpoint_auth_methods_supported": ["client_secret_post"]});
    let fake = Fake::start(methods, json!({}), json!({})).await;
    fake.redeem(None).await.expect("all of it is right");
    let got = fake.got.lock().expect("what it has got");
    let (form, who) = &got[0];
    assert_eq!(form["client_secret"], "s:e cret");
    assert_eq!(form["client_id"], CLIENT);
    assert_eq!(*who, None);
}

#[tokio::test]
async fn the_address_has_all_that_the_answer_is_checked_with() {
    let fake = plain().await;
    let provider = fake.provider(None);
    let address = provider.address(CALLBACK, "s t", "n", "challenge").await;
    let address = address.expect("the provider says where");
    // A query that is there stays.
    assert!(
        address.starts_with(&format!("{}/auth?kc=1&", fake.issuer)),
        "{address}"
    );
    for part in [
        "client_id=cave",
        "response_type=code",
        "scope=openid",
        "state=s+t",
        "nonce=n",
        "code_challenge=challenge",
        "code_challenge_method=S256",
        "redirect_uri=https%3A%2F%2Fportal.example.com%2Fauth%2Foutside%2Fcallback",
    ] {
        assert!(
            address.split(['?', '&']).any(|one| one == part),
            "{part}: {address}"
        );
    }
}

/// OpenID Connect Core 1.0, section 3.1.3.7.
#[tokio::test]
async fn an_id_token_that_is_not_right_is_nobody() {
    for claims in [
        json!({"iss": "https://id.example.org"}),
        json!({"aud": "another"}),
        json!({"nonce": "another"}),
        json!({"nonce": null}),
        json!({"sub": ""}),
        json!({"exp": now() - 600}),
    ] {
        let fake = Fake::start(json!({}), claims.clone(), json!({})).await;
        assert!(fake.redeem(None).await.is_err(), "{claims}");
    }
    let other = key(1).token(&header(Some("a")), &json!({}));
    for tokens in [json!({"id_token": null}), json!({"id_token": other})] {
        let fake = Fake::start(json!({}), json!({}), tokens.clone()).await;
        assert!(fake.redeem(None).await.is_err(), "{tokens}");
    }
}

/// RFC 9207, section 2.4.
#[tokio::test]
async fn an_answer_is_of_the_provider_that_was_asked() {
    let fake = plain().await;
    let own = fake.issuer.clone();
    assert!(fake.redeem(Some(&own)).await.is_ok());
    let before = fake.got.lock().expect("what it has got").len();
    assert!(fake.redeem(Some("https://id.example.org")).await.is_err());
    // Nobody gets the code then.
    assert_eq!(fake.got.lock().expect("what it has got").len(), before);
    let always = json!({"authorization_response_iss_parameter_supported": true});
    let fake = Fake::start(always, json!({}), json!({})).await;
    assert!(fake.redeem(None).await.is_err());
    let own = fake.issuer.clone();
    assert!(fake.redeem(Some(&own)).await.is_ok());
}

/// OpenID Connect Discovery 1.0, section 4.3.
#[tokio::test]
async fn a_document_of_another_provider_does_not_count() {
    for document in [
        json!({"issuer": "https://id.example.org"}),
        json!({"issuer": null}),
        json!({"token_endpoint": null}),
        json!({"token_endpoint": "http://192.0.2.1/token"}),
        json!({"jwks_uri": "ftp://127.0.0.1/keys"}),
        json!({"id_token_signing_alg_values_supported": ["HS256", "none"]}),
    ] {
        let fake = Fake::start(document.clone(), json!({}), json!({})).await;
        assert!(fake.redeem(None).await.is_err(), "{document}");
    }
}

#[tokio::test]
async fn a_provider_that_says_no_is_not_quoted() {
    let refuses = Router::new().fallback(|| async { (StatusCode::BAD_REQUEST, "internal detail") });
    let issuer = crate::serve(refuses).await;
    let provider = Provider::new(&issuer, CLIENT, None).expect("the settings are right");
    let error = provider.address(CALLBACK, "s", "n", "c").await;
    let error = error.expect_err("it says no").to_string();
    assert!(!error.contains("internal detail"), "{error}");
}

/// The secret and the code stay with the endpoint that the document names.
#[tokio::test]
async fn an_endpoint_leads_nowhere_else() {
    let elsewhere = plain().await;
    let to = format!("{}/token", elsewhere.issuer);
    let leads = post(async move || axum::response::Redirect::temporary(&to));
    let endpoint = crate::serve(Router::new().route("/token", leads)).await;
    let document = json!({"token_endpoint": format!("{endpoint}/token")});
    let fake = Fake::start(document, json!({}), json!({})).await;
    assert!(fake.redeem(None).await.is_err());
    assert!(elsewhere.got.lock().expect("what it has got").is_empty());
}

/// Everybody who wants to sign in would wait for it.
#[tokio::test]
async fn a_provider_without_a_document_is_not_asked_every_time() {
    let asked = Arc::new(Mutex::new(0));
    let count = asked.clone();
    let none = Router::new().fallback(move || {
        *count.lock().expect("a number") += 1;
        async { StatusCode::NOT_FOUND }
    });
    let issuer = crate::serve(none).await;
    let provider = Provider::new(&issuer, CLIENT, None).expect("the settings are right");
    for _ in 0..3 {
        assert!(provider.address(CALLBACK, "s", "n", "c").await.is_err());
    }
    assert_eq!(*asked.lock().expect("a number"), 1);
}

/// The secret and the code go there.
#[test]
fn a_provider_has_https_or_is_at_this_computer() {
    for good in [
        "https://id.example.com",
        "https://id.example.com/realms/r",
        "http://127.0.0.1:8180/realms/r",
        "http://localhost:8180",
        "http://[::1]:8180",
    ] {
        assert!(Provider::new(good, CLIENT, None).is_ok(), "{good}");
    }
    for bad in [
        "",
        "id.example.com",
        "http://id.example.com",
        "http://localhost.example.com",
        "https://id.example.com/?a=1",
        "https://id.example.com/#a",
        "https://me:secret@id.example.com",
    ] {
        assert!(Provider::new(bad, CLIENT, None).is_err(), "{bad}");
    }
    assert!(Provider::new("https://id.example.com", "", None).is_err());
}
