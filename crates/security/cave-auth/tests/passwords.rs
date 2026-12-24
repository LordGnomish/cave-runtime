// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! How passwords are stored: Argon2id, each with a salt of its own, and again
//! with the parameters of today when somebody signs in.
// A test holds back the thread that keeps a record; its own goes on.
#![allow(clippy::await_holding_lock)]

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};

use cave_auth::keycloak::user::{CreateUserRequest, UserStore};
use cave_auth::passwords::{Cost, PasswordError, PasswordRecords, Passwords};
use serde_json::json;
use uuid::Uuid;

/// The least that Argon2 takes, for tests that are not about the cost.
const CHEAP: Cost = Cost {
    memory_kib: 8,
    iterations: 1,
    lanes: 1,
};
const ID: Uuid = Uuid::from_u128(7);

/// Records that a test can look at and change.
#[derive(Clone, Default)]
struct Shown {
    records: Arc<Mutex<HashMap<(String, Uuid), String>>>,
    /// Put in the place of a record when it is read, as if somebody had set
    /// another password at that moment.
    meanwhile: Arc<Mutex<Option<String>>>,
    broken: bool,
    /// A change waits for as long as a test holds this.
    held: Arc<Mutex<()>>,
}

impl Shown {
    fn record(&self) -> String {
        let records = self.records.lock().expect("records");
        records[&("r".to_owned(), ID)].clone()
    }

    fn set(&self, record: &str) {
        let mut records = self.records.lock().expect("records");
        records.insert(("r".into(), ID), record.into());
    }
}

impl PasswordRecords for Shown {
    fn get(&self, realm: &str, user: Uuid) -> io::Result<Option<String>> {
        if self.broken {
            return Err(io::Error::other("no disk"));
        }
        let mut records = self.records.lock().expect("records");
        let found = records.get(&(realm.to_owned(), user)).cloned();
        if let Some(new) = self.meanwhile.lock().expect("records").take() {
            records.insert((realm.into(), user), new);
        }
        Ok(found)
    }

    fn put(&self, realm: &str, user: Uuid, record: &str) -> io::Result<()> {
        if self.broken {
            return Err(io::Error::other("no disk"));
        }
        let _wait = self.held.lock().expect("a test that goes on");
        let mut records = self.records.lock().expect("records");
        records.insert((realm.into(), user), record.into());
        Ok(())
    }

    fn replace(&self, realm: &str, user: Uuid, old: &str, new: &str) -> io::Result<bool> {
        let mut records = self.records.lock().expect("records");
        match records.get_mut(&(realm.to_owned(), user)) {
            Some(record) if record == old => {
                *record = new.into();
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn remove(&self, realm: &str, user: Uuid) -> io::Result<()> {
        let _wait = self.held.lock().expect("a test that goes on");
        let mut records = self.records.lock().expect("records");
        records.remove(&(realm.to_owned(), user));
        Ok(())
    }
}

fn passwords(cost: Cost) -> (Passwords, Shown) {
    let shown = Shown::default();
    let passwords = Passwords::new(Arc::new(shown.clone()), cost);
    (passwords.expect("a cost Argon2 takes"), shown)
}

#[tokio::test]
async fn a_password_is_kept_as_argon2id_with_the_parameters_of_owasp() {
    let (passwords, shown) = passwords(Cost::default());
    passwords.set("r", ID, "correct horse").await.expect("set");
    let record = shown.record();
    assert!(
        record.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"),
        "{record}"
    );
    assert!(!record.contains("horse"));
    assert!(
        passwords
            .check("r", ID, "correct horse")
            .await
            .expect("an answer")
    );
    for wrong in ["", "correct", "Correct horse", "correct horse "] {
        assert!(
            !passwords.check("r", ID, wrong).await.expect("an answer"),
            "{wrong}"
        );
    }
}

#[tokio::test]
async fn two_users_with_one_password_have_two_records() {
    let (passwords, shown) = passwords(CHEAP);
    passwords.set("r", ID, "same").await.expect("set");
    let first = shown.record();
    passwords.set("r", ID, "same").await.expect("set");
    assert_ne!(shown.record(), first);
}

#[tokio::test]
async fn a_password_belongs_to_one_user_of_one_realm() {
    let (passwords, _) = passwords(CHEAP);
    passwords.set("r", ID, "pw").await.expect("set");
    assert!(!passwords.check("other", ID, "pw").await.expect("an answer"));
    assert!(
        !passwords
            .check("r", Uuid::from_u128(8), "pw")
            .await
            .expect("an answer")
    );
    passwords.remove("r", ID).await.expect("removed");
    assert!(!passwords.check("r", ID, "pw").await.expect("an answer"));
}

#[tokio::test]
async fn a_sign_in_brings_a_record_up_to_date() {
    let (old, shown) = passwords(CHEAP);
    old.set("r", ID, "pw").await.expect("set");
    let before = shown.record();
    let today = Cost {
        iterations: 2,
        ..CHEAP
    };
    let new = Passwords::new(Arc::new(shown.clone()), today).expect("a cost");
    // Not for a password that is wrong.
    assert!(!new.check("r", ID, "no").await.expect("an answer"));
    assert_eq!(shown.record(), before);
    assert!(new.check("r", ID, "pw").await.expect("an answer"));
    let after = shown.record();
    assert!(after.starts_with("$argon2id$v=19$m=8,t=2,p=1$"), "{after}");
    assert!(new.check("r", ID, "pw").await.expect("an answer"));
    assert_eq!(shown.record(), after);
}

#[tokio::test]
async fn a_password_that_was_set_meanwhile_stays() {
    let (old, shown) = passwords(CHEAP);
    old.set("r", ID, "new").await.expect("set");
    let newest = shown.record();
    old.set("r", ID, "pw").await.expect("set");
    let today = Cost {
        iterations: 2,
        ..CHEAP
    };
    let new = Passwords::new(Arc::new(shown.clone()), today).expect("a cost");
    *shown.meanwhile.lock().expect("records") = Some(newest.clone());
    assert!(new.check("r", ID, "pw").await.expect("an answer"));
    assert_eq!(shown.record(), newest);
}

#[tokio::test]
async fn a_record_that_is_something_else_is_never_right() {
    let (passwords, shown) = passwords(CHEAP);
    passwords.set("r", ID, "pw").await.expect("set");
    let good = shown.record();
    for bad in [
        // The password itself, as older builds kept it in memory.
        "pw".to_owned(),
        String::new(),
        good.replace("argon2id", "argon2i"),
        good.replace("m=8", "m=9"),
        good.replace("v=19", "v=16"),
        good[..good.len() - 4].to_owned(),
        // More than anybody has asked for here: refused before it is tried.
        good.replace("m=8", "m=4194304"),
        good.replace("t=1", "t=4000000"),
    ] {
        shown.set(&bad);
        let asked = std::time::Instant::now();
        assert!(
            !passwords.check("r", ID, "pw").await.expect("an answer"),
            "{bad}"
        );
        assert!(asked.elapsed().as_secs() < 5, "{bad}");
        assert_eq!(shown.record(), bad);
    }
}

#[tokio::test]
async fn a_password_has_a_length() {
    let (passwords, _) = passwords(CHEAP);
    let set = |password: String| {
        let passwords = &passwords;
        async move { passwords.set("r", ID, &password).await }
    };
    assert!(matches!(set("".into()).await, Err(PasswordError::Empty)));
    assert!(set("x".repeat(1024)).await.is_ok());
    let long = "x".repeat(1025);
    assert!(!passwords.check("r", ID, &long).await.expect("an answer"));
    assert!(matches!(set(long).await, Err(PasswordError::TooLong)));
}

#[tokio::test]
async fn records_that_cannot_be_read_let_nobody_in() {
    let broken = Shown {
        broken: true,
        ..Shown::default()
    };
    let passwords = Passwords::new(Arc::new(broken), CHEAP).expect("a cost");
    assert!(matches!(
        passwords.set("r", ID, "pw").await,
        Err(PasswordError::Records(_))
    ));
    let answer = passwords.check("r", ID, "pw").await;
    // Not "wrong": nobody knows.
    assert!(matches!(answer, Err(PasswordError::Records(_))));
    let users = UserStore::with_passwords(passwords);
    let answer = users.sign_in("r", "nobody", "pw").await;
    assert!(matches!(answer, Err(PasswordError::Records(_))));
}

/// The answer for a name that nobody has takes the time of a wrong password.
#[tokio::test]
async fn a_name_that_nobody_has_costs_the_same() {
    let cost = Cost {
        memory_kib: 4096,
        iterations: 8,
        lanes: 1,
    };
    let (passwords, _) = passwords(cost);
    passwords.set("r", ID, "pw").await.expect("set");
    let mut best = [std::time::Duration::MAX; 2];
    for _ in 0..5 {
        for (user, best) in [ID, Uuid::from_u128(8)].into_iter().zip(&mut best) {
            let asked = std::time::Instant::now();
            assert!(!passwords.check("r", user, "no").await.expect("an answer"));
            *best = (*best).min(asked.elapsed());
        }
    }
    let [wrong, nobody] = best;
    assert!(nobody * 2 > wrong, "{nobody:?} {wrong:?}");
}

#[tokio::test]
async fn the_users_of_a_realm_have_such_records() {
    let (passwords, shown) = passwords(CHEAP);
    let users = UserStore::with_passwords(passwords);
    let user: CreateUserRequest =
        serde_json::from_value(json!({"username": "alice", "password": "pw"})).expect("a user");
    let alice = users.create("r", user).await.expect("a user").id;
    let record = shown.records.lock().expect("records")[&("r".to_owned(), alice)].clone();
    assert!(record.starts_with("$argon2id$"), "{record}");
    assert!(
        users
            .check_password("r", alice, "pw")
            .await
            .expect("an answer")
    );
    users.set_password("r", alice, "new").await.expect("set");
    assert!(
        !users
            .check_password("r", alice, "pw")
            .await
            .expect("an answer")
    );
    assert!(
        users
            .check_password("r", alice, "new")
            .await
            .expect("an answer")
    );
    let nobody = users.set_password("r", ID, "new").await;
    assert!(matches!(nobody, Err(PasswordError::NoUser)));
    assert!(users.delete("r", alice).await);
    assert!(shown.records.lock().expect("records").is_empty());

    // A user whose password cannot be kept is not made.
    let broken = Shown {
        broken: true,
        ..Shown::default()
    };
    let users = UserStore::with_passwords(Passwords::new(Arc::new(broken), CHEAP).expect("a cost"));
    let user = serde_json::from_value(json!({"username": "bob", "password": "pw"}));
    assert!(users.create("r", user.expect("a user")).await.is_err());
    assert!(users.get_by_username("r", "bob").await.is_none());
}

#[test]
fn a_cost_that_argon2_does_not_take_is_refused_at_the_start() {
    for cost in [
        Cost {
            iterations: 0,
            ..CHEAP
        },
        Cost { lanes: 0, ..CHEAP },
        Cost {
            memory_kib: 7,
            ..CHEAP
        },
    ] {
        let passwords = Passwords::new(Arc::new(Shown::default()), cost);
        assert!(matches!(passwords, Err(PasswordError::Cost(_))), "{cost:?}");
    }
}

/// RFC 8265 section 4.2.2: the forms of a text that look the same are one
/// password, and so are the blanks. Small and capital letters are not.
#[tokio::test]
async fn a_password_has_one_form_in_unicode() {
    let (passwords, _) = passwords(CHEAP);
    let composed = "caf\u{e9} \u{212b}";
    passwords.set("r", ID, composed).await.expect("set");
    for same in [
        composed,
        "cafe\u{301} A\u{30a}",
        "caf\u{e9}\u{a0}\u{c5}",
        "caf\u{e9}\u{3000}\u{c5}",
    ] {
        assert!(
            passwords.check("r", ID, same).await.expect("an answer"),
            "{same:?}"
        );
    }
    for other in ["cafe A", "Caf\u{e9} \u{c5}", "caf\u{e9}\u{c5}"] {
        assert!(
            !passwords.check("r", ID, other).await.expect("an answer"),
            "{other:?}"
        );
    }
}

/// A request can end at any moment, when its client goes away.
#[tokio::test]
async fn a_request_that_ends_early_leaves_nothing_half_done() {
    let (passwords, shown) = passwords(CHEAP);
    let users = UserStore::with_passwords(passwords);
    let alice = || -> CreateUserRequest {
        serde_json::from_value(json!({"username": "alice", "password": "pw"})).expect("a user")
    };
    let a_moment = || tokio::time::sleep(std::time::Duration::from_millis(100));

    let held = shown.held.lock().expect("a test that goes on");
    let request = tokio::spawn({
        let (users, alice) = (users.clone(), alice());
        async move { users.create("r", alice).await.is_ok() }
    });
    a_moment().await;
    request.abort();
    assert!(users.get_by_username("r", "alice").await.is_none());
    drop(held);
    let id = users
        .create("r", alice())
        .await
        .expect("the name is free")
        .id;
    assert!(
        users
            .check_password("r", id, "pw")
            .await
            .expect("an answer")
    );

    // Another password is set to the end, with the end of the sessions.
    let held = shown.held.lock().expect("a test that goes on");
    let request = tokio::spawn({
        let users = users.clone();
        async move { users.set_password("r", id, "new").await.is_ok() }
    });
    a_moment().await;
    request.abort();
    drop(held);
    a_moment().await;
    assert!(
        users
            .check_password("r", id, "new")
            .await
            .expect("an answer")
    );
    let user = users.get("r", id).await.expect("alice");
    assert_eq!(user.changes, 1);

    // While the record is there, so is the user, who can be deleted again.
    let held = shown.held.lock().expect("a test that goes on");
    let request = tokio::spawn({
        let users = users.clone();
        async move { users.delete("r", id).await }
    });
    a_moment().await;
    request.abort();
    assert!(users.get("r", id).await.is_some());
    drop(held);
    assert!(users.delete("r", id).await);
    let records = shown.records.lock().expect("records");
    assert!(!records.contains_key(&("r".to_owned(), id)));
}

#[tokio::test]
async fn a_user_from_somewhere_else_keeps_its_id() {
    let (passwords, _) = passwords(CHEAP);
    let users = UserStore::with_passwords(passwords);
    let request = serde_json::from_value(json!({"username": "alice"})).expect("a user");
    let mut user = users.create("r", request).await.expect("a user");
    assert!(users.put(user.clone()).await.is_err());
    user.id = ID;
    assert!(users.put(user.clone()).await.is_err(), "the name is taken");
    user.username = "bob".into();
    users.put(user).await.expect("kept");
    let bob = users.get_by_username("r", "bob").await.expect("bob");
    assert_eq!(bob.id, ID);
}

/// Whoever comes when many wait already is told so right away.
#[tokio::test]
async fn not_everybody_can_wait() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode, header};
    use cave_auth::keycloak::{client::ClientStore, realm::RealmStore};
    use cave_auth::oauth_endpoints::{OAuthEndpointsState, oauth_endpoints_router};
    use tower::ServiceExt;

    let places = std::thread::available_parallelism().map_or(1, usize::from);
    let most = places * (1 + cave_auth::passwords::WAITING);
    let (passwords, shown) = passwords(CHEAP);
    let users = UserStore::with_passwords(passwords.clone());
    let alice = serde_json::from_value(json!({"username": "alice", "password": "pw"}));
    let alice = users.create("r", alice.expect("a user")).await;
    alice.expect("a user");

    let held = shown.held.lock().expect("a test that goes on");
    let running: Vec<_> = (0..most)
        .map(|n| {
            let passwords = passwords.clone();
            let user = Uuid::from_u128(100 + n as u128);
            tokio::spawn(async move { passwords.set("r", user, "pw").await.is_ok() })
        })
        .collect();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let soon = std::time::Duration::from_secs(5);
    let busy = tokio::time::timeout(soon, passwords.check("r", ID, "pw")).await;
    let busy = busy.expect("an answer right away");
    assert!(matches!(busy, Err(PasswordError::Busy)));
    let busy = tokio::time::timeout(soon, users.sign_in("r", "alice", "pw")).await;
    let busy = busy.expect("an answer right away");
    assert!(matches!(busy, Err(PasswordError::Busy)));

    // The answer is not the one for a wrong password.
    let (realms, clients) = (RealmStore::new(), ClientStore::new());
    let realm = serde_json::from_value(json!({"id": "r"})).expect("a realm");
    realms.create(realm).await.expect("a realm");
    let client =
        json!({"client_id": "app", "secret": "s", "redirect_uris": ["https://app.example.com/"]});
    let client = serde_json::from_value(client).expect("a client");
    clients.create("r", client).await.expect("a client");
    let app = oauth_endpoints_router(OAuthEndpointsState::new(realms, clients, users.clone()));
    let form = "client_id=app&redirect_uri=https%3A%2F%2Fapp.example.com%2F&response_type=code\
                &username=alice&password=pw";
    let request = Request::builder()
        .method("POST")
        .uri("/realms/r/protocol/openid-connect/auth")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(form));
    let answer = app
        .oneshot(request.expect("a request"))
        .await
        .expect("an answer");
    assert_eq!(answer.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(answer.headers().contains_key(header::RETRY_AFTER));

    drop(held);
    for one in running {
        assert!(one.await.expect("an answer"));
    }
    let alice = users.sign_in("r", "alice", "pw").await.expect("an answer");
    assert!(alice.is_some());
}
