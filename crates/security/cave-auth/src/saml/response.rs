// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `<samlp:Response>` + `<saml:Assertion>` — the IdP → SP message
//! that carries the authenticated subject and any attribute
//! statements.
//!
//! Mirrors `org.keycloak.saml.processing.core.parsers.saml.SAMLParser`
//! + `org.keycloak.saml.processing.core.saml.v2.writers.SAMLResponseWriter`
//! from upstream `saml-core`.

use std::collections::BTreeMap;
use std::io::Cursor;

use chrono::{DateTime, Utc};
use quick_xml::events::{BytesEnd, BytesStart, BytesText, Event};
use quick_xml::writer::Writer;
use uuid::Uuid;

use super::xml_elements::{Element, ElementWalk, Step};
use super::{NameIdFormat, SamlError, SamlSubject, ns};

/// The two `<samlp:StatusCode>` values cave-auth ever emits. Real
/// SAML has more, but Keycloak in practice only differentiates
/// `Success` and "anything else".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusCode {
    Success,
    Responder,
}

impl StatusCode {
    pub fn as_urn(self) -> &'static str {
        match self {
            StatusCode::Success => "urn:oasis:names:tc:SAML:2.0:status:Success",
            StatusCode::Responder => "urn:oasis:names:tc:SAML:2.0:status:Responder",
        }
    }

    pub fn from_urn(s: &str) -> Option<Self> {
        match s {
            "urn:oasis:names:tc:SAML:2.0:status:Success" => Some(StatusCode::Success),
            "urn:oasis:names:tc:SAML:2.0:status:Responder" => Some(StatusCode::Responder),
            _ => None,
        }
    }
}

/// A SAML 2.0 Assertion. One Response wraps exactly one Assertion;
/// cave-auth doesn't emit (or accept) multi-Assertion responses
/// because no production IdP does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assertion {
    pub id: String,
    pub issue_instant: DateTime<Utc>,
    pub issuer: String,
    pub subject_name_id: String,
    pub subject_name_id_format: NameIdFormat,
    /// `NotBefore` — earliest moment the Assertion may be used.
    pub not_before: DateTime<Utc>,
    /// `NotOnOrAfter` — first moment the Assertion is stale.
    pub not_on_or_after: DateTime<Utc>,
    /// `Audience` URIs that may consume this Assertion (the SP
    /// entity ID, usually). Multi-value to match the spec but
    /// almost always single.
    pub audiences: Vec<String>,
    /// AttributeStatement → flattened multi-value map.
    pub attributes: BTreeMap<String, Vec<String>>,
    /// AuthnStatement `SessionIndex` — opaque IdP session ref.
    pub session_index: Option<String>,
}

/// A SAML 2.0 Response wrapping an Assertion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub id: String,
    pub issue_instant: DateTime<Utc>,
    pub destination: String,
    pub in_response_to: Option<String>,
    pub issuer: String,
    pub status: StatusCode,
    pub assertion: Option<Assertion>,
}

impl Assertion {
    /// Builder helper — fresh ID, `IssueInstant = now`, validity
    /// window of `[now - 30s, now + 5min]` (matches Keycloak's
    /// default clock-skew tolerance).
    pub fn new(issuer: impl Into<String>, subject: impl Into<String>) -> Self {
        let now = Utc::now();
        Self {
            id: format!("_{}", Uuid::new_v4().simple()),
            issue_instant: now,
            issuer: issuer.into(),
            subject_name_id: subject.into(),
            subject_name_id_format: NameIdFormat::EmailAddress,
            not_before: now - chrono::Duration::seconds(30),
            not_on_or_after: now + chrono::Duration::minutes(5),
            audiences: Vec::new(),
            attributes: BTreeMap::new(),
            session_index: None,
        }
    }

    pub fn with_audience(mut self, aud: impl Into<String>) -> Self {
        self.audiences.push(aud.into());
        self
    }

    pub fn with_attribute(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.attributes
            .entry(name.into())
            .or_default()
            .push(value.into());
        self
    }

    /// Validity-window check at instant `now`. Includes a 30s
    /// clock-skew tolerance that matches Keycloak's
    /// `ASSERTION_SKEW_TIME_SEC = 30` default.
    pub fn is_time_valid(&self, now: DateTime<Utc>) -> bool {
        let skew = chrono::Duration::seconds(30);
        now + skew >= self.not_before && now < self.not_on_or_after + skew
    }
}

impl Response {
    /// New success Response wrapping the given Assertion.
    pub fn success(
        issuer: impl Into<String>,
        destination: impl Into<String>,
        in_response_to: Option<String>,
        assertion: Assertion,
    ) -> Self {
        Self {
            id: format!("_{}", Uuid::new_v4().simple()),
            issue_instant: Utc::now(),
            destination: destination.into(),
            in_response_to,
            issuer: issuer.into(),
            status: StatusCode::Success,
            assertion: Some(assertion),
        }
    }

    pub fn to_xml(&self) -> Result<Vec<u8>, SamlError> {
        let mut buf = Cursor::new(Vec::new());
        let mut w = Writer::new(&mut buf);
        write_response(&mut w, self)?;
        Ok(buf.into_inner())
    }

    pub fn from_xml(bytes: &[u8]) -> Result<Self, SamlError> {
        parse_response(bytes)
    }

    /// Promote a verified Response to a [`SamlSubject`] —
    /// the data the auth_middleware layer actually consumes.
    /// Returns `Err` if status isn't `Success` or no Assertion.
    pub fn into_subject(self) -> Result<SamlSubject, SamlError> {
        if self.status != StatusCode::Success {
            return Err(SamlError::Other(format!(
                "Response status is not Success: {}",
                self.status.as_urn()
            )));
        }
        let a = self
            .assertion
            .ok_or_else(|| SamlError::MissingField("Assertion".into()))?;
        Ok(SamlSubject {
            name_id: a.subject_name_id,
            name_id_format: a.subject_name_id_format,
            issuer: a.issuer,
            attributes: a.attributes,
            session_index: a.session_index,
        })
    }
}

// ── Writer ───────────────────────────────────────────────────────────────────

fn write_response<W: std::io::Write>(w: &mut Writer<W>, r: &Response) -> Result<(), SamlError> {
    let issue_instant = r
        .issue_instant
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);

    let mut root = BytesStart::new("samlp:Response");
    root.push_attribute(("xmlns:samlp", ns::SAML_PROTOCOL));
    root.push_attribute(("xmlns:saml", ns::SAML_ASSERTION));
    root.push_attribute(("ID", r.id.as_str()));
    root.push_attribute(("Version", "2.0"));
    root.push_attribute(("IssueInstant", issue_instant.as_str()));
    root.push_attribute(("Destination", r.destination.as_str()));
    if let Some(irt) = &r.in_response_to {
        root.push_attribute(("InResponseTo", irt.as_str()));
    }
    w.write_event(Event::Start(root)).map_err(io_err)?;

    w.write_event(Event::Start(BytesStart::new("saml:Issuer")))
        .map_err(io_err)?;
    w.write_event(Event::Text(BytesText::new(&r.issuer)))
        .map_err(io_err)?;
    w.write_event(Event::End(BytesEnd::new("saml:Issuer")))
        .map_err(io_err)?;

    w.write_event(Event::Start(BytesStart::new("samlp:Status")))
        .map_err(io_err)?;
    let mut code = BytesStart::new("samlp:StatusCode");
    code.push_attribute(("Value", r.status.as_urn()));
    w.write_event(Event::Empty(code)).map_err(io_err)?;
    w.write_event(Event::End(BytesEnd::new("samlp:Status")))
        .map_err(io_err)?;

    if let Some(a) = &r.assertion {
        write_assertion(w, a)?;
    }

    w.write_event(Event::End(BytesEnd::new("samlp:Response")))
        .map_err(io_err)?;
    Ok(())
}

fn write_assertion<W: std::io::Write>(w: &mut Writer<W>, a: &Assertion) -> Result<(), SamlError> {
    let issue_instant = a
        .issue_instant
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let not_before = a
        .not_before
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let not_after = a
        .not_on_or_after
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);

    let mut root = BytesStart::new("saml:Assertion");
    root.push_attribute(("ID", a.id.as_str()));
    root.push_attribute(("Version", "2.0"));
    root.push_attribute(("IssueInstant", issue_instant.as_str()));
    w.write_event(Event::Start(root)).map_err(io_err)?;

    w.write_event(Event::Start(BytesStart::new("saml:Issuer")))
        .map_err(io_err)?;
    w.write_event(Event::Text(BytesText::new(&a.issuer)))
        .map_err(io_err)?;
    w.write_event(Event::End(BytesEnd::new("saml:Issuer")))
        .map_err(io_err)?;

    w.write_event(Event::Start(BytesStart::new("saml:Subject")))
        .map_err(io_err)?;
    let mut nid = BytesStart::new("saml:NameID");
    nid.push_attribute(("Format", a.subject_name_id_format.as_urn()));
    w.write_event(Event::Start(nid)).map_err(io_err)?;
    w.write_event(Event::Text(BytesText::new(&a.subject_name_id)))
        .map_err(io_err)?;
    w.write_event(Event::End(BytesEnd::new("saml:NameID")))
        .map_err(io_err)?;
    w.write_event(Event::End(BytesEnd::new("saml:Subject")))
        .map_err(io_err)?;

    let mut cond = BytesStart::new("saml:Conditions");
    cond.push_attribute(("NotBefore", not_before.as_str()));
    cond.push_attribute(("NotOnOrAfter", not_after.as_str()));
    if a.audiences.is_empty() {
        w.write_event(Event::Empty(cond)).map_err(io_err)?;
    } else {
        w.write_event(Event::Start(cond)).map_err(io_err)?;
        w.write_event(Event::Start(BytesStart::new("saml:AudienceRestriction")))
            .map_err(io_err)?;
        for aud in &a.audiences {
            w.write_event(Event::Start(BytesStart::new("saml:Audience")))
                .map_err(io_err)?;
            w.write_event(Event::Text(BytesText::new(aud)))
                .map_err(io_err)?;
            w.write_event(Event::End(BytesEnd::new("saml:Audience")))
                .map_err(io_err)?;
        }
        w.write_event(Event::End(BytesEnd::new("saml:AudienceRestriction")))
            .map_err(io_err)?;
        w.write_event(Event::End(BytesEnd::new("saml:Conditions")))
            .map_err(io_err)?;
    }

    let mut authn = BytesStart::new("saml:AuthnStatement");
    authn.push_attribute(("AuthnInstant", issue_instant.as_str()));
    if let Some(idx) = &a.session_index {
        authn.push_attribute(("SessionIndex", idx.as_str()));
    }
    w.write_event(Event::Start(authn)).map_err(io_err)?;
    w.write_event(Event::Start(BytesStart::new("saml:AuthnContext")))
        .map_err(io_err)?;
    w.write_event(Event::Start(BytesStart::new("saml:AuthnContextClassRef")))
        .map_err(io_err)?;
    w.write_event(Event::Text(BytesText::new(
        "urn:oasis:names:tc:SAML:2.0:ac:classes:PasswordProtectedTransport",
    )))
    .map_err(io_err)?;
    w.write_event(Event::End(BytesEnd::new("saml:AuthnContextClassRef")))
        .map_err(io_err)?;
    w.write_event(Event::End(BytesEnd::new("saml:AuthnContext")))
        .map_err(io_err)?;
    w.write_event(Event::End(BytesEnd::new("saml:AuthnStatement")))
        .map_err(io_err)?;

    if !a.attributes.is_empty() {
        w.write_event(Event::Start(BytesStart::new("saml:AttributeStatement")))
            .map_err(io_err)?;
        for (name, values) in &a.attributes {
            let mut attr = BytesStart::new("saml:Attribute");
            attr.push_attribute(("Name", name.as_str()));
            w.write_event(Event::Start(attr)).map_err(io_err)?;
            for v in values {
                w.write_event(Event::Start(BytesStart::new("saml:AttributeValue")))
                    .map_err(io_err)?;
                w.write_event(Event::Text(BytesText::new(v)))
                    .map_err(io_err)?;
                w.write_event(Event::End(BytesEnd::new("saml:AttributeValue")))
                    .map_err(io_err)?;
            }
            w.write_event(Event::End(BytesEnd::new("saml:Attribute")))
                .map_err(io_err)?;
        }
        w.write_event(Event::End(BytesEnd::new("saml:AttributeStatement")))
            .map_err(io_err)?;
    }

    w.write_event(Event::End(BytesEnd::new("saml:Assertion")))
        .map_err(io_err)?;
    Ok(())
}

// ── Parser ───────────────────────────────────────────────────────────────────
//
// Every value is read at the one position the SAML 2.0 schemas give it,
// counted from the root element:
//
//   Response                      @ID @IssueInstant @Destination @InResponseTo
//     Issuer                      text
//     Status
//       StatusCode                @Value
//     Assertion                   @ID @IssueInstant
//       Issuer                    text
//       Subject
//         NameID                  @Format, text
//       Conditions                @NotBefore @NotOnOrAfter
//         AudienceRestriction
//           Audience              text
//       AuthnStatement            @SessionIndex
//       AttributeStatement
//         Attribute               @Name
//           AttributeValue        text
//
// `Response`, `Status` and `StatusCode` are elements of the protocol
// namespace, the others of the assertion namespace, whatever prefixes
// the document uses. The attributes are the ones without a prefix. Any
// other element is skipped with everything in it: `Extensions`,
// `Advice`, `Signature`, a `StatusCode` inside the `StatusCode`, an
// element of another namespace, one of the elements above at another
// place.
//
// The schemas allow `Issuer`, `Status`, `StatusCode`, `Subject`,
// `NameID` and `Conditions` once at their position; a second one is a
// parse error. A `Response` holds one `Assertion`: a second one is a
// parse error, and so is an `EncryptedAssertion`, which cannot be read.
// `AudienceRestriction`, `Audience`, `AuthnStatement`,
// `AttributeStatement`, `Attribute` and `AttributeValue` may repeat.
// The order of the children of an element is not checked.
//
// The `Assertion` is returned if it has an `ID`. Without one,
// `Response::assertion` is `None` and no other part of the `Assertion`
// is required.

/// Error text for a document whose root element is not
/// `<samlp:Response>`.
const ROOT_NOT_RESPONSE: &str = "the root element is not a SAML 2.0 Response";

/// Error text for an element behind the root element.
const ELEMENT_AFTER_ROOT: &str = "an element after the root element is not allowed";

/// Error text for `<saml:EncryptedAssertion>`. It is not decrypted, so
/// a Response that carries one cannot be returned as it is.
const ENCRYPTED_ASSERTION: &str = "an EncryptedAssertion element is not supported";

/// The elements the reader knows, by namespace name and local name.
#[derive(Clone, Copy)]
enum Known {
    Response,
    Status,
    StatusCode,
    Assertion,
    EncryptedAssertion,
    Issuer,
    Subject,
    NameId,
    Conditions,
    AudienceRestriction,
    Audience,
    AuthnStatement,
    AttributeStatement,
    Attribute,
    AttributeValue,
}

impl Known {
    fn of(element: &Element) -> Option<Self> {
        let known = match element.name() {
            (Some(ns::SAML_PROTOCOL), b"Response") => Self::Response,
            (Some(ns::SAML_PROTOCOL), b"Status") => Self::Status,
            (Some(ns::SAML_PROTOCOL), b"StatusCode") => Self::StatusCode,
            (Some(ns::SAML_ASSERTION), b"Assertion") => Self::Assertion,
            (Some(ns::SAML_ASSERTION), b"EncryptedAssertion") => Self::EncryptedAssertion,
            (Some(ns::SAML_ASSERTION), b"Issuer") => Self::Issuer,
            (Some(ns::SAML_ASSERTION), b"Subject") => Self::Subject,
            (Some(ns::SAML_ASSERTION), b"NameID") => Self::NameId,
            (Some(ns::SAML_ASSERTION), b"Conditions") => Self::Conditions,
            (Some(ns::SAML_ASSERTION), b"AudienceRestriction") => Self::AudienceRestriction,
            (Some(ns::SAML_ASSERTION), b"Audience") => Self::Audience,
            (Some(ns::SAML_ASSERTION), b"AuthnStatement") => Self::AuthnStatement,
            (Some(ns::SAML_ASSERTION), b"AttributeStatement") => Self::AttributeStatement,
            (Some(ns::SAML_ASSERTION), b"Attribute") => Self::Attribute,
            (Some(ns::SAML_ASSERTION), b"AttributeValue") => Self::AttributeValue,
            _ => return None,
        };
        Some(known)
    }
}

/// An element the reader is in: one whose child elements it reads.
#[derive(Clone, Copy)]
enum In {
    Response,
    Status,
    Assertion,
    Subject,
    Conditions,
    AudienceRestriction,
    AttributeStatement,
    Attribute,
}

/// The values of a document as it has them at their positions, before
/// any of them is checked or converted.
struct Found {
    response_id: Option<String>,
    response_issue: Option<String>,
    response_dest: Option<String>,
    response_in_response_to: Option<String>,
    response_issuer: Option<String>,
    status: StatusCode,
    assertion_id: Option<String>,
    assertion_issue: Option<String>,
    assertion_issuer: Option<String>,
    subject_name_id: Option<String>,
    subject_format: NameIdFormat,
    not_before: Option<String>,
    not_on_or_after: Option<String>,
    audiences: Vec<String>,
    attributes: BTreeMap<String, Vec<String>>,
    session_index: Option<String>,
}

fn parse_response(bytes: &[u8]) -> Result<Response, SamlError> {
    let Found {
        response_id,
        response_issue,
        response_dest,
        response_in_response_to,
        response_issuer,
        status,
        assertion_id,
        assertion_issue,
        assertion_issuer,
        subject_name_id,
        subject_format,
        not_before,
        not_on_or_after,
        audiences,
        attributes,
        session_index,
    } = find_values(bytes).map_err(SamlError::Parse)?;

    let response_id = response_id.ok_or_else(|| SamlError::MissingField("Response/ID".into()))?;
    let response_issue =
        response_issue.ok_or_else(|| SamlError::MissingField("Response/IssueInstant".into()))?;
    let response_dest =
        response_dest.ok_or_else(|| SamlError::MissingField("Response/Destination".into()))?;
    let response_issuer =
        response_issuer.ok_or_else(|| SamlError::MissingField("Response/Issuer".into()))?;

    let response_issue: DateTime<Utc> = DateTime::parse_from_rfc3339(&response_issue)
        .map_err(|e| SamlError::Parse(format!("Response/IssueInstant: {e}")))?
        .with_timezone(&Utc);

    let assertion = if let Some(aid) = assertion_id {
        let aissue = assertion_issue
            .ok_or_else(|| SamlError::MissingField("Assertion/IssueInstant".into()))?;
        let aissuer =
            assertion_issuer.ok_or_else(|| SamlError::MissingField("Assertion/Issuer".into()))?;
        let nid =
            subject_name_id.ok_or_else(|| SamlError::MissingField("Assertion/NameID".into()))?;
        let nb =
            not_before.ok_or_else(|| SamlError::MissingField("Conditions/NotBefore".into()))?;
        let noa = not_on_or_after
            .ok_or_else(|| SamlError::MissingField("Conditions/NotOnOrAfter".into()))?;
        Some(Assertion {
            id: aid,
            issue_instant: DateTime::parse_from_rfc3339(&aissue)
                .map_err(|e| SamlError::Parse(format!("Assertion/IssueInstant: {e}")))?
                .with_timezone(&Utc),
            issuer: aissuer,
            subject_name_id: nid,
            subject_name_id_format: subject_format,
            not_before: DateTime::parse_from_rfc3339(&nb)
                .map_err(|e| SamlError::Parse(format!("NotBefore: {e}")))?
                .with_timezone(&Utc),
            not_on_or_after: DateTime::parse_from_rfc3339(&noa)
                .map_err(|e| SamlError::Parse(format!("NotOnOrAfter: {e}")))?
                .with_timezone(&Utc),
            audiences,
            attributes,
            session_index,
        })
    } else {
        None
    };

    Ok(Response {
        id: response_id,
        issue_instant: response_issue,
        destination: response_dest,
        in_response_to: response_in_response_to,
        issuer: response_issuer,
        status,
        assertion,
    })
}

/// Walks the document and takes every value from its position. The
/// error is the text of the parse error.
fn find_values(bytes: &[u8]) -> Result<Found, String> {
    let mut found = Found {
        response_id: None,
        response_issue: None,
        response_dest: None,
        response_in_response_to: None,
        response_issuer: None,
        status: StatusCode::Responder,
        assertion_id: None,
        assertion_issue: None,
        assertion_issuer: None,
        subject_name_id: None,
        subject_format: NameIdFormat::Unspecified,
        not_before: None,
        not_on_or_after: None,
        audiences: Vec::new(),
        attributes: BTreeMap::new(),
        session_index: None,
    };

    let mut walk = ElementWalk::new(bytes);
    // The elements the reader is in, from the root down.
    let mut path: Vec<In> = Vec::new();
    let mut root_seen = false;
    // The positions that hold one element and have their element.
    let mut seen: Vec<&'static str> = Vec::new();
    // `Name` of the Attribute the reader is in.
    let mut current_attr: Option<String> = None;

    loop {
        let element = match walk.step()? {
            Step::End => break,
            Step::Close => {
                if let Some(In::Attribute) = path.pop() {
                    current_attr = None;
                }
                continue;
            }
            Step::Open(element) => element,
        };
        let attribute = |name: &str| element.attribute(name).map(str::to_owned);

        // Every arm enters the element (`path.push`), reads it as a
        // text value (`walk.text`) or skips it (`walk.skip`).
        match (path.last().copied(), Known::of(&element)) {
            (None, Some(Known::Response)) if !root_seen => {
                root_seen = true;
                found.response_id = attribute("ID");
                found.response_issue = attribute("IssueInstant");
                found.response_dest = attribute("Destination");
                found.response_in_response_to = attribute("InResponseTo");
                path.push(In::Response);
            }
            (None, _) => {
                let problem = if root_seen {
                    ELEMENT_AFTER_ROOT
                } else {
                    ROOT_NOT_RESPONSE
                };
                return Err(format!("xml: {problem}"));
            }

            (Some(In::Response), Some(Known::Issuer)) => {
                once(&mut seen, "Response/Issuer")?;
                found.response_issuer = walk.text()?;
            }
            (Some(In::Response), Some(Known::Status)) => {
                once(&mut seen, "Response/Status")?;
                path.push(In::Status);
            }
            (Some(In::Status), Some(Known::StatusCode)) => {
                once(&mut seen, "Status/StatusCode")?;
                if let Some(value) = element.attribute("Value") {
                    found.status = StatusCode::from_urn(value).unwrap_or(StatusCode::Responder);
                }
                // A StatusCode in this one is a second-level status.
                walk.skip()?;
            }
            (Some(In::Response), Some(Known::Assertion)) => {
                once(&mut seen, "Response/Assertion")?;
                found.assertion_id = attribute("ID");
                found.assertion_issue = attribute("IssueInstant");
                path.push(In::Assertion);
            }
            (Some(In::Response), Some(Known::EncryptedAssertion)) => {
                return Err(format!("xml: {ENCRYPTED_ASSERTION}"));
            }

            (Some(In::Assertion), Some(Known::Issuer)) => {
                once(&mut seen, "Assertion/Issuer")?;
                found.assertion_issuer = walk.text()?;
            }
            (Some(In::Assertion), Some(Known::Subject)) => {
                once(&mut seen, "Assertion/Subject")?;
                path.push(In::Subject);
            }
            (Some(In::Subject), Some(Known::NameId)) => {
                once(&mut seen, "Subject/NameID")?;
                if let Some(format) = element.attribute("Format") {
                    found.subject_format =
                        NameIdFormat::from_urn(format).unwrap_or(NameIdFormat::Unspecified);
                }
                found.subject_name_id = walk.text()?;
            }
            (Some(In::Assertion), Some(Known::Conditions)) => {
                once(&mut seen, "Assertion/Conditions")?;
                found.not_before = attribute("NotBefore");
                found.not_on_or_after = attribute("NotOnOrAfter");
                path.push(In::Conditions);
            }
            (Some(In::Conditions), Some(Known::AudienceRestriction)) => {
                path.push(In::AudienceRestriction);
            }
            (Some(In::AudienceRestriction), Some(Known::Audience)) => {
                if let Some(text) = walk.text()? {
                    found.audiences.push(text);
                }
            }
            (Some(In::Assertion), Some(Known::AuthnStatement)) => {
                if let Some(index) = attribute("SessionIndex") {
                    found.session_index = Some(index);
                }
                walk.skip()?;
            }
            (Some(In::Assertion), Some(Known::AttributeStatement)) => {
                path.push(In::AttributeStatement);
            }
            (Some(In::AttributeStatement), Some(Known::Attribute)) => {
                current_attr = attribute("Name");
                path.push(In::Attribute);
            }
            (Some(In::Attribute), Some(Known::AttributeValue)) => {
                let value = walk.text()?;
                if let (Some(text), Some(name)) = (value, &current_attr) {
                    found.attributes.entry(name.clone()).or_default().push(text);
                }
            }

            _ => walk.skip()?,
        }
    }

    Ok(found)
}

/// Notes the element at `position`, where the schema allows one.
fn once(seen: &mut Vec<&'static str>, position: &'static str) -> Result<(), String> {
    if seen.contains(&position) {
        return Err(format!("xml: more than one {position} element"));
    }
    seen.push(position);
    Ok(())
}

fn io_err(e: std::io::Error) -> SamlError {
    SamlError::Parse(format!("xml write: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_assertion() -> Assertion {
        Assertion::new("https://idp.example", "alice@example.com")
            .with_audience("https://sp.example")
            .with_attribute("email", "alice@example.com")
            .with_attribute("groups", "engineering")
            .with_attribute("groups", "platform")
    }

    #[test]
    fn assertion_new_sets_validity_window() {
        let a = Assertion::new("idp", "user");
        assert!(a.not_before < a.issue_instant);
        assert!(a.not_on_or_after > a.issue_instant);
    }

    #[test]
    fn time_valid_inside_window() {
        let a = sample_assertion();
        assert!(a.is_time_valid(Utc::now()));
    }

    #[test]
    fn time_invalid_before_not_before() {
        let mut a = sample_assertion();
        a.not_before = Utc::now() + chrono::Duration::hours(1);
        a.not_on_or_after = a.not_before + chrono::Duration::minutes(5);
        assert!(!a.is_time_valid(Utc::now()));
    }

    #[test]
    fn time_invalid_after_not_on_or_after() {
        let mut a = sample_assertion();
        a.not_before = Utc::now() - chrono::Duration::hours(2);
        a.not_on_or_after = Utc::now() - chrono::Duration::hours(1);
        assert!(!a.is_time_valid(Utc::now()));
    }

    #[test]
    fn response_xml_round_trips() {
        let a = sample_assertion();
        let r = Response::success(
            "https://idp.example",
            "https://sp.example/acs",
            Some("_req-1".to_string()),
            a,
        );
        let bytes = r.to_xml().unwrap();
        let parsed = Response::from_xml(&bytes).unwrap();
        assert_eq!(parsed.id, r.id);
        assert_eq!(parsed.destination, r.destination);
        assert_eq!(parsed.in_response_to.as_deref(), Some("_req-1"));
        assert_eq!(parsed.issuer, r.issuer);
        assert_eq!(parsed.status, StatusCode::Success);
        let pa = parsed.assertion.unwrap();
        assert_eq!(pa.subject_name_id, "alice@example.com");
        assert_eq!(pa.subject_name_id_format, NameIdFormat::EmailAddress);
        assert_eq!(pa.audiences, vec!["https://sp.example".to_string()]);
        assert_eq!(
            pa.attributes.get("groups").map(|v| v.as_slice()),
            Some(&["engineering".to_string(), "platform".to_string()][..])
        );
    }

    #[test]
    fn into_subject_extracts_payload() {
        let a = sample_assertion();
        let r = Response::success("idp", "dest", None, a);
        let s = r.into_subject().unwrap();
        assert_eq!(s.name_id, "alice@example.com");
        assert_eq!(s.issuer, "https://idp.example");
        assert_eq!(s.attributes.len(), 2);
    }

    #[test]
    fn into_subject_rejects_non_success() {
        let a = sample_assertion();
        let mut r = Response::success("idp", "dest", None, a);
        r.status = StatusCode::Responder;
        assert!(r.into_subject().is_err());
    }

    #[test]
    fn into_subject_rejects_missing_assertion() {
        let r = Response {
            id: "_r".into(),
            issue_instant: Utc::now(),
            destination: "d".into(),
            in_response_to: None,
            issuer: "i".into(),
            status: StatusCode::Success,
            assertion: None,
        };
        assert!(r.into_subject().is_err());
    }

    #[test]
    fn parser_rejects_malformed() {
        assert!(Response::from_xml(b"<not xml").is_err());
    }
}
