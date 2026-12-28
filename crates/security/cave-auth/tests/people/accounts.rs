// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A person has an account at a provider elsewhere.

use crate::{PASSWORD, people, somebody};
use cave_auth::people::{Account, Kind, People, PeopleError, SignedIn};
use std::time::Duration;
use tempfile::TempDir;

fn account(subject: &str) -> Account {
    Account {
        issuer: "https://id.example.com".into(),
        subject: subject.into(),
    }
}

/// Signs somebody in with the password.
async fn signed_in(people: &People, name: &str) -> SignedIn {
    let right = people.sign_in(name, PASSWORD).await.unwrap().unwrap();
    let hour = Duration::from_secs(3600);
    let begun = people.begin(&right, Kind::Portal, hour, "").await;
    begun.unwrap().unwrap()
}

#[tokio::test]
async fn an_account_is_of_one_person() {
    let folder = TempDir::new().unwrap();
    let people = people(&folder).await;
    for name in ["ada", "bob"] {
        people.add(somebody(name, "viewer")).await.unwrap();
    }
    assert!(people.with_account(&account("1")).unwrap().is_none());
    let ada = signed_in(&people, "ada").await;
    people.link(&ada.holder, account("1")).await.unwrap();
    let found = people.with_account(&account("1")).unwrap().unwrap();
    assert_eq!(found.claims.sub, "ada");
    assert_eq!(found.holder.session, None);
    // The session goes on.
    assert!(people.now(&ada.holder, 0).is_some());
    // The same words from another provider are somebody else.
    let elsewhere = Account {
        issuer: "https://id.example.org".into(),
        ..account("1")
    };
    assert!(people.with_account(&elsewhere).unwrap().is_none());

    let bob = signed_in(&people, "bob").await;
    let taken = people.link(&bob.holder, account("1")).await;
    assert!(matches!(taken, Err(PeopleError::AccountTaken)), "{taken:?}");
    // Another one takes the place of the first.
    people.link(&ada.holder, account("2")).await.unwrap();
    assert!(people.with_account(&account("1")).unwrap().is_none());
    people.link(&bob.holder, account("1")).await.unwrap();
    let list = people.list().unwrap();
    let of = |name: &str| {
        let person = list.iter().find(|person| person.name == name);
        person.unwrap().account.clone()
    };
    assert_eq!(of("ada"), Some(account("2")));
    assert_eq!(of("bob"), Some(account("1")));
    assert_eq!(of("admin"), None);
    // It is in the file.
    let again = crate::people(&folder).await;
    assert!(again.with_account(&account("2")).unwrap().is_some());
}

#[tokio::test]
async fn who_is_disabled_or_gone_has_no_account_that_opens_something() {
    let folder = TempDir::new().unwrap();
    let people = people(&folder).await;
    people.add(somebody("ada", "viewer")).await.unwrap();
    let ada = signed_in(&people, "ada").await;
    people.link(&ada.holder, account("1")).await.unwrap();
    people.set_disabled("ada", true).await.unwrap();
    assert!(people.with_account(&account("1")).unwrap().is_none());
    // The session has ended with that, and links nothing any more.
    let late = people.link(&ada.holder, account("2")).await;
    assert!(matches!(late, Err(PeopleError::NoSuchPerson)), "{late:?}");
    people.set_disabled("ada", false).await.unwrap();
    assert!(people.with_account(&account("1")).unwrap().is_some());
    people.remove("ada").await.unwrap();
    assert!(people.with_account(&account("1")).unwrap().is_none());
}

/// Whoever has signed in with the account is signed out.
#[tokio::test]
async fn without_the_account_its_sessions_end() {
    let folder = TempDir::new().unwrap();
    let people = people(&folder).await;
    people.add(somebody("ada", "viewer")).await.unwrap();
    let ada = signed_in(&people, "ada").await;
    people.link(&ada.holder, account("1")).await.unwrap();
    let found = people.with_account(&account("1")).unwrap().unwrap();
    people.unlink("ada").await.unwrap();
    assert!(people.now(&ada.holder, 0).is_none());
    let hour = Duration::from_secs(3600);
    let late = people.begin(&found, Kind::Portal, hour, "").await;
    assert!(late.unwrap().is_none());
    assert!(people.with_account(&account("1")).unwrap().is_none());
    let nobody = people.unlink("bob").await;
    assert!(matches!(nobody, Err(PeopleError::NoSuchPerson)));
}

/// A provider that says nothing about who it is links nobody.
#[tokio::test]
async fn an_account_has_an_issuer_and_a_subject() {
    let folder = TempDir::new().unwrap();
    let people = people(&folder).await;
    people.add(somebody("ada", "viewer")).await.unwrap();
    let ada = signed_in(&people, "ada").await;
    let no_issuer = Account {
        issuer: String::new(),
        ..account("1")
    };
    for wrong in [account(""), no_issuer] {
        let refused = people.link(&ada.holder, wrong.clone()).await;
        assert!(matches!(refused, Err(PeopleError::Invalid(_))));
        assert!(people.with_account(&wrong).unwrap().is_none());
    }
}
