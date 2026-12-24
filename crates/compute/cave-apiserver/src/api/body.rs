// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! From the body of a request to the object that is stored.
//!
//! There is one way, for the routes ([`super::serve`]) and for whoever decides
//! about a request by the object in it ([`crate::access`]): so both see the
//! same.

use super::json::{fields, text};
use super::kinds::Kind;
use super::refusal::Refusal;
use super::schema::root;
use super::validate::Errors;
use super::{decode, defaults, json, protobuf};
use axum::http::{header, HeaderMap, HeaderValue};
use axum::response::Response;
use serde_json::Value;

type Result<T> = std::result::Result<T, Refusal>;

/// The forms of a body.
pub const FORMS: &str = "application/json, application/yaml, application/vnd.kubernetes.protobuf";

/// The names of a type: its group, version and kind, and that in the schema.
pub type Names = (&'static str, &'static str, &'static str, &'static str);

/// How unknown fields are treated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Validation {
    Ignore,
    Warn,
    Strict,
}

/// The type that a request says its body has, without parameters.
pub fn content_type(headers: &HeaderMap) -> &str {
    let value = headers.get(header::CONTENT_TYPE);
    let value = value.and_then(|value| value.to_str().ok());
    let value = value.unwrap_or_default().split(';').next();
    value.unwrap_or_default().trim()
}

/// The JSON of a body, and the fields that are in it twice. `kind` is what it
/// should be, and `object` the type of that.
pub fn parse(form: &str, body: &[u8], kind: &str, object: &str) -> Result<(Value, Vec<String>)> {
    match form {
        "" | "application/json" => json::parse(body).map_err(|e| {
            Refusal::bad_request(format!(
                "the object provided is unrecognized (must be of type {kind}): couldn't get \
                 version/kind; json parse error: {e}"
            ))
        }),
        "application/yaml" => json::parse_yaml(body)
            .map(|value| (decode::plain_scalars(value, &root(object)), Vec::new()))
            .map_err(|e| Refusal::bad_request(format!("error converting YAML to JSON: {e}"))),
        "application/vnd.kubernetes.protobuf" => protobuf::read(body, object)
            .map(|value| (value, Vec::new()))
            .map_err(Refusal::bad_request),
        _ => Err(Refusal::unsupported_body(FORMS)),
    }
}

fn warnings(fields: &[String], twice: &[String]) -> Vec<String> {
    let unknown = fields
        .iter()
        .map(|field| format!("unknown field {field:?}"));
    let twice = twice
        .iter()
        .map(|field| format!("duplicate field {field:?}"));
    unknown.chain(twice).collect()
}

/// Adds warnings to an answer. All of them together have a length that the
/// client can read (`endpoints/filters/warning.go`).
pub fn with_warnings(mut response: Response, warnings: &[String]) -> Response {
    const MOST: usize = 4 * 1024;
    let mut left = MOST;
    for warning in warnings {
        let quoted = warning.replace('\\', "\\\\").replace('"', "\\\"");
        let warning = format!("299 - \"{quoted}\"");
        left = match left.checked_sub(warning.len()) {
            Some(left) => left,
            None => return response,
        };
        if let Ok(value) = HeaderValue::from_str(&warning) {
            response.headers_mut().append(header::WARNING, value);
        }
    }
    response
}

/// Decodes an object of the type with these names: what the fields are, and
/// what the client is to be warned of.
pub fn decode(
    sent: Value,
    twice: Vec<String>,
    (group, version, kind, object): Names,
    validation: Validation,
) -> Result<(Value, Vec<String>)> {
    let expected = if group.is_empty() {
        version.to_string()
    } else {
        format!("{group}/{version}")
    };
    let refused = |version: &str, why: String| {
        Refusal::bad_request(format!(
            "{kind} in version {version:?} cannot be handled as a {kind}: {why}"
        ))
    };
    if !sent.is_object() {
        return Err(Refusal::bad_request("the object provided is unrecognized"));
    }
    let (sent_version, sent_kind) = (text(&sent, &["apiVersion"]), text(&sent, &["kind"]));
    if !sent_version.is_empty() && sent_version != expected {
        let version = sent_version.rsplit('/').next().unwrap_or_default();
        let why = format!("no kind {kind:?} is registered for version {sent_version:?}");
        return Err(refused(version, why));
    }
    if !sent_kind.is_empty() && sent_kind != kind {
        return Err(Refusal::bad_request(format!(
            "{sent_kind} in version {version:?} cannot be handled as a {kind}: it is no {kind}"
        )));
    }
    let node = root(object);
    let mut unknown = Vec::new();
    let mut decoded =
        decode::decode(sent, &node, &mut unknown).map_err(|why| refused(version, why))?;
    let found = warnings(&unknown, &twice);
    if validation == Validation::Strict && !found.is_empty() {
        return Err(refused(
            version,
            format!("strict decoding error: {}", found.join(", ")),
        ));
    }
    let fields = fields(&mut decoded);
    fields.insert("apiVersion".into(), expected.into());
    fields.insert("kind".into(), kind.into());
    decode::normalise(&mut decoded, &node);
    Ok((
        decoded,
        if validation == Validation::Warn {
            found
        } else {
            Vec::new()
        },
    ))
}

/// Decodes an object of a kind that is stored, with its defaults.
pub fn decode_own(
    sent: Value,
    twice: Vec<String>,
    kind: &Kind,
    validation: Validation,
) -> Result<(Value, Vec<String>)> {
    let names = (kind.group, kind.version, kind.kind, kind.object);
    let version = text(&sent, &["metadata", "resourceVersion"]);
    if !version.is_empty() && version.parse::<u64>().is_err() {
        let mut errors = Errors::default();
        let why = "strconv.ParseUint: parsing: invalid syntax";
        errors.invalid("metadata.resourceVersion", &version.into(), why);
        let name = text(&sent, &["metadata", "name"]);
        return Err(Refusal::invalid(kind, name, errors));
    }
    let (mut object, warnings) = decode(sent, twice, names, validation)?;
    with_defaults(&mut object, kind);
    Ok((object, warnings))
}

pub fn with_defaults(object: &mut Value, kind: &Kind) {
    defaults::set_defaults(object, kind);
    decode::normalise(object, &root(kind.object));
}

/// The object of a kind in a body, as the routes store it.
pub fn object(form: &str, body: &[u8], kind: &Kind) -> Result<Value> {
    let (sent, twice) = parse(form, body, kind.kind, kind.object)?;
    Ok(decode_own(sent, twice, kind, Validation::Ignore)?.0)
}
