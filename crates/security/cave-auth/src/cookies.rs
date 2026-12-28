// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What the server puts into a browser, encrypted and signed in one
//! (ChaCha20-Poly1305, RFC 8439), and the token that a page of the server sends
//! with every change.
//!
//! The keys are made from the signing key of the server: another one for every
//! week, and another one for the tokens of the pages. A cookie can be read in
//! the week it is from and in the next one, which is enough for one that is good
//! for a day.

use crate::checks::ct_eq;
use crate::signing_key::SigningKey;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::{Rng, rand_core::UnwrapErr, rngs::SysRng};
use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::hmac;

const WEEK: i64 = 7 * 24 * 60 * 60;

#[derive(Clone)]
pub struct Cookies {
    key: hmac::Key,
}

impl Cookies {
    pub fn new(key: &SigningKey) -> Self {
        Self {
            key: hmac::Key::new(hmac::HMAC_SHA256, key.as_str().as_bytes()),
        }
    }

    /// 32 bytes that nobody can tell without the signing key.
    fn made(&self, what: &str, of: &[u8]) -> hmac::Tag {
        let mut context = hmac::Context::with_key(&self.key);
        // Not a header of a token, which the same key signs.
        context.update(b"cave-runtime \0");
        context.update(what.as_bytes());
        context.update(b"\0");
        context.update(of);
        context.sign()
    }

    fn key_of(&self, week: i64) -> LessSafeKey {
        let key = self.made("cookie", &week.to_be_bytes());
        let key = UnboundKey::new(&CHACHA20_POLY1305, key.as_ref());
        LessSafeKey::new(key.expect("the key has 32 bytes"))
    }

    /// `text` for the cookie `name`, at the time `now` in seconds since 1970.
    pub fn seal(&self, name: &str, text: &str, now: i64) -> String {
        let mut nonce = [0; NONCE_LEN];
        UnwrapErr(SysRng).fill_bytes(&mut nonce);
        let mut sealed = text.as_bytes().to_vec();
        let key = self.key_of(now.div_euclid(WEEK));
        let nonce_of = Nonce::assume_unique_for_key(nonce);
        key.seal_in_place_append_tag(nonce_of, Aad::from(name.as_bytes()), &mut sealed)
            .expect("a cookie is not that long");
        URL_SAFE_NO_PAD.encode([&nonce[..], &sealed].concat())
    }

    /// What [`Self::seal`] was given for the cookie `name`.
    pub fn open(&self, name: &str, value: &str, now: i64) -> Option<String> {
        let bytes = URL_SAFE_NO_PAD.decode(value).ok()?;
        let (nonce, sealed) = bytes.split_at_checked(NONCE_LEN)?;
        let week = now.div_euclid(WEEK);
        [week, week - 1].into_iter().find_map(|week| {
            let nonce = Nonce::try_assume_unique_for_key(nonce).ok()?;
            let mut sealed = sealed.to_vec();
            let aad = Aad::from(name.as_bytes());
            let text = self.key_of(week).open_in_place(nonce, aad, &mut sealed);
            String::from_utf8(text.ok()?.to_vec()).ok()
        })
    }

    /// The token that the pages of `session` send with every change.
    pub fn page_token(&self, session: &str) -> String {
        URL_SAFE_NO_PAD.encode(self.made("page", session.as_bytes()))
    }

    pub fn is_page_token(&self, session: &str, token: &str) -> bool {
        ct_eq(self.page_token(session).as_bytes(), token.as_bytes())
    }
}
