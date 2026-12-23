// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! AWS signature version 4, as S3 clients send it: in the header
//! `Authorization`, or in the URL (`X-Amz-…`).
//!
//! The signature is over the method, the path, the query, the headers that the
//! client names, and the SHA-256 of the body. The client can leave the body out
//! (`UNSIGNED-PAYLOAD`, and always in a URL), or send it in pieces
//! (`STREAMING-…`, the content encoding `aws-chunked`) that are signed one
//! after the other. The checksum after such pieces is not calculated again.
//!
//! `Host` and every `x-amz-` header of the request have to be among the signed
//! ones. The time may be 15 minutes away, and a URL is good for at most 7 days.

use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, Uri};
use chrono::{DateTime, Duration, NaiveDateTime, Utc};
use ring::{digest, hmac};

const ALGORITHM: &str = "AWS4-HMAC-SHA256";
const UNSIGNED: &str = "UNSIGNED-PAYLOAD";
const PIECES: &str = "STREAMING-AWS4-HMAC-SHA256-PAYLOAD";
const PIECES_AND_TRAILER: &str = "STREAMING-AWS4-HMAC-SHA256-PAYLOAD-TRAILER";
const UNSIGNED_PIECES: &str = "STREAMING-UNSIGNED-PAYLOAD-TRAILER";

/// The parameters of a signed URL.
const IN_URL: [&str; 6] = [
    "X-Amz-Algorithm",
    "X-Amz-Credential",
    "X-Amz-Date",
    "X-Amz-Expires",
    "X-Amz-SignedHeaders",
    "X-Amz-Signature",
];
const LONGEST_URL: i64 = 7 * 24 * 60 * 60;

/// Why a request is refused: the status, and the code and text of S3 for it.
#[derive(Debug, Clone, Copy)]
pub struct Refusal(pub StatusCode, pub &'static str, pub &'static str);

const fn unreadable(text: &'static str) -> Refusal {
    Refusal(StatusCode::BAD_REQUEST, "InvalidRequest", text)
}

const fn forbidden(code: &'static str, text: &'static str) -> Refusal {
    Refusal(StatusCode::FORBIDDEN, code, text)
}

const MISMATCH: Refusal = forbidden(
    "SignatureDoesNotMatch",
    "the signature does not fit the request and the key",
);

/// The name and value of each parameter, decoded.
pub type Pairs = Vec<(String, String)>;

pub fn pairs_of(uri: &Uri) -> Result<Pairs, Refusal> {
    let query = uri.query().unwrap_or_default();
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            Some((decoded(name, true)?, decoded(value, true)?))
        })
        .collect::<Option<Pairs>>()
        .ok_or(unreadable("the query cannot be read"))
}

/// Undoes the percent encoding. A `+` in a query is a blank, as it is for the
/// handlers.
pub fn decoded(text: &str, plus_is_blank: bool) -> Option<String> {
    let mut bytes = text.bytes();
    let mut result = Vec::with_capacity(text.len());
    while let Some(byte) = bytes.next() {
        result.push(match byte {
            b'%' => {
                let high = char::from(bytes.next()?).to_digit(16)?;
                let low = char::from(bytes.next()?).to_digit(16)?;
                u8::try_from(high * 16 + low).ok()?
            }
            b'+' if plus_is_blank => b' ',
            byte => byte,
        });
    }
    String::from_utf8(result).ok()
}

fn encoded(text: &str, keep_slash: bool) -> String {
    let mut result = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                result.push(char::from(byte));
            }
            b'/' if keep_slash => result.push('/'),
            byte => result.push_str(&format!("%{byte:02X}")),
        }
    }
    result
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(digest::digest(&digest::SHA256, bytes))
}

/// Whether the request has a signature in `Authorization`.
pub fn is_in_header(headers: &HeaderMap) -> bool {
    let header = headers.get("authorization");
    let header = header.and_then(|value| value.to_str().ok());
    header.is_some_and(|value| value.split([' ', ',']).next() == Some(ALGORITHM))
}

/// Whether the URL has a part of a signature.
pub fn is_in_url(pairs: &Pairs) -> bool {
    pairs
        .iter()
        .any(|(name, _)| IN_URL.contains(&name.as_str()))
}

/// What a client says about its signature.
struct Claim {
    access_key: String,
    /// `day/region/s3/aws4_request`
    scope: String,
    time: DateTime<Utc>,
    signed_headers: Vec<String>,
    signature: Vec<u8>,
}

impl Claim {
    fn read(
        credential: &str,
        date: &str,
        signed_headers: &str,
        signature: &str,
    ) -> Result<Self, Refusal> {
        let (access_key, scope) = credential
            .split_once('/')
            .ok_or(unreadable("the credential cannot be read"))?;
        let time = NaiveDateTime::parse_from_str(date, "%Y%m%dT%H%M%SZ")
            .map_err(|_| unreadable("the date is not like 20260102T030405Z"))?
            .and_utc();
        let parts: Vec<&str> = scope.split('/').collect();
        let day = time.format("%Y%m%d").to_string();
        match parts[..] {
            [of, region, "s3", "aws4_request"] if of == day && !region.is_empty() => {}
            _ => return Err(unreadable("the credential is not one for S3 and this day")),
        }
        Ok(Self {
            access_key: access_key.to_owned(),
            scope: scope.to_owned(),
            time,
            signed_headers: signed_headers.split(';').map(str::to_owned).collect(),
            signature: hex::decode(signature)
                .map_err(|_| unreadable("the signature is not hexadecimal"))?,
        })
    }

    /// From `Authorization` and `x-amz-date`.
    fn of_header(headers: &HeaderMap) -> Result<Self, Refusal> {
        let header = text_of(headers, "authorization")?;
        let rest = header
            .strip_prefix(ALGORITHM)
            .ok_or(unreadable("Authorization cannot be read"))?;
        let (mut credential, mut names, mut signature) = (None, None, None);
        for part in rest.split(',') {
            let (name, value) = part
                .trim()
                .split_once('=')
                .ok_or(unreadable("Authorization cannot be read"))?;
            let place = match name {
                "Credential" => &mut credential,
                "SignedHeaders" => &mut names,
                "Signature" => &mut signature,
                _ => return Err(unreadable("Authorization has an unknown part")),
            };
            if place.replace(value).is_some() {
                return Err(unreadable("Authorization has a part twice"));
            }
        }
        let (Some(credential), Some(names), Some(signature)) = (credential, names, signature)
        else {
            return Err(unreadable("Authorization lacks a part"));
        };
        let claim = Self::read(
            credential,
            text_of(headers, "x-amz-date")?,
            names,
            signature,
        )?;
        let away = Utc::now() - claim.time;
        if away.abs() > Duration::minutes(15) {
            return Err(forbidden(
                "RequestTimeTooSkewed",
                "the time of the request is more than 15 minutes away",
            ));
        }
        Ok(claim)
    }

    /// From the parameters of the URL.
    fn of_url(pairs: &Pairs) -> Result<Self, Refusal> {
        let mut values = [""; IN_URL.len()];
        for (value, wanted) in values.iter_mut().zip(IN_URL) {
            let mut given = pairs.iter().filter(|(name, _)| name == wanted);
            let (Some((_, one)), None) = (given.next(), given.next()) else {
                return Err(Refusal(
                    StatusCode::BAD_REQUEST,
                    "AuthorizationQueryParametersError",
                    "a signed URL has each of X-Amz-Algorithm, -Credential, -Date, -Expires, \
                     -SignedHeaders and -Signature once",
                ));
            };
            *value = one;
        }
        let [algorithm, credential, date, expires, names, signature] = values;
        if algorithm != ALGORITHM {
            return Err(unreadable("X-Amz-Algorithm is not AWS4-HMAC-SHA256"));
        }
        let expires = expires.parse::<i64>().ok();
        let expires = expires
            .filter(|seconds| (1..=LONGEST_URL).contains(seconds))
            .ok_or(unreadable("X-Amz-Expires is between 1 and 604800"))?;
        let claim = Self::read(credential, date, names, signature)?;
        let age = Utc::now() - claim.time;
        if age < -Duration::minutes(15) || age >= Duration::seconds(expires) {
            return Err(forbidden(
                "AccessDenied",
                "the URL is not good at this time",
            ));
        }
        Ok(claim)
    }

    /// The signature of `text` with the key of the scope.
    fn sign(&self, secret: &[u8]) -> hmac::Key {
        let mut key = [b"AWS4", secret].concat();
        for part in self.scope.split('/') {
            let by = hmac::Key::new(hmac::HMAC_SHA256, &key);
            key = hmac::sign(&by, part.as_bytes()).as_ref().to_vec();
        }
        hmac::Key::new(hmac::HMAC_SHA256, &key)
    }

    fn date(&self) -> String {
        self.time.format("%Y%m%dT%H%M%SZ").to_string()
    }
}

fn text_of<'a>(headers: &'a HeaderMap, name: &str) -> Result<&'a str, Refusal> {
    let mut values = headers.get_all(name).iter();
    match (values.next().map(|value| value.to_str()), values.next()) {
        (Some(Ok(value)), None) => Ok(value.trim()),
        _ => Err(unreadable(
            "Authorization, x-amz-date and x-amz-content-sha256 are there once each",
        )),
    }
}

/// `name:value` and a new line for each signed header.
fn header_lines(parts: &Parts, uri: &Uri, names: &[String]) -> Result<String, Refusal> {
    if !names.is_sorted() || !names.iter().any(|name| name == "host") {
        return Err(unreadable("SignedHeaders is a sorted list with host in it"));
    }
    for name in parts.headers.keys() {
        if name.as_str().starts_with("x-amz-") && !names.iter().any(|one| one == name.as_str()) {
            return Err(forbidden(
                "AccessDenied",
                "there are x-amz- headers in the request that are not signed",
            ));
        }
    }
    let mut lines = String::new();
    for name in names {
        let mut values = Vec::new();
        for value in parts.headers.get_all(name.as_str()) {
            let value = value.to_str().map_err(|_| MISMATCH)?;
            values.push(value.split_whitespace().collect::<Vec<_>>().join(" "));
        }
        if values.is_empty() {
            // HTTP/2 has the host in the URL.
            let host = uri.authority().filter(|_| name == "host").ok_or(MISMATCH)?;
            values.push(host.to_string());
        }
        lines.push_str(&format!("{name}:{}\n", values.join(",")));
    }
    Ok(lines)
}

/// What is left to do with the body of a request whose signature is good.
pub enum Payload {
    /// It is not in the signature.
    Unsigned,
    /// It has this SHA-256, as text.
    Sha256(String),
    /// It is sent in pieces.
    Pieces(Pieces),
}

/// A body in pieces.
pub struct Pieces {
    /// None if the pieces are not signed.
    signed: Option<SignedPieces>,
    has_trailer: bool,
    length: usize,
}

struct SignedPieces {
    key: hmac::Key,
    /// The date and the scope.
    middle: String,
    /// The signature before the first piece.
    first: Vec<u8>,
}

/// Checks the signature of a request. `uri` is the URL as the client sent it.
pub fn check(
    parts: &Parts,
    uri: &Uri,
    pairs: &Pairs,
    access_key: &str,
    secret: &[u8],
) -> Result<Payload, Refusal> {
    let in_url = is_in_url(pairs);
    let (claim, payload) = if in_url {
        (Claim::of_url(pairs)?, UNSIGNED)
    } else {
        let payload = text_of(&parts.headers, "x-amz-content-sha256")?;
        (Claim::of_header(&parts.headers)?, payload)
    };
    if claim.access_key != access_key {
        return Err(forbidden(
            "InvalidAccessKeyId",
            "there is no such access key",
        ));
    }

    let path = decoded(uri.path(), false).ok_or(unreadable("the path cannot be read"))?;
    let mut query: Vec<(String, String)> = pairs
        .iter()
        .filter(|(name, _)| !in_url || name != "X-Amz-Signature")
        .map(|(name, value)| (encoded(name, false), encoded(value, false)))
        .collect();
    query.sort();
    let query: Vec<String> = query
        .into_iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect();
    let request = format!(
        "{}\n{}\n{}\n{}\n{}\n{payload}",
        parts.method,
        encoded(&path, true),
        query.join("&"),
        header_lines(parts, uri, &claim.signed_headers)?,
        claim.signed_headers.join(";"),
    );
    let middle = format!("{}\n{}", claim.date(), claim.scope);
    let text = format!("{ALGORITHM}\n{middle}\n{}", sha256(request.as_bytes()));
    let key = claim.sign(secret);
    hmac::verify(&key, text.as_bytes(), &claim.signature).map_err(|_| MISMATCH)?;

    let is_signed = match payload {
        UNSIGNED => return Ok(Payload::Unsigned),
        PIECES | PIECES_AND_TRAILER => true,
        UNSIGNED_PIECES => false,
        hash if hash.len() == 64 => return Ok(Payload::Sha256(hash.to_owned())),
        _ => return Err(unreadable("x-amz-content-sha256 cannot be read")),
    };
    let length = text_of(&parts.headers, "x-amz-decoded-content-length")
        .ok()
        .and_then(|length| length.parse().ok())
        .ok_or(unreadable("x-amz-decoded-content-length is missing"))?;
    Ok(Payload::Pieces(Pieces {
        signed: is_signed.then_some(SignedPieces {
            key,
            middle,
            first: claim.signature,
        }),
        has_trailer: payload != PIECES,
        length,
    }))
}

/// Whether the body has the SHA-256 that was signed.
pub fn check_hash(body: &[u8], hash: &str) -> Result<(), Refusal> {
    if sha256(body) == hash {
        Ok(())
    } else {
        Err(Refusal(
            StatusCode::BAD_REQUEST,
            "XAmzContentSHA256Mismatch",
            "the body does not have the SHA-256 of x-amz-content-sha256",
        ))
    }
}

/// Takes the line up to `\r\n` off the front of `rest`.
fn line<'a>(rest: &mut &'a [u8]) -> Result<&'a str, Refusal> {
    let end = rest.windows(2).position(|two| two == b"\r\n");
    let end = end.ok_or(BROKEN)?;
    let line = std::str::from_utf8(&rest[..end]).map_err(|_| BROKEN)?;
    *rest = &rest[end + 2..];
    Ok(line)
}

const BROKEN: Refusal = Refusal(
    StatusCode::BAD_REQUEST,
    "IncompleteBody",
    "the pieces of the body cannot be read or are not all there",
);

impl Pieces {
    /// Puts the body together, if every piece has its signature.
    pub fn join(self, mut rest: &[u8]) -> Result<Vec<u8>, Refusal> {
        let mut body = Vec::new();
        let mut previous = self
            .signed
            .as_ref()
            .map(|signed| hex::encode(&signed.first));
        // The text of a signature: what comes before, and the hash of `new`.
        let mut check = |kind: &str, new: String, signature: Option<&str>| {
            let (Some(signed), Some(before)) = (&self.signed, &mut previous) else {
                return if signature.is_none() {
                    Ok(())
                } else {
                    Err(BROKEN)
                };
            };
            let signature = signature.ok_or(BROKEN)?;
            let text = format!("{ALGORITHM}-{kind}\n{}\n{before}\n{new}", signed.middle);
            let bytes = hex::decode(signature).map_err(|_| BROKEN)?;
            hmac::verify(&signed.key, text.as_bytes(), &bytes).map_err(|_| MISMATCH)?;
            *before = signature.to_owned();
            Ok(())
        };
        loop {
            let header = line(&mut rest)?;
            let (size, signature) = match header.split_once(';') {
                None => (header, None),
                Some((size, extension)) => {
                    let signature = extension.strip_prefix("chunk-signature=");
                    (size, Some(signature.ok_or(BROKEN)?))
                }
            };
            let size = usize::from_str_radix(size, 16).map_err(|_| BROKEN)?;
            let (piece, after) = rest.split_at_checked(size).ok_or(BROKEN)?;
            check(
                "PAYLOAD",
                format!("{}\n{}", sha256(b""), sha256(piece)),
                signature,
            )?;
            if size == 0 {
                break;
            }
            body.extend_from_slice(piece);
            rest = after.strip_prefix(b"\r\n").ok_or(BROKEN)?;
        }
        if self.has_trailer {
            let mut trailers = String::new();
            let mut signature = None;
            loop {
                let line = line(&mut rest)?;
                if line.is_empty() {
                    break;
                }
                let (name, value) = line.split_once(':').ok_or(BROKEN)?;
                if name == "x-amz-trailer-signature" {
                    signature = Some(value);
                } else {
                    let name = name.to_ascii_lowercase();
                    trailers.push_str(&format!("{name}:{}\n", value.trim()));
                }
            }
            check("TRAILER", sha256(trailers.as_bytes()), signature)?;
        } else if !line(&mut rest)?.is_empty() {
            return Err(BROKEN);
        }
        if !rest.is_empty() || body.len() != self.length {
            return Err(BROKEN);
        }
        Ok(body)
    }
}
