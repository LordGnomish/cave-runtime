// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Base 64, as `encoding/base64` of Go reads and writes it: the standard
//! alphabet with padding, and line breaks are passed over.

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let mut group = [0; 3];
        group[..chunk.len()].copy_from_slice(chunk);
        let bits = u32::from_be_bytes([0, group[0], group[1], group[2]]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[(bits >> (18 - 6 * i) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The bytes, or the place of the first character that is wrong.
pub fn decode(text: &str) -> Result<Vec<u8>, usize> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut bits, mut count, mut padding) = (0u32, 0, 0);
    for (at, byte) in text.bytes().enumerate() {
        if matches!(byte, b'\r' | b'\n') {
            continue;
        }
        let place = count % 4;
        if byte == b'=' && place >= 2 {
            padding += 1;
            bits <<= 6;
        } else {
            let value = ALPHABET.iter().position(|c| *c == byte).ok_or(at)?;
            if padding > 0 {
                return Err(at);
            }
            bits = bits << 6 | value as u32;
        }
        count += 1;
        if count % 4 == 0 {
            let group = bits.to_be_bytes();
            out.extend_from_slice(&group[1..4 - padding.min(2)]);
            bits = 0;
            if padding > 0 {
                let rest = text[at + 1..].find(|c| c != '\r' && c != '\n');
                return rest.map_or(Ok(out), |i| Err(at + 1 + i));
            }
        }
    }
    if count % 4 == 0 {
        Ok(out)
    } else {
        Err(text.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The vectors of RFC 4648, section 10.
    #[test]
    fn text_is_written_and_read() {
        for (bytes, text) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(encode(bytes.as_bytes()), text);
            assert_eq!(decode(text).as_deref(), Ok(bytes.as_bytes()));
        }
        assert_eq!(decode("Zm9v\nYg==\n").as_deref(), Ok(b"foob".as_slice()));
    }

    #[test]
    fn the_place_of_what_is_wrong_is_named() {
        for (text, at) in [
            ("a b=", 1),
            ("Zg=", 3),
            ("Zg==Zg==", 4),
            ("Z===", 1),
            ("Zg=v", 3),
        ] {
            assert_eq!(decode(text), Err(at), "{text}");
        }
    }
}
