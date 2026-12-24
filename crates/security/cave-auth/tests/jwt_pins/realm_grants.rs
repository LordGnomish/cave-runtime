// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Who gets a token of `keycloak::token_endpoint`: RFC 6749 sections 2.3,
//! 4.3, 4.4 and 6.

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use cave_auth::keycloak::client::ClientStore;
use cave_auth::keycloak::realm::RealmStore;
use cave_auth::keycloak::token_endpoint::{self, KeycloakTokenService};
use cave_auth::keycloak::user::UserStore;
use serde_json::{Value, json};

struct Realm {
    service: KeycloakTokenService,
    realms: RealmStore,
    clients: ClientStore,
    users: UserStore,
}

fn from<T: serde::de::DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).expect("a request")
}

const PASSWORD: &str = "grant_type=password&username=alice&password=pw";
const CREDENTIALS: &str = "grant_type=client_credentials";
const APP: &str = "&client_id=app&client_secret=app-pw";
const OTHER: &str = "&client_id=other&client_secret=other-pw";

impl Realm {
    async fn new() -> Self {
        crate::environment();
        let (realms, users, clients) = (RealmStore::new(), UserStore::new(), ClientStore::new());
        realms
            .create(from(json!({"id": "r"})))
            .await
            .expect("a realm");
        let alice = json!({"username": "alice", "password": "pw"});
        users.create("r", from(alice)).await.expect("a user");
        for client in [
            json!({"client_id": "app", "secret": "app-pw"}),
            json!({"client_id": "other", "secret": "other-pw"}),
            json!({"client_id": "no-secret"}),
            json!({"client_id": "empty-secret", "secret": ""}),
            json!({"client_id": "public", "public_client": true}),
        ] {
            clients.create("r", from(client)).await.expect("a client");
        }
        Self {
            service: KeycloakTokenService::new(realms.clone(), users.clone(), clients.clone()),
            realms,
            clients,
            users,
        }
    }

    async fn post(&self, path: &str, form: &str, basic: Option<&str>) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method("POST")
            .uri(format!("/realms/r/protocol/openid-connect/{path}"))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        if let Some(basic) = basic {
            let value = format!("Basic {}", STANDARD.encode(basic));
            request = request.header(header::AUTHORIZATION, value);
        }
        let request = request
            .body(Body::from(form.to_owned()))
            .expect("a request");
        crate::send(token_endpoint::router(self.service.clone()), request).await
    }

    async fn token(&self, form: &str) -> (StatusCode, Value) {
        self.post("token", form, None).await
    }

    async fn sign_in(&self) -> Value {
        let (status, body) = self.token(&format!("{PASSWORD}{APP}")).await;
        assert_eq!(status, StatusCode::OK);
        body
    }

    async fn refresh(&self, token: &Value, client: &str) -> StatusCode {
        let token = token.as_str().expect("a token");
        let form = format!("grant_type=refresh_token&refresh_token={token}{client}");
        self.token(&form).await.0
    }

    /// Whether `token` is active, asked by the client `app`, and what the
    /// endpoint for its user answers.
    async fn is_active(&self, token: &Value) -> bool {
        let token = token.as_str().expect("a token");
        let form = format!("token={token}{APP}");
        let (status, body) = self.post("token/introspect", &form, None).await;
        assert_eq!(status, StatusCode::OK);
        let active = body["active"].as_bool().expect("a yes or no");
        let userinfo = "/realms/r/protocol/openid-connect/userinfo";
        let app = token_endpoint::router(self.service.clone());
        let (status, _) = crate::send(app, crate::bearer(userinfo, token)).await;
        assert_eq!(status == StatusCode::OK, active);
        active
    }

    /// Ends a session as its client, with what `form` says.
    async fn log_out(&self, form: &str) {
        let (status, _) = self.post("logout", &format!("{form}{APP}"), None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }

    async fn renewed(&self, tokens: &Value) -> Value {
        let refresh = tokens["refresh_token"].as_str().expect("a token");
        let form = format!("grant_type=refresh_token&refresh_token={refresh}{APP}");
        let (status, tokens) = self.token(&form).await;
        assert_eq!(status, StatusCode::OK);
        tokens
    }

    async fn disable_client(&self, id: &str) {
        let client = self.clients.get_by_client_id("r", id).await;
        let id = client.expect("a client").id;
        let update = from(json!({"enabled": false}));
        self.clients.update("r", id, update).await.expect("updated");
    }

    async fn disable_alice(&self) {
        let alice = self.users.get_by_username("r", "alice").await;
        let id = alice.expect("a user").id;
        let update = from(json!({"enabled": false}));
        self.users.update("r", id, update).await.expect("updated");
    }
}

#[tokio::test]
async fn a_client_authenticates_for_a_token() {
    let realm = Realm::new().await;
    for grant in [PASSWORD, CREDENTIALS] {
        let send = |client: &'static str| {
            let realm = &realm;
            async move { realm.token(&format!("{grant}{client}")).await.0 }
        };
        assert_eq!(send(APP).await, StatusCode::OK);
        for client in [
            "",
            "&client_id=nobody&client_secret=app-pw",
            "&client_id=app",
            "&client_id=app&client_secret=",
            "&client_id=app&client_secret=other-pw",
            "&client_id=no-secret",
            "&client_id=no-secret&client_secret=",
            "&client_id=empty-secret&client_secret=",
        ] {
            assert_eq!(
                send(client).await,
                StatusCode::UNAUTHORIZED,
                "{grant}{client}"
            );
        }
        let basic = realm.post("token", grant, Some("app:app-pw")).await;
        assert_eq!(basic.0, StatusCode::OK);
        let basic = realm.post("token", grant, Some("app:wrong")).await;
        assert_eq!(basic.0, StatusCode::UNAUTHORIZED);
        assert_eq!(basic.1["error"], "invalid_client");
    }
    // A public client has nothing to authenticate with. It may ask for a
    // token of a user, not for one of its own (section 4.4).
    let public = "&client_id=public";
    let (status, _) = realm.token(&format!("{PASSWORD}{public}")).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = realm.token(&format!("{CREDENTIALS}{public}")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn what_is_disabled_gets_no_token() {
    let realm = Realm::new().await;
    let tokens = realm.sign_in().await;
    realm.disable_alice().await;
    let (status, _) = realm.token(&format!("{PASSWORD}{APP}")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let status = realm.refresh(&tokens["refresh_token"], APP).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let realm = Realm::new().await;
    let tokens = realm.sign_in().await;
    realm.disable_client("app").await;
    for grant in [PASSWORD, CREDENTIALS] {
        let (status, _) = realm.token(&format!("{grant}{APP}")).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{grant}");
    }
    let status = realm.refresh(&tokens["refresh_token"], APP).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_refresh_token_is_for_its_client() {
    // Section 6.
    let realm = Realm::new().await;
    let refresh = &realm.sign_in().await["refresh_token"];
    let without = realm.refresh(refresh, "").await;
    assert_eq!(without, StatusCode::UNAUTHORIZED);
    let other = realm.refresh(refresh, OTHER).await;
    assert_eq!(other, StatusCode::BAD_REQUEST);
    // The right client still has it, once.
    assert_eq!(realm.refresh(refresh, APP).await, StatusCode::OK);
    assert_eq!(realm.refresh(refresh, APP).await, StatusCode::BAD_REQUEST);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refresh_token_is_used_once() {
    let realm = std::sync::Arc::new(Realm::new().await);
    for _ in 0..100 {
        let refresh = realm.sign_in().await["refresh_token"].clone();
        let start = std::sync::Arc::new(tokio::sync::Barrier::new(4));
        let running: Vec<_> = (0..4)
            .map(|_| {
                let (realm, refresh, start) = (realm.clone(), refresh.clone(), start.clone());
                tokio::spawn(async move {
                    start.wait().await;
                    realm.refresh(&refresh, APP).await
                })
            })
            .collect();
        let mut good = 0;
        for request in running {
            good += usize::from(request.await.expect("an answer") == StatusCode::OK);
        }
        assert_eq!(good, 1);
    }
}

#[tokio::test]
async fn a_token_of_another_kind_is_no_refresh_token() {
    let realm = Realm::new().await;
    let tokens = realm.sign_in().await;
    let session = &tokens["session_state"];
    let claims = |typ: &str| {
        json!({
            "sub": "s", "iss": "http://localhost:8080/realms/r", "exp": crate::FAR_FUTURE,
            "iat": 0, "typ": typ, "session_state": session, "scope": "openid",
        })
    };
    for typ in ["ID", "Bearer", "Offline", ""] {
        let token = json!(crate::fixtures::realm_token(&claims(typ).to_string()));
        assert_eq!(
            realm.refresh(&token, APP).await,
            StatusCode::BAD_REQUEST,
            "{typ}"
        );
    }
    // The session of the token goes on.
    let status = realm.refresh(&tokens["refresh_token"], APP).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn a_client_ends_its_own_sessions() {
    let realm = Realm::new().await;
    let tokens = realm.sign_in().await;
    let refresh = &tokens["refresh_token"];
    let by_session = format!(
        "session_state={}",
        tokens["session_state"].as_str().expect("text")
    );
    let by_token = format!("refresh_token={}", refresh.as_str().expect("text"));
    for form in [&by_session, &by_token] {
        let logout = |client: &'static str| {
            let (realm, form) = (&realm, format!("{form}{client}"));
            async move { realm.post("logout", &form, None).await.0 }
        };
        assert_eq!(logout("").await, StatusCode::UNAUTHORIZED);
        let wrong = "&client_id=app&client_secret=wrong";
        assert_eq!(logout(wrong).await, StatusCode::UNAUTHORIZED);
        // Another client learns nothing and ends nothing.
        assert_eq!(logout(OTHER).await, StatusCode::NO_CONTENT);
    }
    let renewed = format!(
        "grant_type=refresh_token&refresh_token={}{APP}",
        refresh.as_str().expect("text")
    );
    let (status, tokens) = realm.token(&renewed).await;
    assert_eq!(status, StatusCode::OK);

    // Either of the two names the session.
    let refresh = &tokens["refresh_token"];
    let form = format!("refresh_token={}{APP}", refresh.as_str().expect("text"));
    assert_eq!(
        realm.post("logout", &form, None).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(realm.refresh(refresh, APP).await, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_client_authenticates_to_ask_about_a_token() {
    // RFC 7662 section 2.1.
    let realm = Realm::new().await;
    let token = realm.sign_in().await["access_token"].clone();
    let token = token.as_str().expect("a token");
    let ask = |client: &'static str| {
        let (realm, form) = (&realm, format!("token={token}{client}"));
        async move { realm.post("token/introspect", &form, None).await }
    };
    assert_eq!(ask(APP).await.1["active"], true);
    assert_eq!(ask(OTHER).await.1["active"], true);
    for client in [
        "",
        "&client_id=app",
        "&client_id=app&client_secret=wrong",
        // It has nothing to authenticate with.
        "&client_id=public",
    ] {
        let (status, body) = ask(client).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{client}");
        assert_eq!(body.get("active"), None, "{client}");
    }
}

#[tokio::test]
async fn a_token_ends_with_its_session() {
    let realm = Realm::new().await;
    let first = realm.sign_in().await;
    let another = realm.sign_in().await;
    let refresh = first["refresh_token"].as_str().expect("a token");
    let form = format!("grant_type=refresh_token&refresh_token={refresh}{APP}");
    let (_, second) = realm.token(&form).await;
    // A new token does not end the one before.
    for tokens in [&first, &second, &another] {
        assert!(realm.is_active(&tokens["access_token"]).await);
    }
    let refresh = second["refresh_token"].as_str().expect("a token");
    let form = format!("refresh_token={refresh}{APP}");
    realm.post("logout", &form, None).await;
    // All tokens of the session end, and no other ones.
    assert!(!realm.is_active(&first["access_token"]).await);
    assert!(!realm.is_active(&second["access_token"]).await);
    assert!(realm.is_active(&another["access_token"]).await);
}

#[tokio::test]
async fn a_token_ends_with_its_user_and_its_client() {
    let realm = Realm::new().await;
    let token = realm.sign_in().await["access_token"].clone();
    realm.disable_alice().await;
    assert!(!realm.is_active(&token).await);

    let realm = Realm::new().await;
    let form = format!("{PASSWORD}{OTHER}");
    let of_user = realm.token(&form).await.1["access_token"].clone();
    let form = format!("{CREDENTIALS}{OTHER}");
    let of_client = realm.token(&form).await.1["access_token"].clone();
    assert!(realm.is_active(&of_user).await);
    assert!(realm.is_active(&of_client).await);
    realm.disable_client("other").await;
    assert!(!realm.is_active(&of_user).await);
    assert!(!realm.is_active(&of_client).await);
}

#[tokio::test]
async fn a_token_needs_its_realm_and_its_user() {
    let realm = Realm::new().await;
    let of_user = realm.sign_in().await["access_token"].clone();
    let form = format!("{CREDENTIALS}{APP}");
    let of_client = realm.token(&form).await.1["access_token"].clone();
    let alice = realm.users.get_by_username("r", "alice").await;
    assert!(realm.is_active(&of_user).await);
    assert!(realm.users.delete("r", alice.expect("alice").id).await);
    assert!(!realm.is_active(&of_user).await);
    assert!(realm.is_active(&of_client).await);
    let update = from(json!({"enabled": false}));
    realm.realms.update("r", update).await.expect("updated");
    assert!(!realm.is_active(&of_client).await);
}

#[tokio::test]
async fn a_logout_ends_the_session_by_any_of_its_names() {
    for by_token in [true, false] {
        let realm = Realm::new().await;
        let first = realm.sign_in().await;
        let second = realm.renewed(&first).await;
        let third = realm.renewed(&second).await;
        let form = match by_token {
            true => format!(
                "refresh_token={}",
                first["refresh_token"].as_str().expect("text")
            ),
            false => format!(
                "session_state={}",
                first["session_state"].as_str().expect("text")
            ),
        };
        realm.log_out(&form).await;
        for tokens in [&first, &second, &third] {
            assert!(!realm.is_active(&tokens["access_token"]).await);
        }
        let status = realm.refresh(&third["refresh_token"], APP).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
async fn a_refresh_token_that_comes_again_ends_the_session() {
    // RFC 9700 section 4.14.2.
    let realm = Realm::new().await;
    let first = realm.sign_in().await;
    let second = realm.renewed(&first).await;
    // Another client ends nothing with it.
    let status = realm.refresh(&first["refresh_token"], OTHER).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(realm.is_active(&second["access_token"]).await);
    let status = realm.refresh(&first["refresh_token"], APP).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(!realm.is_active(&second["access_token"]).await);
    let status = realm.refresh(&second["refresh_token"], APP).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn another_password_ends_the_sessions_of_before() {
    let realm = Realm::new().await;
    let before = realm.sign_in().await;
    let form = format!("{CREDENTIALS}{APP}");
    let of_client = realm.token(&form).await.1["access_token"].clone();
    let alice = realm.users.get_by_username("r", "alice").await;
    let alice = alice.expect("alice").id;
    realm
        .users
        .set_password("r", alice, "pw")
        .await
        .expect("set");
    assert!(!realm.is_active(&before["access_token"]).await);
    let status = realm.refresh(&before["refresh_token"], APP).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // What comes after it is good, in the same second as well.
    let after = realm.sign_in().await;
    assert!(realm.is_active(&after["access_token"]).await);
    let after = realm.renewed(&after).await;
    assert!(realm.is_active(&after["access_token"]).await);
    assert!(realm.is_active(&of_client).await);
}

#[tokio::test]
async fn a_token_that_its_client_gives_back_is_over() {
    // RFC 7009 sections 2 and 2.1.
    use cave_auth::oauth_endpoints::{OAuthEndpointsState, oauth_endpoints_router};
    let mut realm = Realm::new().await;
    let state = OAuthEndpointsState::new(
        realm.realms.clone(),
        realm.clients.clone(),
        realm.users.clone(),
    );
    realm.service = realm.service.with_revocations(state.revocations.clone());
    let give_back = |token: &Value, client: &str| {
        let token = token.as_str().expect("a token");
        let request = Request::builder()
            .method("POST")
            .uri("/realms/r/protocol/openid-connect/revoke")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(format!("token={token}{client}")))
            .expect("a request");
        let app = oauth_endpoints_router(state.clone());
        async move {
            let (status, _) = crate::send(app, request).await;
            assert_eq!(status, StatusCode::OK);
        }
    };
    let first = realm.sign_in().await;
    let second = realm.renewed(&first).await;
    let another = realm.sign_in().await;

    // It is not for another client to end it.
    give_back(&second["access_token"], OTHER).await;
    give_back(&second["refresh_token"], OTHER).await;
    assert!(realm.is_active(&second["access_token"]).await);

    // An access token ends alone, a refresh token with all there are.
    give_back(&second["access_token"], APP).await;
    assert!(!realm.is_active(&second["access_token"]).await);
    assert!(realm.is_active(&first["access_token"]).await);
    let third = realm.renewed(&second).await;
    give_back(&third["refresh_token"], APP).await;
    assert!(!realm.is_active(&first["access_token"]).await);
    assert!(!realm.is_active(&third["access_token"]).await);
    let status = realm.refresh(&third["refresh_token"], APP).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(realm.is_active(&another["access_token"]).await);
}

/// The server has set the time by its own clock, so there is nothing to add to
/// it.
#[tokio::test]
async fn a_token_is_good_until_its_time_and_not_longer() {
    let realm = Realm::new().await;
    let tokens = realm.sign_in().await;
    let now = chrono::Utc::now().timestamp();
    let alice = realm.users.get_by_username("r", "alice").await;
    let alice = alice.expect("alice").id;
    let access = |exp: i64| {
        let claims = json!({
            "sub": alice, "iss": "http://localhost:8080/realms/r", "aud": "account",
            "exp": exp, "iat": 0, "preferred_username": "alice", "typ": "Bearer",
            "client_id": "app", "scope": "openid", "session_state": tokens["session_state"],
        });
        json!(crate::fixtures::realm_token(&claims.to_string()))
    };
    assert!(realm.is_active(&access(now + 60)).await);
    assert!(!realm.is_active(&access(now - 30)).await);
    let refresh = |exp: i64| {
        let claims = json!({
            "sub": alice, "iss": "http://localhost:8080/realms/r", "exp": exp, "iat": 0,
            "typ": "Refresh", "session_state": tokens["session_state"], "scope": "openid",
        });
        json!(crate::fixtures::realm_token(&claims.to_string()))
    };
    let status = realm.refresh(&refresh(now - 30), APP).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(realm.refresh(&refresh(now + 60), APP).await, StatusCode::OK);
}

/// A refresh token of the session of `tokens`, whose time is over.
fn long_over(tokens: &Value) -> String {
    crate::fixtures::realm_token(
        &json!({
            "sub": "s", "iss": "http://localhost:8080/realms/r", "exp": 1_000_000_000,
            "iat": 0, "typ": "Refresh", "session_state": tokens["session_state"],
            "scope": "openid",
        })
        .to_string(),
    )
}

#[tokio::test]
async fn a_logout_needs_no_token_that_is_good() {
    let realm = Realm::new().await;
    let good = |tokens: &Value| tokens["refresh_token"].as_str().expect("text").to_owned();
    for form in [
        (|_, over| format!("refresh_token={over}")) as fn(String, String) -> String,
        |good, _| format!("session_state=&refresh_token={good}"),
        |good, _| format!("session_state=unknown.0&refresh_token={good}"),
    ] {
        let tokens = realm.sign_in().await;
        let another = realm.sign_in().await;
        let form = form(good(&tokens), long_over(&tokens));
        realm.log_out(&form).await;
        assert!(!realm.is_active(&tokens["access_token"]).await, "{form}");
        assert!(realm.is_active(&another["access_token"]).await);
    }
    // For a refresh it has to be good.
    let tokens = realm.sign_in().await;
    let status = realm.refresh(&json!(long_over(&tokens)), APP).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn only_what_the_server_has_given_out_is_noted_as_given_back() {
    use cave_auth::oauth_endpoints::RevocationStore;
    let mut realm = Realm::new().await;
    let store = RevocationStore::new();
    realm.service = realm.service.with_revocations(store.clone());
    let tokens = realm.sign_in().await;
    let access = tokens["access_token"].as_str().expect("text");
    let changed = format!("{}x", &access[..access.len() - 1]);
    for (client, token) in [
        ("app", "some text"),
        ("app", changed.as_str()),
        ("other", access),
    ] {
        store.revoke_for("r", client, token).await;
        store.revoke_for("elsewhere", client, access).await;
    }
    assert_eq!(store.len().await, 0);
    assert!(realm.is_active(&tokens["access_token"]).await);
    // The session goes with a refresh token, also with one from long ago.
    store.revoke_for("r", "app", &long_over(&tokens)).await;
    assert_eq!(store.len().await, 1);
    assert!(!realm.is_active(&tokens["access_token"]).await);

    // What the server itself revokes is over for every client.
    let tokens = realm.sign_in().await;
    store
        .revoke(tokens["access_token"].as_str().expect("text"))
        .await;
    assert!(!realm.is_active(&tokens["access_token"]).await);
}

/// Another password is set while a sign-in with the old one is checked.
#[tokio::test]
async fn a_sign_in_with_the_password_of_before_ends_too() {
    use cave_auth::passwords::{Cost, PasswordRecords, Passwords};
    use std::sync::{Arc, Mutex};
    use uuid::Uuid;

    #[derive(Default)]
    struct Records {
        record: Mutex<Option<String>>,
        /// Whoever has read a record waits here before going on with it.
        held: Mutex<()>,
        /// Says that a record was read.
        read: Mutex<Option<std::sync::mpsc::Sender<()>>>,
    }
    impl PasswordRecords for Records {
        fn get(&self, _: &str, _: Uuid) -> std::io::Result<Option<String>> {
            let record = self.record.lock().expect("the record").clone();
            if let Some(read) = &*self.read.lock().expect("somebody asks") {
                let _ = read.send(());
            }
            drop(self.held.lock().expect("a test that goes on"));
            Ok(record)
        }
        fn put(&self, _: &str, _: Uuid, record: &str) -> std::io::Result<()> {
            *self.record.lock().expect("the record") = Some(record.into());
            Ok(())
        }
        fn replace(&self, _: &str, _: Uuid, _: &str, _: &str) -> std::io::Result<bool> {
            Ok(false)
        }
        fn remove(&self, _: &str, _: Uuid) -> std::io::Result<()> {
            Ok(())
        }
    }

    let mut realm = Realm::new().await;
    let records = Arc::new(Records::default());
    let cost = Cost {
        memory_kib: 8,
        iterations: 1,
        lanes: 1,
    };
    let passwords = Passwords::new(records.clone(), cost).expect("a cost");
    realm.users = UserStore::with_passwords(passwords);
    let alice = from(json!({"username": "alice", "password": "pw"}));
    let alice = realm.users.create("r", alice).await.expect("a user").id;
    realm.service = KeycloakTokenService::new(
        realm.realms.clone(),
        realm.users.clone(),
        realm.clients.clone(),
    );

    let (locked, is_locked) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn({
        let records = records.clone();
        move || {
            let _held = records.held.lock().expect("a test that goes on");
            locked.send(()).expect("somebody waits");
            released.recv().expect("somebody lets go");
        }
    });
    is_locked.recv().expect("locked");
    let (read, was_read) = std::sync::mpsc::channel();
    *records.read.lock().expect("nobody has it") = Some(read);
    let service = realm.service.clone();
    let sign_in =
        tokio::spawn(async move { service.password_grant("r", "alice", "pw", "app").await });
    let limit = std::time::Duration::from_secs(20);
    tokio::task::spawn_blocking(move || was_read.recv_timeout(limit))
        .await
        .expect("an answer")
        .expect("the sign-in reads the record");
    realm
        .users
        .set_password("r", alice, "new")
        .await
        .expect("set");
    release.send(()).expect("somebody waits");
    holder.join().expect("let go");
    let tokens = sign_in
        .await
        .expect("an answer")
        .expect("the record of before");
    assert!(!realm.is_active(&json!(tokens.access_token)).await);
    let status = realm.refresh(&json!(tokens.refresh_token), APP).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// After another start the server knows no session. The token says itself which
/// password it is from.
#[tokio::test]
async fn a_token_of_a_session_that_is_not_known_ends_with_the_password() {
    let mut realm = Realm::new().await;
    let alice = realm.users.get_by_username("r", "alice").await;
    let alice = alice.expect("alice").id;
    realm
        .users
        .set_password("r", alice, "pw")
        .await
        .expect("set");
    let token = realm.sign_in().await["access_token"].clone();
    realm.service = KeycloakTokenService::new(
        realm.realms.clone(),
        realm.users.clone(),
        realm.clients.clone(),
    );
    assert!(realm.is_active(&token).await);
    realm
        .users
        .set_password("r", alice, "pw")
        .await
        .expect("set");
    assert!(!realm.is_active(&token).await);
}
