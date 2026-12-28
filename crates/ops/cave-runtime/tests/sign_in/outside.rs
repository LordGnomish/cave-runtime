// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! People sign in with an account at a provider elsewhere.

use crate::*;
use axum::extract::Form;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use cave_auth::oauth_endpoints::id_token::IdTokens;
use cave_auth::signing_key::in_folder;
use ring::digest::{SHA256, digest};
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

const PAGE: &str = "/account/password";

/// What somebody who is at the provider has asked for, by the code they get.
type Codes = Arc<Mutex<HashMap<String, HashMap<String, String>>>>;

/// A provider at this computer.
struct Provider {
    issuer: String,
    codes: Codes,
}

impl Provider {
    fn start() -> Self {
        let codes = Codes::default();
        let known = codes.clone();
        let (say, hear) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            runtime.block_on(async {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let issuer = format!("http://{}", listener.local_addr().unwrap());
                say.send(issuer.clone()).unwrap();
                axum::serve(listener, endpoints(&issuer, known))
                    .await
                    .unwrap();
            });
        });
        let issuer = hear.recv().unwrap();
        Self { issuer, codes }
    }

    /// Somebody signs in as `subject` at `address`, where the server has sent
    /// them, and comes back with this.
    fn sign_in(&self, address: &str, subject: &str) -> String {
        let (at, query) = address.split_once('?').unwrap();
        assert_eq!(at, format!("{}/auth", self.issuer));
        let mut asked: HashMap<_, _> = form_urlencoded::parse(query.as_bytes())
            .into_owned()
            .collect();
        assert_eq!(asked["client_id"], "cave");
        let back = asked["redirect_uri"].clone();
        let (_, back) = back.split_once("://").unwrap();
        let back = back[back.find('/').unwrap()..].to_owned();
        let state = asked["state"].clone();
        asked.insert("subject".into(), subject.into());
        let mut codes = self.codes.lock().unwrap();
        let code = format!("code-{}", codes.len());
        codes.insert(code.clone(), asked);
        let iss = form(&[("iss", &self.issuer)]);
        format!("{back}?code={code}&state={state}&{iss}")
    }
}

fn endpoints(issuer: &str, codes: Codes) -> Router {
    let folder = TempDir::new().unwrap();
    let keys = Arc::new(IdTokens::new(&in_folder(folder.path()).unwrap().0));
    let set = keys.keys();
    let document = json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{issuer}/auth"),
        "token_endpoint": format!("{issuer}/token"),
        "jwks_uri": format!("{issuer}/certs"),
        "id_token_signing_alg_values_supported": ["EdDSA"],
        "authorization_response_iss_parameter_supported": true,
    });
    let issuer = issuer.to_owned();
    let token = move |Form(form): Form<HashMap<String, String>>| {
        let asked = codes.lock().unwrap()[&form["code"]].clone();
        let challenge = digest(&SHA256, form["code_verifier"].as_bytes());
        assert_eq!(URL_SAFE_NO_PAD.encode(challenge), asked["code_challenge"]);
        assert_eq!(form["redirect_uri"], asked["redirect_uri"]);
        let now = chrono::Utc::now().timestamp();
        let id_token = keys.sign(&json!({
            "iss": issuer, "aud": "cave", "sub": asked["subject"], "nonce": asked["nonce"],
            "iat": now, "exp": now + 60, "email": "admin@example.com",
            "preferred_username": "admin",
        }));
        let answer = json!({"access_token": "x", "token_type": "Bearer", "id_token": id_token});
        async move { Json(answer) }
    };
    Router::new()
        .route(
            "/.well-known/openid-configuration",
            get(move || async move { Json(document) }),
        )
        .route("/certs", get(move || async move { Json(set) }))
        .route("/token", post(token))
}

/// A server with the provider, whose administrator has signed in once.
fn started(provider: &Provider) -> (TempDir, Server) {
    let home = TempDir::new().unwrap();
    let mut command = program(home.path());
    command
        .env("CAVE_OIDC_ISSUER", &provider.issuer)
        .env("CAVE_OIDC_CLIENT_ID", "cave")
        .env("CAVE_OIDC_CLIENT_SECRET", "what only both know")
        .env("CAVE_OIDC_NAME", "Example <ID>");
    let server = Server::start(command);
    first_sign_in(&home, &server);
    (home, server)
}

/// Where the page of the sign-in leads to, to the provider.
fn to_the_provider(browser: &mut Browser, page: &str) -> String {
    let form = browser.sign_in_form(page);
    let (status, html) = browser.get(&form.address);
    assert_eq!(status, 200);
    let link = html
        .split_once(r#"href="/auth/outside?"#)
        .expect("a link")
        .1;
    let link = link.split_once('"').unwrap().0;
    let (status, answer) = browser.get(&format!("/auth/outside?{link}"));
    assert_eq!(status, 302, "{answer}");
    header(&answer, "location").unwrap().to_owned()
}

/// Somebody who is signed in gives themselves the account `subject`.
fn link(browser: &mut Browser, provider: &Provider, subject: &str) -> (u16, String) {
    let headers = browser.headers();
    let (status, page) = browser
        .server
        .ask("POST", "/account/provider/link", &headers, "");
    assert_eq!(status, 200, "{page}");
    browser.keep(&page);
    // Not a redirect: the policy of the page would end it.
    let to = page.split_once(r#"content="0;url="#).expect("a refresh").1;
    let to = to.split_once('"').unwrap().0.replace("&amp;", "&");
    browser.get(&provider.sign_in(&to, subject))
}

#[test]
fn an_account_that_a_person_has_linked_signs_them_in() {
    let provider = Provider::start();
    let (_home, server) = started(&provider);
    // It has the name and the mail address of somebody here, and is nobody.
    let mut browser = Browser::new(&server);
    let to = to_the_provider(&mut browser, "/admin/people?a=1");
    let (status, page) = browser.get(&provider.sign_in(&to, "1"));
    assert_eq!(status, 403, "{page}");
    assert!(
        page.contains(PAGE) && page.contains("Example &lt;ID&gt;"),
        "{page}"
    );
    assert!(!browser.cookies.contains_key("__Host-cave_session"));

    browser.sign_in(PAGE, "admin", OF_THE_ADMINISTRATOR);
    let (status, answer) = link(&mut browser, &provider, "1");
    assert_eq!((status, location(&answer)), (302, PAGE));
    let (_, page) = browser.get(PAGE);
    assert!(page.contains("/account/provider/unlink"), "{page}");

    let mut other = Browser::new(&server);
    let to = to_the_provider(&mut other, "/admin/people?a=1");
    let back = provider.sign_in(&to, "1");
    // The browser that has begun, and once.
    assert_eq!(Browser::new(&server).get(&back).0, 400);
    let (status, answer) = other.get(&back);
    assert_eq!(status, 302, "{answer}");
    assert_eq!(location(&answer), "/admin/people?a=1");
    assert_eq!(status_of(&other, "/admin/people"), 200);
    assert_eq!(other.get(&back).0, 400);
    // Somebody else at the provider is somebody else.
    let mut third = Browser::new(&server);
    let to = to_the_provider(&mut third, "/");
    assert_eq!(third.get(&provider.sign_in(&to, "2")).0, 403);

    // Without the account the sessions end, and it opens nothing any more.
    let headers = other.headers();
    let (status, answer) = server.ask("POST", "/account/provider/unlink", &headers, "");
    assert_eq!((status, location(&answer)), (303, "/auth/login"));
    assert_eq!(status_of(&other, "/admin/people"), 401);
    let mut late = Browser::new(&server);
    let to = to_the_provider(&mut late, "/");
    assert_eq!(late.get(&provider.sign_in(&to, "1")).0, 403);
}

fn status_of(browser: &Browser, path: &str) -> u16 {
    status(browser.server, path, &browser.headers())
}

#[test]
fn an_account_is_of_one_person_and_the_administrator_sees_it() {
    let provider = Provider::start();
    let (_home, server) = started(&provider);
    let who = sign_in(&server, "admin", OF_THE_ADMINISTRATOR);
    let mut browsers = ["ada", "bob"].map(|name| {
        add(&server, &who, name, "viewer");
        let mut browser = Browser::new(&server);
        browser.sign_in(PAGE, name, PASSWORD);
        browser
    });
    assert_eq!(link(&mut browsers[0], &provider, "1").0, 302);
    let (status, page) = link(&mut browsers[1], &provider, "1");
    assert_eq!(status, 409, "{page}");
    let (_, page) = server.ask("GET", "/admin/people", &who, "");
    let unlink = r#"action="/admin/people/ada/unlink""#;
    assert!(page.contains(unlink), "{page}");
    assert!(!page.contains("/admin/people/bob/unlink"), "{page}");
    let headers = format!("{who}{FORM}");
    let (status, _) = server.ask("POST", "/admin/people/ada/unlink", &headers, "");
    assert_eq!(status, 303);
    assert_eq!(status_of(&browsers[0], TO_READ), 401);
    assert_eq!(status_of(&browsers[1], TO_READ), 200);

    // Whoever is signed out before they are back gets nothing.
    let headers = browsers[1].headers();
    let (_, page) = server.ask("POST", "/account/provider/link", &headers, "");
    browsers[1].keep(&page);
    let to = page.split_once(r#"content="0;url="#).unwrap().1;
    let to = to.split_once('"').unwrap().0.replace("&amp;", "&");
    server.ask("POST", "/auth/logout", &headers, "");
    assert_eq!(browsers[1].get(&provider.sign_in(&to, "3")).0, 400);
}

#[test]
fn a_provider_that_says_no_is_not_a_page_without_words() {
    let provider = Provider::start();
    let (_home, server) = started(&provider);
    let mut browser = Browser::new(&server);
    let to = to_the_provider(&mut browser, "/");
    let state = to
        .split("&state=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap();
    let no = format!(
        "/auth/outside/callback?error=access_denied&error_description=%3Cb%3E&state={state}"
    );
    let (status, page) = browser.get(&no);
    assert_eq!(status, 400, "{page}");
    assert!(
        page.contains("/auth/login") && !page.contains("<b>"),
        "{page}"
    );
}

#[test]
fn without_a_provider_there_is_no_link_to_one() {
    let (_home, server, password) = first_start();
    let mut browser = Browser::new(&server);
    let form = browser.sign_in_form("/");
    let (_, page) = browser.get(&form.address);
    assert!(!page.contains("/auth/outside"), "{page}");
    assert_eq!(browser.get("/auth/outside").0, 404);
    browser.sign_in("/", "admin", &password);
    assert!(!browser.get(PAGE).1.contains("/account/provider"));
    let headers = browser.headers();
    let (status, _) = server.ask("POST", "/account/provider/link", &headers, "");
    assert_eq!(status, 404);
}

/// A setting that is wrong ends the start.
#[test]
fn a_provider_has_an_address_and_a_name_for_the_server() {
    for (issuer, client) in [
        ("http://id.example.com", "cave"),
        ("https://id.example.com", ""),
    ] {
        let home = TempDir::new().unwrap();
        let mut command = program(home.path());
        command
            .env("CAVE_OIDC_ISSUER", issuer)
            .env("CAVE_OIDC_CLIENT_ID", client);
        let output = command.output().unwrap();
        assert!(!output.status.success());
        let said = String::from_utf8_lossy(&output.stderr).into_owned()
            + &String::from_utf8_lossy(&output.stdout);
        assert!(said.contains("CAVE_OIDC"), "{said}");
    }
}
