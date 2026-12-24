// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A session is good for as long as the server has it.

use crate::{ANOTHER, PASSWORD, key, people, somebody};
use cave_auth::jwt_middleware::JwtClaims;
use cave_auth::people::{Gate, Kind, MOST_SESSIONS, PEOPLE, People, SignedIn, Sliding};
use cave_auth::registry_token::{self, Scope};
use std::fs;
use std::time::Duration;
use tempfile::TempDir;
use uuid::Uuid;

const HOUR: Duration = Duration::from_secs(60 * 60);

async fn sign_in(people: &People, name: &str) -> SignedIn {
    let signed_in = people.sign_in(name, PASSWORD).await.unwrap();
    let signed_in = signed_in.expect("the password is the right one");
    let begun = people.begin(&signed_in, Kind::Portal, HOUR, "192.0.2.1");
    begun.await.unwrap().expect("nothing has changed since")
}

/// A folder with ada in it, and what checks the tokens.
async fn with_ada() -> (TempDir, People, Gate) {
    let folder = TempDir::new().unwrap();
    let people = people(&folder).await;
    people.add(somebody("ada", "developer")).await.unwrap();
    let gate = Gate::new(key(folder.path()), Some(people.clone()));
    (folder, people, gate)
}

#[tokio::test]
async fn a_token_is_good_until_its_session_ends() {
    let (_folder, people, gate) = with_ada().await;
    let [one, other] = [sign_in(&people, "ada").await, sign_in(&people, "ada").await];
    let [first, second] = [&one, &other].map(|session| gate.token(session).unwrap());
    let read = gate.read(&first).unwrap();
    assert_eq!(read.claims.sub, "ada");
    assert_eq!(read.claims.roles, ["developer"]);
    assert_eq!(read.claims.exp, one.claims.exp);
    let session = read.holder.unwrap().session.unwrap();
    people.end(session).await.unwrap();
    assert!(gate.read(&first).is_err());
    assert!(gate.read(&second).is_ok());
    // To end it once more is no error.
    people.end(session).await.unwrap();
    people.end_all("ada").await.unwrap();
    assert!(gate.read(&second).is_err());
}

#[tokio::test]
async fn what_was_ended_stays_ended_after_a_restart() {
    let (folder, people, gate) = with_ada().await;
    let ended = sign_in(&people, "ada").await;
    let goes_on = sign_in(&people, "ada").await;
    people.end(ended.holder.session.unwrap()).await.unwrap();
    let tokens = [&ended, &goes_on].map(|session| gate.token(session).unwrap());
    drop((people, gate));
    let (people, _) = People::open(folder.path()).await.unwrap();
    let gate = Gate::new(key(folder.path()), Some(people));
    assert!(gate.read(&tokens[0]).is_err());
    assert!(gate.read(&tokens[1]).is_ok());
}

/// A server that shares the folder hears of it at the next request.
#[tokio::test]
async fn a_session_ends_for_every_server_on_the_folder() {
    let (folder, people, gate) = with_ada().await;
    let (other, _) = People::open(folder.path()).await.unwrap();
    let session = sign_in(&people, "ada").await;
    let token = gate.token(&session).unwrap();
    let there = Gate::new(key(folder.path()), Some(other));
    assert!(there.read(&token).is_ok());
    people.end(session.holder.session.unwrap()).await.unwrap();
    assert!(there.read(&token).is_err());
}

#[tokio::test]
async fn a_change_of_a_person_ends_all_of_theirs() {
    for change in ["password", "own password", "roles", "disabled", "removed"] {
        let (folder, people, gate) = with_ada().await;
        people.add(somebody("bob", "developer")).await.unwrap();
        let bob = gate.token(&sign_in(&people, "bob").await).unwrap();
        let session = sign_in(&people, "ada").await;
        let token = gate.token(&session).unwrap();
        // What the registry gives, with a session and without.
        let key = key(folder.path());
        let now = chrono::Utc::now().timestamp();
        let only_password = people.sign_in("ada", PASSWORD).await.unwrap().unwrap();
        let scopes = || vec![Scope::repository("a/b", "push")];
        let issued = [session, only_password].map(|signed_in| {
            let who = signed_in.into();
            let token = registry_token::issue(&key, &who, scopes(), now);
            let refresh = registry_token::issue_refresh(&key, &who, now);
            (token.unwrap(), refresh.unwrap())
        });
        for (short, refresh) in &issued {
            assert_eq!(gate.registry(short, &scopes()), Some(true));
            assert_eq!(gate.refresh(refresh).unwrap().claims.roles, ["developer"]);
        }

        let done = match change {
            "password" => people.set_password("ada", ANOTHER).await,
            "own password" => people.change_own_password("ada", PASSWORD, ANOTHER).await,
            "roles" => people.set_roles("ada", vec!["viewer".into()], None).await,
            "disabled" => people.set_disabled("ada", true).await,
            _ => people.remove("ada").await,
        };
        done.unwrap();
        assert!(gate.read(&token).is_err(), "{change}");
        for (short, refresh) in &issued {
            assert_eq!(gate.registry(short, &scopes()), None, "{change}");
            assert!(gate.refresh(refresh).is_none(), "{change}");
        }
        assert!(gate.read(&bob).is_ok(), "{change}");
        // Also when somebody with the name is there again.
        match change {
            "disabled" => people.set_disabled("ada", false).await.unwrap(),
            "removed" => {
                people.add(somebody("ada", "developer")).await.unwrap();
            }
            _ => continue,
        }
        assert!(gate.read(&token).is_err(), "{change}");
        for (short, refresh) in &issued {
            assert_eq!(gate.registry(short, &scopes()), None, "{change}");
            assert!(gate.refresh(refresh).is_none(), "{change}");
        }
    }
}

#[tokio::test]
async fn who_is_disabled_does_not_sign_in() {
    let (_folder, people, _) = with_ada().await;
    let before = people.sign_in("ada", PASSWORD).await.unwrap().unwrap();
    people.set_disabled("ada", true).await.unwrap();
    assert!(people.sign_in("ada", PASSWORD).await.unwrap().is_none());
    // Nor somebody whose password was looked at before that.
    let begun = people.begin(&before, Kind::Portal, HOUR, "").await;
    assert!(begun.unwrap().is_none());
    people.set_disabled("ada", false).await.unwrap();
    assert!(people.sign_in("ada", PASSWORD).await.unwrap().is_some());
}

/// Two that have signed in with the password end on their own.
#[tokio::test]
async fn a_session_ends_when_its_time_is_over() {
    let (_folder, people, gate) = with_ada().await;
    let signed_in = people.sign_in("ada", PASSWORD).await.unwrap().unwrap();
    let begin = people.begin(&signed_in, Kind::Portal, Duration::ZERO, "");
    let over = begin.await.unwrap().unwrap();
    assert!(gate.read(&gate.token(&over).unwrap()).is_err());
    assert!(people.sessions("ada").unwrap().is_empty());
}

#[tokio::test]
async fn the_list_has_an_end() {
    let (folder, people, gate) = with_ada().await;
    let signed_in = people.sign_in("ada", PASSWORD).await.unwrap().unwrap();
    let registry = people.begin(&signed_in, Kind::Registry, HOUR, "").await;
    let registry = gate.token(&registry.unwrap().unwrap()).unwrap();
    let mut tokens = vec![];
    for _ in 0..MOST_SESSIONS + 2 {
        let begun = people.begin(&signed_in, Kind::Portal, HOUR, "").await;
        tokens.push(gate.token(&begun.unwrap().unwrap()).unwrap());
    }
    // The oldest make room, and only for their own kind.
    let good: Vec<_> = tokens.iter().map(|t| gate.read(t).is_ok()).collect();
    assert_eq!(good[..3], [false, false, true]);
    assert_eq!(good.iter().filter(|good| **good).count(), MOST_SESSIONS);
    assert!(gate.read(&registry).is_ok());
    // One that is over is gone at the next change.
    let over = people.begin(&signed_in, Kind::Registry, Duration::ZERO, "");
    let over = over.await.unwrap().unwrap().holder.session.unwrap();
    people.end(Uuid::new_v4()).await.unwrap();
    let kept = fs::read_to_string(folder.path().join(PEOPLE)).unwrap();
    assert!(!kept.contains(&over.to_string()));
}

#[tokio::test]
async fn a_person_ends_only_their_own() {
    let (_folder, people, gate) = with_ada().await;
    people.add(somebody("bob", "viewer")).await.unwrap();
    let ada = sign_in(&people, "ada").await;
    let bob = sign_in(&people, "bob").await;
    let of_ada = ada.holder.session.unwrap();
    assert!(!people.end_own(&bob.holder, of_ada).await.unwrap());
    assert!(gate.read(&gate.token(&ada).unwrap()).is_ok());
    assert!(people.end_own(&ada.holder, of_ada).await.unwrap());
    assert!(gate.read(&gate.token(&ada).unwrap()).is_err());
    let left = people.sessions("bob").unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].from, "192.0.2.1");
}

/// Tokens of programs have no session, and are good until they end.
#[tokio::test]
async fn a_token_of_a_program_is_read_as_before() {
    let (folder, _, gate) = with_ada().await;
    let claims = JwtClaims {
        sub: "a program".into(),
        email: "program@example.com".into(),
        roles: vec!["viewer".into()],
        tenant_id: None,
        exp: chrono::Utc::now().timestamp() as usize + 60,
    };
    let token = key(folder.path()).sign(&claims).unwrap();
    let read = gate.read(&token).unwrap();
    assert_eq!(read.claims.sub, "a program");
    assert!(read.holder.is_none());
    assert!(gate.read("something").is_err());
}

/// A server that has no people does not know whether a session goes on.
#[tokio::test]
async fn a_session_needs_the_people() {
    let (folder, people, gate) = with_ada().await;
    let token = gate.token(&sign_in(&people, "ada").await).unwrap();
    let without = Gate::new(key(folder.path()), None);
    assert!(without.read(&token).is_err());
    fs::remove_file(folder.path().join(PEOPLE)).unwrap();
    assert!(gate.read(&token).is_err());
}

/// Whoever goes on working stays signed in, up to a time that does not move.
#[tokio::test]
async fn a_session_in_use_goes_on_until_its_longest_time() {
    let (_folder, people, gate) = with_ada().await;
    let began = chrono::Utc::now().timestamp();
    let session = sign_in(&people, "ada").await;
    let holder = &session.holder;
    let hours = |idle, most| Sliding {
        idle: HOUR * idle,
        most: HOUR * most,
    };
    let ends = |of: &SignedIn| of.claims.exp as i64 - began;
    let is_about = |seconds: i64, hours: i64| (0..=20).contains(&(seconds - hours * 3600));
    assert!(is_about(ends(&session), 1));

    assert!(people.is_due(holder, &hours(2, 24)));
    let next = people.go_on(holder, hours(2, 24)).await.unwrap().unwrap();
    assert!(is_about(ends(&next), 2), "{}", ends(&next));
    assert_eq!(&next.holder, holder);
    assert!(!people.is_due(holder, &hours(2, 24)), "it has just moved");
    // The end is on the disk, and the token from before is good until its own.
    let kept = people.sessions("ada").unwrap()[0].ends;
    assert_eq!(kept, next.claims.exp as i64);
    for one in [&session, &next] {
        assert!(gate.read(&gate.token(one).unwrap()).is_ok());
    }

    let last = people.go_on(holder, hours(10, 3)).await.unwrap().unwrap();
    assert!(is_about(ends(&last), 3), "{}", ends(&last));
    assert!(!people.is_due(holder, &hours(10, 3)));
    // It never ends earlier for that.
    let same = people.go_on(holder, hours(1, 24)).await.unwrap().unwrap();
    assert_eq!(same.claims.exp, last.claims.exp);

    people.end(holder.session.unwrap()).await.unwrap();
    assert!(!people.is_due(holder, &hours(20, 24)));
    let over = people.go_on(holder, hours(20, 24)).await.unwrap();
    assert!(over.is_none());
}
