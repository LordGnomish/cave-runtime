// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What the server puts into a browser.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use cave_auth::cookies::Cookies;
use cave_auth::signing_key::in_folder;
use std::collections::BTreeSet;

const DAY: i64 = 24 * 60 * 60;
/// The first second of a week, as the keys count them.
const NEW_WEEK: i64 = 2950 * 7 * DAY;

fn cookies() -> Cookies {
    let folder = tempfile::tempdir().unwrap();
    Cookies::new(&in_folder(folder.path()).unwrap().0)
}

#[test]
fn a_cookie_is_read_by_the_server_that_wrote_it() {
    let one = cookies();
    let sealed = one.seal("session", "what is in it", NEW_WEEK);
    assert_eq!(
        one.open("session", &sealed, NEW_WEEK).unwrap(),
        "what is in it"
    );
    let bytes = URL_SAFE_NO_PAD.decode(&sealed).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("what"));
    // Not with another key, nor in the place of another cookie.
    assert_eq!(cookies().open("session", &sealed, NEW_WEEK), None);
    assert_eq!(one.open("sign_in", &sealed, NEW_WEEK), None);
    for wrong in ["", "x", "AAAA", &sealed[1..], &sealed[..sealed.len() - 2]] {
        assert_eq!(one.open("session", wrong, NEW_WEEK), None, "{wrong}");
    }
    for at in 0..bytes.len() {
        let mut changed = bytes.clone();
        changed[at] ^= 1;
        let changed = URL_SAFE_NO_PAD.encode(changed);
        assert_eq!(one.open("session", &changed, NEW_WEEK), None, "{at}");
    }
}

#[test]
fn no_two_cookies_are_the_same() {
    let one = cookies();
    let all: BTreeSet<_> = (0..100)
        .map(|_| one.seal("session", "", NEW_WEEK))
        .collect();
    assert_eq!(all.len(), 100);
}

/// A cookie is good for a day at most, so the key of the week before is enough.
#[test]
fn every_week_has_another_key() {
    let one = cookies();
    let before = NEW_WEEK - 1;
    let sealed = one.seal("session", "text", before);
    let opens = |at| one.open("session", &sealed, at).is_some();
    assert!(opens(before) && opens(NEW_WEEK) && opens(NEW_WEEK + DAY));
    assert!(!opens(NEW_WEEK + 7 * DAY), "two weeks later");
    assert!(!opens(before - 7 * DAY), "a week before");
}

#[test]
fn the_token_of_a_page_is_the_one_of_its_session() {
    let one = cookies();
    let token = one.page_token("session 1");
    assert!(token.len() >= 43);
    assert!(one.is_page_token("session 1", &token));
    assert!(!one.is_page_token("session 2", &token));
    assert!(!one.is_page_token("session 1", ""));
    assert!(!cookies().is_page_token("session 1", &token));
}
