// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What the [bridge](crate::raft_bridge) is given for a put or a delete, over
//! HTTP as over gRPC. It carries text and nothing else, so what is more than that
//! is refused, and changes nothing.

use crate::auth::Caller;
use crate::error::{EtcdError, EtcdResult};
use crate::pb;
use crate::store::KvStore;

pub(crate) struct Put {
    pub key: String,
    pub value: String,
    pub lease: Option<i64>,
}

pub(crate) struct Delete {
    pub key: String,
    pub end: Option<String>,
    /// How many keys there are to delete, when it is asked for. The bridge does
    /// not say how many there were.
    pub count: i64,
}

fn text(bytes: Vec<u8>) -> EtcdResult<String> {
    let what = "keys and values that are no text in UTF-8 do";
    String::from_utf8(bytes).map_err(|_| EtcdError::OfOneNode(what))
}

pub(crate) fn put(store: &KvStore, caller: &Caller, req: pb::PutRequest) -> EtcdResult<Put> {
    if req.prev_kv || req.ignore_value || req.ignore_lease {
        let what = "prev_kv, ignore_value and ignore_lease do";
        return Err(EtcdError::OfOneNode(what));
    }
    let lease = |store: &KvStore| store.lease_is_there(req.lease);
    store.read_as(caller, |judge| judge.kv_put(&req), lease)?;
    Ok(Put {
        key: text(req.key)?,
        value: text(req.value)?,
        lease: Some(req.lease).filter(|lease| *lease != 0),
    })
}

pub(crate) fn delete(
    store: &KvStore,
    caller: &Caller,
    req: pb::DeleteRangeRequest,
) -> EtcdResult<Delete> {
    if req.prev_kv {
        return Err(EtcdError::OfOneNode("prev_kv does"));
    }
    let all = pb::RangeRequest {
        key: req.key.clone(),
        range_end: req.range_end.clone(),
        count_only: true,
        ..Default::default()
    };
    let count = |store: &KvStore| store.kv_range(&all);
    let count = store.read_as(caller, |judge| judge.kv_delete_range(&req), count)?;
    let end = Some(req.range_end).filter(|end| !end.is_empty());
    Ok(Delete {
        key: text(req.key)?,
        // All keys are text, so this limits the same ones. `\0` is no end.
        end: end.map(|end| first_text_from(&end).unwrap_or_else(|| "\0".into())),
        count: count.count,
    })
}

/// The first text in UTF-8 that is not before `bytes`, if there is one. Texts
/// have the order of their bytes.
fn first_text_from(bytes: &[u8]) -> Option<String> {
    let valid = match std::str::from_utf8(bytes) {
        Ok(text) => return Some(text.into()),
        Err(e) => e.valid_up_to(),
    };
    let mut text = String::from_utf8_lossy(&bytes[..valid]).into_owned();
    let is_before = |c: char| c.encode_utf8(&mut [0; 4]).as_bytes() < &bytes[valid..];
    let mut next = first_char(is_before);
    // Nothing follows this text there, so it goes on behind one of its characters.
    while next.is_none() {
        let last = text.pop()?;
        next = first_char(|c| c <= last);
    }
    text.extend(next);
    Some(text)
}

/// The first character for which it is not so any more.
fn first_char(is_before: impl Fn(char) -> bool) -> Option<char> {
    let (mut from, mut to) = (0, char::MAX as u32 + 1);
    while from < to {
        let middle = from + (to - from) / 2;
        // What is no character is as the last one before it.
        let c = char::from_u32(middle).unwrap_or('\u{d7ff}');
        if is_before(c) {
            from = middle + 1;
        } else {
            to = middle;
        }
    }
    (from..=char::MAX as u32).find_map(char::from_u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_text_behind_bytes() {
        for (bytes, expected) in [
            (&b"\0"[..], Some("\0")),
            (b"a", Some("a")),
            (b"\xd0\xc0", Some("\u{440}")),
            (b"\xd0", Some("\u{400}")),
            (b"a\x80", Some("a\u{80}")),
            (b"a\xff", Some("b")),
            (b"\xed\xa0", Some("\u{e000}")),
            (b"\xed\x9f\xbf\xff", Some("\u{e000}")),
            (b"a\xf4\x8f\xbf\xbf\xff", Some("b")),
            (b"\xf4\x90", None),
            (b"\xf4\x8f\xbf\xbf\xff", None),
        ] {
            let found = first_text_from(bytes);
            assert_eq!(found.as_deref(), expected, "{bytes:?}");
        }
    }

    /// No text is between the bytes and what is found.
    #[test]
    fn no_text_is_left_out() {
        let characters = [
            "\0", "a", "\u{7f}", "\u{80}", "\u{43f}", "\u{440}", "\u{d7ff}",
        ];
        let characters = characters
            .into_iter()
            .chain(["\u{e000}", "\u{ffff}", "\u{10ffff}"]);
        let mut texts: Vec<String> = characters.map(Into::into).collect();
        for first in texts.clone() {
            texts.extend(
                texts[..10]
                    .to_vec()
                    .iter()
                    .map(|next| format!("{first}{next}")),
            );
        }
        let parts = [
            0, 0x61, 0x7f, 0x80, 0xbf, 0xc3, 0xd0, 0xed, 0xef, 0xf4, 0xff,
        ];
        for a in parts {
            for b in parts {
                for c in parts {
                    let bytes = [a, b, c];
                    let found = first_text_from(&bytes);
                    for text in &texts {
                        let is_behind = found.as_ref().is_some_and(|found| text >= found);
                        assert_eq!(
                            text.as_bytes() >= &bytes[..],
                            is_behind,
                            "{bytes:?} {text:?}"
                        );
                    }
                }
            }
        }
    }
}
