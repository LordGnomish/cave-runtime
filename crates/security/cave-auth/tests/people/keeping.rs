// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What is in the folder, and who may do what with it.

use crate::{ANOTHER, PASSWORD, people, somebody};
use cave_auth::people::{FIRST_SIGN_IN, NewPerson, PEOPLE, People, PeopleError};
use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use tempfile::TempDir;

#[tokio::test]
async fn the_first_start_makes_an_administrator() {
    let folder = TempDir::new().unwrap();
    let (people, made) = People::open(folder.path()).await.unwrap();
    let file = made.expect("the file with the password");
    assert_eq!(file, folder.path().join(FIRST_SIGN_IN));
    let password = fs::read_to_string(&file).unwrap();
    let admin = people.sign_in("admin", password.trim_end()).await.unwrap();
    assert_eq!(admin.unwrap().claims.roles, ["platform_admin"]);
    for name in [FIRST_SIGN_IN, PEOPLE] {
        let mode = fs::metadata(folder.path().join(name)).unwrap();
        assert_eq!(mode.permissions().mode() & 0o777, 0o600, "{name}");
    }
    // What is kept is not the password.
    let kept = fs::read_to_string(folder.path().join(PEOPLE)).unwrap();
    assert!(!kept.contains(password.trim_end()));
    assert!(kept.contains("$argon2id$"));

    // The next start makes nobody.
    let (people, made) = People::open(folder.path()).await.unwrap();
    assert!(made.is_none());
    assert_eq!(people.list().unwrap().len(), 1);
}

#[tokio::test]
async fn starts_at_the_same_moment_make_one_administrator() {
    let folder = TempDir::new().unwrap();
    let starts = (0..4).map(|_| People::open(folder.path()));
    let started = futures::future::join_all(starts).await;
    let made = started.iter().filter(|s| s.as_ref().unwrap().1.is_some());
    assert_eq!(made.count(), 1);
    let password = fs::read_to_string(folder.path().join(FIRST_SIGN_IN)).unwrap();
    for start in started {
        let signed_in = start.unwrap().0.sign_in("admin", password.trim_end()).await;
        assert!(signed_in.unwrap().is_some());
    }
}

/// The file is good for as long as its password is.
#[tokio::test]
async fn the_file_with_the_first_password_goes_when_there_is_another() {
    let folder = TempDir::new().unwrap();
    let people = people(&folder).await;
    let file = folder.path().join(FIRST_SIGN_IN);
    people.add(somebody("ada", "viewer")).await.unwrap();
    people.set_password("ada", ANOTHER).await.unwrap();
    assert!(file.exists());
    people.set_password("admin", ANOTHER).await.unwrap();
    assert!(!file.exists());
}

#[tokio::test]
async fn a_person_is_added_and_signs_in() {
    let folder = TempDir::new().unwrap();
    let people = people(&folder).await;
    let ada = NewPerson {
        tenant: Some("acme".into()),
        ..somebody("ada", "tenant_admin")
    };
    people.add(ada).await.unwrap();
    // Another start has them as well.
    let (again, _) = People::open(folder.path()).await.unwrap();
    for people in [people, again] {
        let claims = people.sign_in("ada", PASSWORD).await.unwrap().unwrap();
        let claims = claims.claims;
        assert_eq!(claims.sub, "ada");
        assert_eq!(claims.email, "ada@example.com");
        assert_eq!(claims.roles, ["tenant_admin"]);
        assert_eq!(claims.tenant_id.as_deref(), Some("acme"));
        for (name, password) in [
            ("ada", ANOTHER),
            ("ada", ""),
            ("nobody", PASSWORD),
            ("", PASSWORD),
        ] {
            let signed_in = people.sign_in(name, password).await.unwrap();
            assert!(signed_in.is_none(), "{name} {password}");
        }
    }
}

#[tokio::test]
async fn a_name_is_taken_once() {
    let folder = TempDir::new().unwrap();
    let people = people(&folder).await;
    people.add(somebody("ada", "viewer")).await.unwrap();
    for name in ["ada", "Ada", "admin"] {
        let taken = people.add(somebody(name, "viewer")).await;
        assert!(matches!(taken, Err(PeopleError::NameTaken)), "{name}");
    }
    // The name is one however it is written.
    assert!(people.sign_in("ADA", PASSWORD).await.unwrap().is_some());
}

#[tokio::test]
async fn what_cannot_be_is_refused_with_the_reason() {
    let folder = TempDir::new().unwrap();
    let people = people(&folder).await;
    let long = "a".repeat(65);
    let with = |change: &dyn Fn(&mut NewPerson)| {
        let mut person = somebody("ada", "viewer");
        change(&mut person);
        person
    };
    for (person, reason) in [
        (with(&|p| p.name = String::new()), "name"),
        (with(&|p| p.name = "a b".into()), "name"),
        (with(&|p| p.name = "a:b".into()), "name"),
        (with(&|p| p.name = "a/b".into()), "name"),
        (with(&|p| p.name = "-a".into()), "name"),
        (with(&|p| p.name = "local-admin".into()), "name"),
        (with(&|p| p.name = long.clone()), "name"),
        (with(&|p| p.email = "a\nb".into()), "address"),
        (with(&|p| p.roles = vec![]), "role"),
        (with(&|p| p.roles = vec!["root".into()]), "root"),
        (with(&|p| p.roles = vec!["tenant_admin".into()]), "tenant"),
        (with(&|p| p.tenant = Some("a b".into())), "tenant"),
        (
            with(&|p| {
                p.roles = vec!["tenant_admin".into()];
                p.tenant = Some("default".into());
            }),
            "default",
        ),
        (with(&|p| p.tenant = Some("anonymous".into())), "anonymous"),
        (with(&|p| p.tenant = Some("fake".into())), "fake"),
        (
            with(&|p| p.password = "QWERTY123456789".into()),
            "many people",
        ),
        (
            with(&|p| p.password = "secret.secret.secret.".into()),
            "again",
        ),
        (
            with(&|p| p.password = "aaaaaaaaaaaaaaaaaaaa".into()),
            "again",
        ),
        (with(&|p| p.password = "fourteen chars".into()), "15"),
        (with(&|p| p.password = "ADA-ada-ADA-ada".into()), "name"),
    ] {
        let refused = people.add(person).await.unwrap_err();
        assert!(matches!(refused, PeopleError::Invalid(_)), "{refused}");
        let text = refused.to_string();
        assert!(text.contains(reason), "{reason}: {text}");
    }
    assert_eq!(people.list().unwrap().len(), 1);
}

/// The same as [`cave_auth::passwords`] counts and compares it: a letter with an
/// accent is one, however the keyboard writes it.
#[tokio::test]
async fn a_password_has_one_form_when_it_is_judged() {
    let folder = TempDir::new().unwrap();
    let people = people(&folder).await;
    // Fifteen letters with an accent, as one character each and as two.
    let accents = ['\u{300}', '\u{301}', '\u{302}'];
    let letters = |letters: &str| -> String {
        let one = |(at, letter): (usize, char)| [letter, accents[at / 5]];
        letters.chars().enumerate().flat_map(one).collect()
    };
    let (short, present) = (letters("aeiouaeiouaeio"), letters("aeiouaeiouaeiou"));
    let other_spelling = "\u{e0}\u{e8}\u{ec}\u{f2}\u{f9}\u{e1}\u{e9}\u{ed}\u{f3}\u{fa}\u{e2}\u{ea}\u{ee}\u{f4}\u{fb}";
    assert_eq!(
        (short.chars().count(), other_spelling.chars().count()),
        (28, 15)
    );
    let with = |password: &str| NewPerson {
        password: password.into(),
        ..somebody("ada", "viewer")
    };
    let refused = people.add(with(&short)).await.unwrap_err();
    assert!(refused.to_string().contains("15"), "{refused}");
    people.add(with(&present)).await.unwrap();
    let same = people.change_own_password("ada", &present, other_spelling);
    let same = same.await.unwrap_err();
    assert!(same.to_string().contains("the present one"), "{same}");
}

/// Too many at once is no wrong password.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_comes_when_too_many_wait_is_told_so() {
    let folder = TempDir::new().unwrap();
    let people = people(&folder).await;
    people.add(somebody("ada", "viewer")).await.unwrap();
    let signs_in = (0..300).map(|_| people.sign_in("ada", PASSWORD));
    let mut busy = 0;
    for signed_in in futures::future::join_all(signs_in).await {
        match signed_in {
            Ok(signed_in) => assert!(signed_in.is_some(), "the password is right"),
            Err(PeopleError::Busy) => busy += 1,
            Err(other) => panic!("{other}"),
        }
    }
    assert!(busy > 0);
    let set = (0..300).map(|_| people.set_password("ada", ANOTHER));
    let set = futures::future::join_all(set).await;
    assert!(set.iter().any(|set| matches!(set, Err(PeopleError::Busy))));
}

/// A role has several names, and the pages know one of them.
#[tokio::test]
async fn a_role_is_kept_with_one_name() {
    let folder = TempDir::new().unwrap();
    let people = people(&folder).await;
    let roles = |names: &[&str]| names.iter().map(|name| name.to_string()).collect();
    let ada = NewPerson {
        roles: roles(&["platform-viewer", "viewer", "cave-developer"]),
        ..somebody("ada", "viewer")
    };
    people.add(ada).await.unwrap();
    let kept = |people: &People| people.list().unwrap().pop().unwrap().roles;
    assert_eq!(kept(&people), ["viewer", "developer"]);
    let names = roles(&["CAVE_PLATFORM_ADMIN", "auditor"]);
    people.set_roles("ada", names, None).await.unwrap();
    assert_eq!(kept(&people), ["platform_admin", "auditor"]);
}

/// A server that is ended in the middle of a change leaves what it was writing.
#[tokio::test]
async fn the_next_start_removes_what_a_change_has_left() {
    let folder = TempDir::new().unwrap();
    drop(people(&folder).await);
    let draft = "0123456789abcdef0123456789abcdef";
    let gone = [format!("people.{draft}"), format!("first-admin.{draft}")];
    let stays = [
        format!("other.{draft}"),
        "people.0123".to_owned(),
        format!("people.{}", draft.replace('0', "g")),
    ];
    for name in gone.iter().chain(&stays) {
        fs::write(folder.path().join(name), "half").unwrap();
    }
    drop(people(&folder).await);
    for name in &gone {
        assert!(!folder.path().join(name).exists(), "{name}");
    }
    for name in &stays {
        assert!(folder.path().join(name).exists(), "{name}");
    }
    assert!(folder.path().join(PEOPLE).exists());
}

/// Somebody can write a person into the log one day.
#[test]
fn a_new_person_does_not_show_the_password() {
    let shown = format!("{:?}", somebody("ada", "viewer"));
    assert!(
        shown.contains("ada") && !shown.contains(PASSWORD),
        "{shown}"
    );
}

/// One change at a time waits for the lock of another server, so that there is
/// room to look at passwords meanwhile.
#[tokio::test]
async fn others_are_looked_at_while_changes_wait() {
    use nix::fcntl::{Flock, FlockArg};
    let folder = TempDir::new().unwrap();
    let people = people(&folder).await;
    let lock = fs::File::create(folder.path().join("people.lock")).unwrap();
    let lock = Flock::lock(lock, FlockArg::LockExclusive).unwrap();
    let changes: Vec<_> = (0..600)
        .map(|_| {
            let people = people.clone();
            tokio::spawn(async move { people.end(uuid::Uuid::new_v4()).await.is_ok() })
        })
        .collect();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let looked = people.sign_in("admin", PASSWORD);
    let looked = tokio::time::timeout(std::time::Duration::from_secs(5), looked).await;
    assert!(looked.expect("there is room").unwrap().is_none());
    drop(lock);
    for change in changes {
        assert!(change.await.unwrap());
    }
}

/// Without one, nobody could add another.
#[tokio::test]
async fn there_is_always_an_administrator() {
    let folder = TempDir::new().unwrap();
    let people = people(&folder).await;
    let viewer = || vec!["viewer".to_owned()];
    let last = |done: Result<(), PeopleError>| matches!(done, Err(PeopleError::LastAdministrator));
    assert!(last(people.remove("admin").await));
    assert!(last(people.set_disabled("admin", true).await));
    assert!(last(people.set_roles("admin", viewer(), None).await));

    people.add(somebody("ada", "platform_admin")).await.unwrap();
    people.set_disabled("ada", true).await.unwrap();
    // One that is disabled does not count.
    assert!(last(people.remove("admin").await));
    people.set_disabled("ada", false).await.unwrap();
    people.remove("admin").await.unwrap();
    assert!(last(people.remove("ada").await));
}

#[tokio::test]
async fn who_is_not_there_is_not_changed() {
    let folder = TempDir::new().unwrap();
    let people = people(&folder).await;
    let nobody = |done: Result<(), PeopleError>| matches!(done, Err(PeopleError::NoSuchPerson));
    assert!(nobody(people.remove("ada").await));
    assert!(nobody(people.set_disabled("ada", true).await));
    assert!(nobody(people.set_password("ada", PASSWORD).await));
    let viewer = vec!["viewer".into()];
    assert!(nobody(people.set_roles("ada", viewer, None).await));
}

#[tokio::test]
async fn a_person_changes_their_own_password() {
    let folder = TempDir::new().unwrap();
    let people = people(&folder).await;
    people.add(somebody("ada", "viewer")).await.unwrap();
    let change = |name: &'static str, from: &'static str, to: &'static str| {
        let people = people.clone();
        async move { people.change_own_password(name, from, to).await }
    };
    for (name, from) in [("ada", ANOTHER), ("nobody", PASSWORD)] {
        let refused = change(name, from, ANOTHER).await;
        assert!(matches!(refused, Err(PeopleError::Wrong)), "{name}");
    }
    let same = change("ada", PASSWORD, PASSWORD).await;
    assert!(matches!(same, Err(PeopleError::Invalid(_))));
    change("ada", PASSWORD, ANOTHER).await.unwrap();
    assert!(people.sign_in("ada", PASSWORD).await.unwrap().is_none());
    assert!(people.sign_in("ada", ANOTHER).await.unwrap().is_some());
    people.set_disabled("ada", true).await.unwrap();
    let disabled = change("ada", ANOTHER, PASSWORD).await;
    assert!(matches!(disabled, Err(PeopleError::Wrong)));
}

/// An empty list in the place of one that cannot be read would let the next
/// start make a new administrator.
#[tokio::test]
async fn a_file_that_is_not_as_it_should_be_ends_the_start() {
    let folder = TempDir::new().unwrap();
    drop(people(&folder).await);
    let file = folder.path().join(PEOPLE);
    let good = fs::read_to_string(&file).unwrap();
    let later = good.replacen("\"version\":1", "\"version\":2", 1);
    assert_ne!(good, later);
    for (text, mode, reason) in [
        ("", 0o600, "damaged"),
        (&good[..good.len() / 2], 0o600, "damaged"),
        (&later, 0o600, "another cave-runtime"),
        (&good, 0o644, "0644"),
    ] {
        fs::write(&file, text).unwrap();
        fs::set_permissions(&file, Permissions::from_mode(mode)).unwrap();
        let refused = People::open(folder.path()).await.err().unwrap();
        let refused = refused.to_string();
        assert!(refused.contains(reason), "{refused}");
        assert!(refused.contains(PEOPLE), "{refused}");
        assert_eq!(fs::read_to_string(&file).unwrap(), text);
        fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
    }
}

/// Every change puts a whole file in the place of the last one, so whoever
/// reads meanwhile, or starts after the power was gone, has one of the two.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_reads_during_a_change_reads_all_of_one_state() {
    let folder = TempDir::new().unwrap();
    let people = people(&folder).await;
    people.add(somebody("ada", "viewer")).await.unwrap();
    let file = folder.path().join(PEOPLE);
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        let read = scope.spawn(|| {
            let mut reads = 0;
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                let text = fs::read_to_string(&file).unwrap();
                serde_json::from_str::<serde_json::Value>(&text).unwrap();
                reads += 1;
            }
            reads
        });
        let handle = tokio::runtime::Handle::current();
        let changes = scope.spawn(move || {
            for turn in 0..40 {
                handle
                    .block_on(people.set_disabled("ada", turn % 2 == 0))
                    .unwrap();
            }
        });
        changes.join().unwrap();
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(read.join().unwrap() > 0);
    });
    let left = fs::read_dir(folder.path()).unwrap();
    let mut left: Vec<_> = left.map(|f| f.unwrap().file_name()).collect();
    left.sort();
    assert_eq!(left, [FIRST_SIGN_IN, PEOPLE, "people.lock"]);
}

/// Two servers can have one data folder.
#[tokio::test(flavor = "multi_thread")]
async fn two_servers_on_one_folder_lose_nothing_of_each_other() {
    let folder = TempDir::new().unwrap();
    let one = people(&folder).await;
    let (other, _) = People::open(folder.path()).await.unwrap();
    let adds = (0..8).map(|number| {
        let people = if number % 2 == 0 { &one } else { &other };
        people.add(somebody(&format!("person{number}"), "viewer"))
    });
    for added in futures::future::join_all(adds).await {
        added.unwrap();
    }
    for people in [&one, &other] {
        assert_eq!(people.list().unwrap().len(), 9);
    }
}
