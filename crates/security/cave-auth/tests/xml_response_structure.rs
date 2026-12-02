// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Where `Response::from_xml` reads each value from.
//!
//! Every value of a `Response` has one position in the SAML 2.0 schema,
//! counted from the root element. The reader takes the value from that
//! position and from nowhere else:
//!
//! ```text
//! Response                      @ID @IssueInstant @Destination @InResponseTo
//!   Issuer                      text
//!   Status
//!     StatusCode                @Value
//!   Assertion                   @ID @IssueInstant
//!     Issuer                    text
//!     Subject
//!       NameID                  @Format, text
//!     Conditions                @NotBefore @NotOnOrAfter
//!       AudienceRestriction
//!         Audience              text
//!     AuthnStatement            @SessionIndex
//!     AttributeStatement
//!       Attribute               @Name
//!         AttributeValue        text
//! ```
//!
//! * Elements are matched by namespace name and local name: `Response`,
//!   `Status` and `StatusCode` in the protocol namespace, the other
//!   elements above in the assertion namespace. The prefix a document
//!   uses does not matter. Attributes are the ones without a prefix, and
//!   a namespace declaration is not an attribute.
//! * Any other element is skipped together with everything in it.
//! * Every start tag of a document is read, whether a value is taken from
//!   it or not: an attribute that cannot be read is a parse error on any
//!   element.
//! * The root element is the `Response`, and no element follows it.
//! * An element that the schema allows once at its position is a parse
//!   error when it is there twice. A `Response` holds one `Assertion`; a
//!   second one, or an `EncryptedAssertion`, is a parse error.
//!
//! The tests named `…_as_before` hold for the reader as it was before it
//! became position-aware as well: a document that has its values at
//! these positions only is read the same way.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};

use cave_auth::saml::response::{Assertion, Response, StatusCode};
use cave_auth::saml::{NameIdFormat, SamlError};

// ── Fixture ──────────────────────────────────────────────────────────────────
//
// The templates have `{Slot}` placeholders. A slot either holds one part
// of the document, with a default, or marks a place where a test can put
// more markup. `doc` fills every slot.

const RESPONSE: &str = concat!(
    r#"<samlp:Response xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol""#,
    r#" xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion"{ResponseAttributes}>"#,
    "{Issuer}{AfterIssuer}{Status}{Assertion}{AfterAssertion}",
    "</samlp:Response>{AfterRoot}",
);

const ASSERTION: &str = concat!(
    "<saml:Assertion{AssertionAttributes}>",
    "{AssertionIssuer}{AfterAssertionIssuer}{Subject}{AfterSubject}{Conditions}",
    "{AuthnStatement}{AttributeStatement}{AfterAttributeStatement}",
    "</saml:Assertion>",
);

const SLOTS: &[(&str, &str)] = &[
    (
        "ResponseAttributes",
        concat!(
            r#" ID="_r1" Version="2.0" IssueInstant="2026-01-01T00:00:00Z""#,
            r#" Destination="https://sp.example.com/acs" InResponseTo="_q1""#,
        ),
    ),
    (
        "Issuer",
        "<saml:Issuer>https://idp.example.com</saml:Issuer>",
    ),
    ("AfterIssuer", ""),
    (
        "Status",
        concat!(
            "<samlp:Status>",
            r#"<samlp:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Success"/>"#,
            "</samlp:Status>",
        ),
    ),
    ("AfterAssertion", ""),
    ("AfterRoot", ""),
    (
        "AssertionAttributes",
        r#" ID="_a1" Version="2.0" IssueInstant="2026-01-01T00:00:01Z""#,
    ),
    (
        "AssertionIssuer",
        "<saml:Issuer>https://idp.example.com/a</saml:Issuer>",
    ),
    ("AfterAssertionIssuer", ""),
    (
        "Subject",
        concat!(
            "<saml:Subject>",
            r#"<saml:NameID Format="urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress">"#,
            "alice@example.com</saml:NameID>",
            "</saml:Subject>",
        ),
    ),
    ("AfterSubject", ""),
    (
        "Conditions",
        concat!(
            r#"<saml:Conditions NotBefore="2026-01-01T00:00:00Z""#,
            r#" NotOnOrAfter="2026-01-01T00:05:00Z">"#,
            "<saml:AudienceRestriction>",
            "<saml:Audience>https://sp.example.com</saml:Audience>",
            "</saml:AudienceRestriction>",
            "</saml:Conditions>",
        ),
    ),
    (
        "AuthnStatement",
        concat!(
            r#"<saml:AuthnStatement AuthnInstant="2026-01-01T00:00:01Z" SessionIndex="_s1">"#,
            "<saml:AuthnContext><saml:AuthnContextClassRef>",
            "urn:oasis:names:tc:SAML:2.0:ac:classes:PasswordProtectedTransport",
            "</saml:AuthnContextClassRef></saml:AuthnContext>",
            "</saml:AuthnStatement>",
        ),
    ),
    (
        "AttributeStatement",
        concat!(
            r#"<saml:AttributeStatement><saml:Attribute Name="role">"#,
            "<saml:AttributeValue>member</saml:AttributeValue>",
            "</saml:Attribute></saml:AttributeStatement>",
        ),
    ),
    ("AfterAttributeStatement", ""),
];

/// The fixture with `parts` in their slots and the default in every
/// other slot.
fn doc(parts: &[(&str, &str)]) -> String {
    let part = |slot: &str| {
        parts
            .iter()
            .find(|(name, _)| *name == slot)
            .map(|(_, p)| *p)
    };
    for (name, _) in parts {
        assert!(
            *name == "Assertion" || SLOTS.iter().any(|(slot, _)| slot == name),
            "the fixture has no slot {name}"
        );
    }
    let mut doc = RESPONSE.replace("{Assertion}", part("Assertion").unwrap_or(ASSERTION));
    for (slot, default) in SLOTS {
        doc = doc.replace(&format!("{{{slot}}}"), part(slot).unwrap_or(default));
    }
    doc
}

/// The fixture as it is.
fn plain() -> String {
    doc(&[])
}

/// The default of `slot`.
fn default_part(slot: &str) -> &'static str {
    SLOTS
        .iter()
        .find(|(name, _)| *name == slot)
        .map(|(_, part)| *part)
        .unwrap_or_else(|| panic!("the fixture has no slot {slot}"))
}

fn instant(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .expect("an RFC 3339 instant")
        .with_timezone(&Utc)
}

/// What the reader returns for [`plain`].
fn plain_response() -> Response {
    Response {
        id: "_r1".to_string(),
        issue_instant: instant("2026-01-01T00:00:00Z"),
        destination: "https://sp.example.com/acs".to_string(),
        in_response_to: Some("_q1".to_string()),
        issuer: "https://idp.example.com".to_string(),
        status: StatusCode::Success,
        assertion: Some(Assertion {
            id: "_a1".to_string(),
            issue_instant: instant("2026-01-01T00:00:01Z"),
            issuer: "https://idp.example.com/a".to_string(),
            subject_name_id: "alice@example.com".to_string(),
            subject_name_id_format: NameIdFormat::EmailAddress,
            not_before: instant("2026-01-01T00:00:00Z"),
            not_on_or_after: instant("2026-01-01T00:05:00Z"),
            audiences: vec!["https://sp.example.com".to_string()],
            attributes: BTreeMap::from([("role".to_string(), vec!["member".to_string()])]),
            session_index: Some("_s1".to_string()),
        }),
    }
}

/// A second assertion. None of its values is one of [`plain_response`].
const OTHER_ASSERTION: &str = concat!(
    r#"<saml:Assertion ID="_a2" Version="2.0" IssueInstant="2026-02-02T00:00:00Z">"#,
    "<saml:Issuer>https://idp.example.org</saml:Issuer>",
    "<saml:Subject><saml:NameID>bob@example.org</saml:NameID></saml:Subject>",
    r#"<saml:Conditions NotBefore="2026-02-02T00:00:00Z""#,
    r#" NotOnOrAfter="2026-02-02T00:05:00Z">"#,
    "<saml:AudienceRestriction>",
    "<saml:Audience>https://sp.example.org</saml:Audience>",
    "</saml:AudienceRestriction>",
    "</saml:Conditions>",
    r#"<saml:AuthnStatement AuthnInstant="2026-02-02T00:00:00Z" SessionIndex="_s2"/>"#,
    r#"<saml:AttributeStatement><saml:Attribute Name="role">"#,
    "<saml:AttributeValue>owner</saml:AttributeValue>",
    "</saml:Attribute></saml:AttributeStatement>",
    "</saml:Assertion>",
);

// ── Expectations ─────────────────────────────────────────────────────────────

/// What the reader is expected to make of a document.
#[derive(Debug)]
enum Expect {
    /// It returns this value.
    Value(Box<Response>),
    /// It reports this required field as missing.
    Missing(&'static str),
    /// It refuses the document with a parse error whose text contains
    /// this.
    ParseError(&'static str),
}

/// The value of [`plain`]: the markup under test changes nothing.
fn unchanged() -> Expect {
    Expect::Value(Box::new(plain_response()))
}

/// The value of [`plain`] after `change`.
fn changed(change: impl FnOnce(&mut Response)) -> Expect {
    let mut response = plain_response();
    change(&mut response);
    Expect::Value(Box::new(response))
}

/// The value of [`plain`] after `change` to its assertion.
fn changed_assertion(change: impl FnOnce(&mut Assertion)) -> Expect {
    changed(|response| change(response.assertion.as_mut().expect("an assertion")))
}

/// Text of the parse error for a document whose root is another element.
const ROOT: &str = "the root element is not";
/// Text of the parse error for an element behind the root element.
const AFTER_ROOT: &str = "after the root element";
/// Text of the parse error for an encrypted assertion.
const ENCRYPTED: &str = "EncryptedAssertion";
/// Text of the parse error for a prefix without a declaration in scope.
const NOT_BOUND: &str = "not bound to a namespace";
/// Text of the parse error for a namespace declaration that XML does
/// not allow.
const DECLARATION: &str = "namespace declaration";

type Case = (&'static str, String, Expect);

/// Reads every document and fails once, listing every case whose outcome
/// is not the expected one.
fn assert_cases(cases: Vec<Case>) {
    let mismatches: Vec<String> = cases
        .iter()
        .filter_map(|(label, doc, expect)| {
            let read = Response::from_xml(doc.as_bytes());
            let as_expected = match (expect, &read) {
                (Expect::Value(value), Ok(response)) => **value == *response,
                (Expect::Missing(field), Err(SamlError::MissingField(missing))) => field == missing,
                (Expect::ParseError(text), Err(SamlError::Parse(message))) => {
                    message.contains(text)
                }
                _ => false,
            };
            (!as_expected).then(|| {
                format!("{label}\n  expected: {expect:?}\n  read:     {read:?}\n  document: {doc}")
            })
        })
        .collect();
    assert!(
        mismatches.is_empty(),
        "{} of {} cases:\n{}",
        mismatches.len(),
        cases.len(),
        mismatches.join("\n")
    );
}

// ── A document with its values at their positions ────────────────────────────

#[test]
fn a_response_is_read_at_its_schema_positions_as_before() {
    assert_cases(vec![("the fixture", plain(), unchanged())]);
}

#[test]
fn optional_parts_are_read_when_present_as_before() {
    assert_cases(vec![
        (
            "no InResponseTo",
            doc(&[(
                "ResponseAttributes",
                concat!(
                    r#" ID="_r1" Version="2.0" IssueInstant="2026-01-01T00:00:00Z""#,
                    r#" Destination="https://sp.example.com/acs""#,
                ),
            )]),
            changed(|response| response.in_response_to = None),
        ),
        (
            "attributes of the root in another order, in single quotes",
            doc(&[(
                "ResponseAttributes",
                concat!(
                    " InResponseTo='_q1' Destination='https://sp.example.com/acs'",
                    "\n  IssueInstant='2026-01-01T00:00:00Z' Version='2.0' ID = '_r1' ",
                ),
            )]),
            unchanged(),
        ),
        (
            "no Assertion",
            doc(&[("Assertion", "")]),
            changed(|response| response.assertion = None),
        ),
        (
            "an Assertion without ID, which is not returned",
            doc(&[
                (
                    "AssertionAttributes",
                    r#" Version="2.0" IssueInstant="2026-01-01T00:00:01Z""#,
                ),
                ("Subject", ""),
            ]),
            changed(|response| response.assertion = None),
        ),
        (
            "a status other than Success, with a message and a detail",
            doc(&[
                (
                    "Status",
                    concat!(
                        "<samlp:Status>",
                        r#"<samlp:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Responder"/>"#,
                        "<samlp:StatusMessage>not now</samlp:StatusMessage>",
                        r#"<samlp:StatusDetail><x:Cause xmlns:x="urn:example:other">busy</x:Cause>"#,
                        "</samlp:StatusDetail></samlp:Status>",
                    ),
                ),
                ("Assertion", ""),
            ]),
            changed(|response| {
                response.status = StatusCode::Responder;
                response.assertion = None;
            }),
        ),
        (
            "a status the reader has no variant for",
            doc(&[(
                "Status",
                concat!(
                    "<samlp:Status>",
                    r#"<samlp:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Requester"/>"#,
                    "</samlp:Status>",
                ),
            )]),
            changed(|response| response.status = StatusCode::Responder),
        ),
        (
            "a NameID without Format",
            doc(&[(
                "Subject",
                "<saml:Subject><saml:NameID>alice@example.com</saml:NameID></saml:Subject>",
            )]),
            changed_assertion(|assertion| {
                assertion.subject_name_id_format = NameIdFormat::Unspecified;
            }),
        ),
        (
            "a persistent NameID and a SubjectConfirmation",
            doc(&[(
                "Subject",
                concat!(
                    "<saml:Subject>",
                    r#"<saml:NameID Format="urn:oasis:names:tc:SAML:2.0:nameid-format:persistent""#,
                    r#" SPNameQualifier="https://sp.example.com">p-1</saml:NameID>"#,
                    r#"<saml:SubjectConfirmation Method="urn:oasis:names:tc:SAML:2.0:cm:bearer">"#,
                    r#"<saml:SubjectConfirmationData InResponseTo="_q1""#,
                    r#" Recipient="https://sp.example.com/acs""#,
                    r#" NotOnOrAfter="2026-01-01T00:05:00Z"/>"#,
                    "</saml:SubjectConfirmation></saml:Subject>",
                ),
            )]),
            changed_assertion(|assertion| {
                assertion.subject_name_id = "p-1".to_string();
                assertion.subject_name_id_format = NameIdFormat::Persistent;
            }),
        ),
        (
            "Conditions without an AudienceRestriction",
            doc(&[(
                "Conditions",
                concat!(
                    r#"<saml:Conditions NotOnOrAfter="2026-01-01T00:05:00Z""#,
                    r#" NotBefore="2026-01-01T00:00:00Z"><saml:OneTimeUse/></saml:Conditions>"#,
                ),
            )]),
            changed_assertion(|assertion| assertion.audiences.clear()),
        ),
        (
            "Conditions as an empty-element tag",
            doc(&[(
                "Conditions",
                concat!(
                    r#"<saml:Conditions NotBefore="2026-01-01T00:00:00Z""#,
                    r#" NotOnOrAfter="2026-01-01T00:05:00Z"/>"#,
                ),
            )]),
            changed_assertion(|assertion| assertion.audiences.clear()),
        ),
        (
            "no AuthnStatement",
            doc(&[("AuthnStatement", "")]),
            changed_assertion(|assertion| assertion.session_index = None),
        ),
        (
            "an AuthnStatement without SessionIndex",
            doc(&[(
                "AuthnStatement",
                r#"<saml:AuthnStatement AuthnInstant="2026-01-01T00:00:01Z"/>"#,
            )]),
            changed_assertion(|assertion| assertion.session_index = None),
        ),
        (
            "no AttributeStatement",
            doc(&[("AttributeStatement", "")]),
            changed_assertion(|assertion| assertion.attributes.clear()),
        ),
        (
            "an Attribute without values",
            doc(&[(
                "AttributeStatement",
                concat!(
                    r#"<saml:AttributeStatement><saml:Attribute Name="role"></saml:Attribute>"#,
                    r#"<saml:Attribute Name="team"><saml:AttributeValue/></saml:Attribute>"#,
                    "</saml:AttributeStatement>",
                ),
            )]),
            changed_assertion(|assertion| assertion.attributes.clear()),
        ),
        (
            "signatures, extensions and markup between the elements",
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!-- c -->\n{}\n<!-- c --><?pi data?>\n",
                doc(&[
                    (
                        "AfterIssuer",
                        concat!(
                            r#"<ds:Signature xmlns:ds="http://www.w3.org/2000/09/xmldsig#">"#,
                            "<ds:SignedInfo><ds:Reference URI=\"#_r1\"/></ds:SignedInfo>",
                            "<ds:SignatureValue>AAAA</ds:SignatureValue></ds:Signature>",
                            r#"<samlp:Extensions><x:Hint xmlns:x="urn:example:other" ID="_h1">"#,
                            "<x:Value>1</x:Value></x:Hint></samlp:Extensions>",
                        ),
                    ),
                    (
                        "AfterAssertionIssuer",
                        concat!(
                            r#"<ds:Signature xmlns:ds="http://www.w3.org/2000/09/xmldsig#">"#,
                            "<ds:SignedInfo><ds:Reference URI=\"#_a1\"/></ds:SignedInfo>",
                            "<ds:SignatureValue>AAAA</ds:SignatureValue></ds:Signature>",
                        ),
                    ),
                ])
                .replace("><", ">\n  <!-- c --><?pi data?><"),
            ),
            unchanged(),
        ),
    ]);
}

#[test]
fn text_and_markup_between_the_elements_is_not_a_value_as_before() {
    let deep = format!(
        "<samlp:Extensions>{}{}</samlp:Extensions>",
        "<x>".repeat(20_000),
        "</x>".repeat(20_000)
    );
    assert_cases(vec![
        (
            "text and a CDATA section between the elements",
            plain().replace("><", "> a &amp; b <![CDATA[<c>&]]><"),
            unchanged(),
        ),
        (
            "text in front of and behind the root",
            format!("a &amp; b {} a &amp; b", plain()),
            unchanged(),
        ),
        (
            "the children of the Response in another order",
            doc(&[
                ("Issuer", ""),
                (
                    "AfterAssertion",
                    "<saml:Issuer>https://idp.example.com</saml:Issuer>",
                ),
            ]),
            unchanged(),
        ),
        (
            "an element that is skipped, with many levels",
            doc(&[("AfterIssuer", &deep)]),
            unchanged(),
        ),
        (
            "a malformed reference between the elements",
            doc(&[("AfterIssuer", "a &bogus; b")]),
            Expect::ParseError(""),
        ),
        (
            "a malformed reference inside an element that is skipped",
            doc(&[(
                "AfterIssuer",
                "<samlp:Extensions><x>a &bogus; b</x></samlp:Extensions>",
            )]),
            Expect::ParseError(""),
        ),
        (
            "a malformed reference behind the root",
            doc(&[("AfterRoot", "a & b")]),
            Expect::ParseError(""),
        ),
        (
            "a document type declaration inside an element that is skipped",
            doc(&[(
                "AfterIssuer",
                "<samlp:Extensions><x><!DOCTYPE x></x></samlp:Extensions>",
            )]),
            Expect::ParseError("document type declaration"),
        ),
        (
            "a document type declaration behind the root",
            doc(&[("AfterRoot", "<!DOCTYPE x>")]),
            Expect::ParseError("document type declaration"),
        ),
        (
            "an end tag that does not match inside an element that is skipped",
            doc(&[(
                "AfterIssuer",
                "<samlp:Extensions><x></y></samlp:Extensions>",
            )]),
            Expect::ParseError("xml: "),
        ),
    ]);
}

#[test]
fn elements_the_schema_allows_several_times_are_all_read_as_before() {
    assert_cases(vec![
        (
            "two Audiences in one AudienceRestriction, then a second AudienceRestriction",
            doc(&[(
                "Conditions",
                concat!(
                    r#"<saml:Conditions NotBefore="2026-01-01T00:00:00Z""#,
                    r#" NotOnOrAfter="2026-01-01T00:05:00Z">"#,
                    "<saml:AudienceRestriction>",
                    "<saml:Audience>https://sp.example.com</saml:Audience>",
                    "<saml:Audience>https://sp.example.net</saml:Audience>",
                    "</saml:AudienceRestriction>",
                    "<saml:AudienceRestriction>",
                    "<saml:Audience>https://sp.example.org</saml:Audience>",
                    "</saml:AudienceRestriction>",
                    "</saml:Conditions>",
                ),
            )]),
            changed_assertion(|assertion| {
                assertion.audiences = vec![
                    "https://sp.example.com".to_string(),
                    "https://sp.example.net".to_string(),
                    "https://sp.example.org".to_string(),
                ];
            }),
        ),
        (
            "two AuthnStatements: the SessionIndex of the last one that has one",
            doc(&[(
                "AuthnStatement",
                concat!(
                    r#"<saml:AuthnStatement AuthnInstant="2026-01-01T00:00:01Z" SessionIndex="_s1"/>"#,
                    r#"<saml:AuthnStatement AuthnInstant="2026-01-01T00:00:02Z" SessionIndex="_s2"/>"#,
                    r#"<saml:AuthnStatement AuthnInstant="2026-01-01T00:00:03Z"/>"#,
                ),
            )]),
            changed_assertion(|assertion| assertion.session_index = Some("_s2".to_string())),
        ),
        (
            "two AttributeStatements, an Attribute with two values, a name used twice",
            doc(&[(
                "AttributeStatement",
                concat!(
                    r#"<saml:AttributeStatement><saml:Attribute Name="role">"#,
                    "<saml:AttributeValue>member</saml:AttributeValue>",
                    "<saml:AttributeValue>reviewer</saml:AttributeValue>",
                    r#"</saml:Attribute><saml:Attribute Name="team">"#,
                    "<saml:AttributeValue>a &amp; b</saml:AttributeValue>",
                    "</saml:Attribute></saml:AttributeStatement>",
                    r#"<saml:AttributeStatement><saml:Attribute Name="role">"#,
                    "<saml:AttributeValue>owner</saml:AttributeValue>",
                    "</saml:Attribute></saml:AttributeStatement>",
                ),
            )]),
            changed_assertion(|assertion| {
                assertion.attributes = BTreeMap::from([
                    (
                        "role".to_string(),
                        vec![
                            "member".to_string(),
                            "reviewer".to_string(),
                            "owner".to_string(),
                        ],
                    ),
                    ("team".to_string(), vec!["a & b".to_string()]),
                ]);
            }),
        ),
    ]);
}

#[test]
fn a_part_the_struct_requires_is_reported_as_missing_as_before() {
    assert_cases(vec![
        (
            "no Destination",
            doc(&[(
                "ResponseAttributes",
                r#" ID="_r1" Version="2.0" IssueInstant="2026-01-01T00:00:00Z""#,
            )]),
            Expect::Missing("Response/Destination"),
        ),
        (
            "no Issuer in the Response",
            doc(&[("Issuer", "")]),
            Expect::Missing("Response/Issuer"),
        ),
        (
            "an Issuer without text in the Response",
            doc(&[("Issuer", "<saml:Issuer/>")]),
            Expect::Missing("Response/Issuer"),
        ),
        (
            "no Issuer in the Assertion",
            doc(&[("AssertionIssuer", "")]),
            Expect::Missing("Assertion/Issuer"),
        ),
        (
            "no Subject",
            doc(&[("Subject", "")]),
            Expect::Missing("Assertion/NameID"),
        ),
        (
            "a Subject without NameID",
            doc(&[(
                "Subject",
                concat!(
                    "<saml:Subject>",
                    r#"<saml:SubjectConfirmation Method="urn:oasis:names:tc:SAML:2.0:cm:bearer"/>"#,
                    "</saml:Subject>",
                ),
            )]),
            Expect::Missing("Assertion/NameID"),
        ),
        (
            "no Conditions",
            doc(&[("Conditions", "")]),
            Expect::Missing("Conditions/NotBefore"),
        ),
        (
            "an IssueInstant that is not an instant",
            doc(&[(
                "ResponseAttributes",
                concat!(
                    r#" ID="_r1" Version="2.0" IssueInstant="yesterday""#,
                    r#" Destination="https://sp.example.com/acs""#,
                ),
            )]),
            Expect::ParseError("Response/IssueInstant: "),
        ),
    ]);
}

/// [`plain`] with other prefixes for the two SAML namespaces.
fn with_prefixes(protocol: &str, assertion: &str) -> String {
    // In two steps, so that the prefixes can also be exchanged. The
    // first two lines rename the declarations, the last two the names.
    let renamed = plain()
        .replace("xmlns:samlp=", "xmlns:@protocol@=")
        .replace("xmlns:saml=", &format!("xmlns:{assertion}="))
        .replace("samlp:", "@protocol@:")
        .replace("saml:", &format!("{assertion}:"))
        .replace("@protocol@", protocol);
    assert!(renamed.contains(&format!(
        r#"xmlns:{protocol}="urn:oasis:names:tc:SAML:2.0:protocol""#
    )));
    assert!(renamed.contains(&format!(
        r#"xmlns:{assertion}="urn:oasis:names:tc:SAML:2.0:assertion""#
    )));
    renamed
}

#[test]
fn the_prefixes_of_a_document_do_not_matter_as_before() {
    // The protocol namespace as the default namespace of the document.
    let default_protocol = plain()
        .replace("xmlns:samlp=", "xmlns=")
        .replace("samlp:", "");
    assert!(
        default_protocol.starts_with(r#"<Response xmlns="urn:oasis:names:tc:SAML:2.0:protocol""#)
    );

    // No prefix at all: the elements of the assertion namespace that are
    // children of the Response declare it as their default namespace.
    let no_prefixes = default_protocol
        .replacen(
            "<saml:Issuer>",
            r#"<saml:Issuer xmlns="urn:oasis:names:tc:SAML:2.0:assertion">"#,
            1,
        )
        .replace(
            "<saml:Assertion ",
            r#"<saml:Assertion xmlns="urn:oasis:names:tc:SAML:2.0:assertion" "#,
        )
        .replace(r#" xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion""#, "")
        .replace("saml:", "");
    assert!(!no_prefixes.contains("saml"), "{no_prefixes}");

    // Each namespace declared where it is first used, not on the root.
    let declared_late = plain()
        .replace(r#" xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion""#, "")
        .replacen(
            "<saml:Issuer>",
            r#"<saml:Issuer xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion">"#,
            1,
        )
        .replace(
            "<saml:Assertion ",
            r#"<saml:Assertion xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion" "#,
        );

    // A namespace name written with a character reference.
    let with_reference = plain().replace(
        r#"xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion""#,
        r#"xmlns:saml="urn:oasis:names:tc:SAML:2.0:assert&#105;on""#,
    );
    assert_ne!(with_reference, plain());

    assert_cases(vec![
        (
            "saml2p and saml2",
            with_prefixes("saml2p", "saml2"),
            unchanged(),
        ),
        (
            "the prefixes swapped",
            with_prefixes("saml", "samlp"),
            unchanged(),
        ),
        ("a default namespace", default_protocol, unchanged()),
        ("no prefixes", no_prefixes, unchanged()),
        ("declared where first used", declared_late, unchanged()),
        (
            "a namespace name with a reference",
            with_reference,
            unchanged(),
        ),
    ]);
}

#[test]
fn the_output_of_the_writer_is_read_back_as_before() {
    let mut responses = vec![plain_response()];

    let mut status_only = plain_response();
    status_only.status = StatusCode::Responder;
    status_only.in_response_to = None;
    status_only.assertion = None;
    responses.push(status_only);

    let mut varied = plain_response();
    {
        let assertion = varied.assertion.as_mut().expect("an assertion");
        assertion.subject_name_id = "a<b>&\"c\" 'd'".to_string();
        assertion.subject_name_id_format = NameIdFormat::Transient;
        assertion.audiences.clear();
        assertion.session_index = None;
        assertion.attributes = BTreeMap::from([
            (
                "groups".to_string(),
                vec!["one".to_string(), "two & three".to_string()],
            ),
            ("xmlns:ID".to_string(), vec!["<x/>".to_string()]),
        ]);
    }
    responses.push(varied);

    let mut two_audiences = plain_response();
    {
        let assertion = two_audiences.assertion.as_mut().expect("an assertion");
        assertion
            .audiences
            .push("https://sp.example.net".to_string());
        assertion.attributes.clear();
    }
    responses.push(two_audiences);

    for response in responses {
        let xml = response.to_xml().expect("the writer");
        let read = Response::from_xml(&xml);
        assert!(
            matches!(&read, Ok(read) if *read == response),
            "wrote {response:?}\n  as   {}\n  read {read:?}",
            String::from_utf8_lossy(&xml)
        );
    }
}

// ── Elements elsewhere in the document ───────────────────────────────────────

#[test]
fn a_value_is_read_at_its_schema_position_only() {
    assert_cases(vec![
        (
            "an Issuer in another namespace behind the Issuer of the Response",
            doc(&[(
                "AfterIssuer",
                r#"<x:Issuer xmlns:x="urn:example:other">https://idp.example.org</x:Issuer>"#,
            )]),
            unchanged(),
        ),
        (
            "an Issuer inside Extensions",
            doc(&[(
                "AfterIssuer",
                concat!(
                    "<samlp:Extensions><saml:Issuer>https://idp.example.org</saml:Issuer>",
                    "</samlp:Extensions>",
                ),
            )]),
            unchanged(),
        ),
        (
            "an Issuer inside the Object of a Signature",
            doc(&[(
                "AfterIssuer",
                concat!(
                    r#"<ds:Signature xmlns:ds="http://www.w3.org/2000/09/xmldsig#"><ds:Object>"#,
                    "<saml:Issuer>https://idp.example.org</saml:Issuer>",
                    "</ds:Object></ds:Signature>",
                ),
            )]),
            unchanged(),
        ),
        (
            "an Issuer behind the end tag of the root",
            doc(&[(
                "AfterRoot",
                concat!(
                    r#"<saml:Issuer xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion">"#,
                    "https://idp.example.org</saml:Issuer>",
                ),
            )]),
            Expect::ParseError(AFTER_ROOT),
        ),
        (
            "a NameID inside Advice",
            doc(&[(
                "AfterSubject",
                "<saml:Advice><saml:NameID>bob@example.org</saml:NameID></saml:Advice>",
            )]),
            unchanged(),
        ),
    ]);
}

#[test]
fn an_element_that_is_skipped_is_skipped_with_everything_in_it() {
    let advice = format!("<saml:Advice>{OTHER_ASSERTION}</saml:Advice>");
    let extensions = format!("<samlp:Extensions>{OTHER_ASSERTION}</samlp:Extensions>");
    let object = format!(
        concat!(
            r#"<ds:Signature xmlns:ds="http://www.w3.org/2000/09/xmldsig#">"#,
            "<ds:SignatureValue>AAAA</ds:SignatureValue>",
            "<ds:Object>{}</ds:Object></ds:Signature>",
        ),
        OTHER_ASSERTION
    );
    assert_cases(vec![
        (
            "an Assertion inside Advice",
            doc(&[("AfterSubject", &advice)]),
            unchanged(),
        ),
        (
            "an Assertion inside Extensions",
            doc(&[("AfterIssuer", &extensions)]),
            unchanged(),
        ),
        (
            "an Assertion inside the Object of the Signature of the Response",
            doc(&[("AfterIssuer", &object)]),
            unchanged(),
        ),
        (
            "an Assertion inside the Object of the Signature of the Assertion",
            doc(&[("AfterAssertionIssuer", &object)]),
            unchanged(),
        ),
        (
            "a NameID inside SubjectConfirmation",
            doc(&[(
                "Subject",
                concat!(
                    "<saml:Subject>",
                    r#"<saml:NameID Format="urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress">"#,
                    "alice@example.com</saml:NameID>",
                    r#"<saml:SubjectConfirmation Method="urn:oasis:names:tc:SAML:2.0:cm:bearer">"#,
                    "<saml:NameID>bob@example.org</saml:NameID>",
                    "</saml:SubjectConfirmation></saml:Subject>",
                ),
            )]),
            unchanged(),
        ),
        (
            "an Audience inside ProxyRestriction",
            doc(&[(
                "Conditions",
                concat!(
                    r#"<saml:Conditions NotBefore="2026-01-01T00:00:00Z""#,
                    r#" NotOnOrAfter="2026-01-01T00:05:00Z">"#,
                    "<saml:AudienceRestriction>",
                    "<saml:Audience>https://sp.example.com</saml:Audience>",
                    "</saml:AudienceRestriction>",
                    r#"<saml:ProxyRestriction Count="1">"#,
                    "<saml:Audience>https://sp.example.org</saml:Audience>",
                    "</saml:ProxyRestriction></saml:Conditions>",
                ),
            )]),
            unchanged(),
        ),
        (
            "a StatusCode and an Issuer inside StatusDetail",
            doc(&[(
                "Status",
                concat!(
                    "<samlp:Status>",
                    r#"<samlp:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Success"/>"#,
                    "<samlp:StatusDetail>",
                    r#"<samlp:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Responder"/>"#,
                    "<saml:Issuer>https://idp.example.org</saml:Issuer>",
                    "</samlp:StatusDetail></samlp:Status>",
                ),
            )]),
            unchanged(),
        ),
        (
            "an Attribute and an AuthnStatement inside an AuthnStatement",
            doc(&[(
                "AuthnStatement",
                concat!(
                    r#"<saml:AuthnStatement AuthnInstant="2026-01-01T00:00:01Z" SessionIndex="_s1">"#,
                    "<saml:AuthnContext><saml:AuthnContextDecl>",
                    r#"<saml:AuthnStatement SessionIndex="_s2"/>"#,
                    r#"<saml:Attribute Name="role"><saml:AttributeValue>owner</saml:AttributeValue>"#,
                    "</saml:Attribute>",
                    "</saml:AuthnContextDecl></saml:AuthnContext></saml:AuthnStatement>",
                ),
            )]),
            unchanged(),
        ),
    ]);
}

#[test]
fn an_element_at_another_position_is_not_read() {
    let subject = "<saml:Subject><saml:NameID>bob@example.org</saml:NameID></saml:Subject>";
    let conditions = concat!(
        r#"<saml:Conditions NotBefore="2026-02-02T00:00:00Z""#,
        r#" NotOnOrAfter="2026-02-02T00:05:00Z"/>"#,
    );
    let attribute = concat!(
        r#"<saml:Attribute Name="role"><saml:AttributeValue>owner</saml:AttributeValue>"#,
        "</saml:Attribute>",
    );
    assert_cases(vec![
        (
            "a Subject in the Response",
            doc(&[("AfterAssertion", subject)]),
            unchanged(),
        ),
        (
            "Conditions in the Response",
            doc(&[("AfterAssertion", conditions)]),
            unchanged(),
        ),
        (
            "a StatusCode in the Response",
            doc(&[(
                "AfterAssertion",
                r#"<samlp:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Responder"/>"#,
            )]),
            unchanged(),
        ),
        (
            "a Response in the Response",
            doc(&[(
                "AfterAssertion",
                concat!(
                    r#"<samlp:Response ID="_r2" Version="2.0" IssueInstant="2026-02-02T00:00:00Z""#,
                    r#" Destination="https://sp.example.org/acs" InResponseTo="_q2"/>"#,
                ),
            )]),
            unchanged(),
        ),
        (
            "a Status in the Assertion",
            doc(&[(
                "AfterSubject",
                concat!(
                    "<samlp:Status>",
                    r#"<samlp:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Responder"/>"#,
                    "</samlp:Status>",
                ),
            )]),
            unchanged(),
        ),
        (
            "an Assertion in the Assertion",
            doc(&[("AfterAttributeStatement", OTHER_ASSERTION)]),
            unchanged(),
        ),
        (
            "a NameID in the Assertion",
            doc(&[("AfterSubject", "<saml:NameID>bob@example.org</saml:NameID>")]),
            unchanged(),
        ),
        (
            "an Audience in the Assertion",
            doc(&[(
                "AfterAttributeStatement",
                "<saml:Audience>https://sp.example.org</saml:Audience>",
            )]),
            unchanged(),
        ),
        (
            "an Attribute in the Assertion",
            doc(&[("AfterAttributeStatement", attribute)]),
            unchanged(),
        ),
        (
            "an Issuer in the Subject",
            doc(&[(
                "Subject",
                concat!(
                    "<saml:Subject>",
                    r#"<saml:NameID Format="urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress">"#,
                    "alice@example.com</saml:NameID>",
                    "<saml:Issuer>https://idp.example.org</saml:Issuer>",
                    "</saml:Subject>",
                ),
            )]),
            unchanged(),
        ),
        (
            "an Audience in the Conditions",
            doc(&[(
                "Conditions",
                concat!(
                    r#"<saml:Conditions NotBefore="2026-01-01T00:00:00Z""#,
                    r#" NotOnOrAfter="2026-01-01T00:05:00Z">"#,
                    "<saml:AudienceRestriction>",
                    "<saml:Audience>https://sp.example.com</saml:Audience>",
                    "</saml:AudienceRestriction>",
                    "<saml:Audience>https://sp.example.org</saml:Audience>",
                    "</saml:Conditions>",
                ),
            )]),
            unchanged(),
        ),
        (
            "an Attribute in an Attribute",
            doc(&[(
                "AttributeStatement",
                concat!(
                    r#"<saml:AttributeStatement><saml:Attribute Name="role">"#,
                    "<saml:AttributeValue>member</saml:AttributeValue>",
                    r#"<saml:Attribute Name="team">"#,
                    "<saml:AttributeValue>owner</saml:AttributeValue>",
                    "</saml:Attribute>",
                    "</saml:Attribute></saml:AttributeStatement>",
                ),
            )]),
            unchanged(),
        ),
    ]);
}

#[test]
fn the_status_is_the_status_code_of_the_status() {
    assert_cases(vec![
        (
            "a status with a second-level status code",
            doc(&[(
                "Status",
                concat!(
                    "<samlp:Status>",
                    r#"<samlp:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Success">"#,
                    r#"<samlp:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:PartialLogout"/>"#,
                    "</samlp:StatusCode></samlp:Status>",
                ),
            )]),
            unchanged(),
        ),
        (
            "a second-level status code that is a top-level value",
            doc(&[(
                "Status",
                concat!(
                    "<samlp:Status>",
                    r#"<samlp:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Responder">"#,
                    r#"<samlp:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Success"/>"#,
                    "</samlp:StatusCode></samlp:Status>",
                ),
            )]),
            changed(|response| response.status = StatusCode::Responder),
        ),
        (
            "a Status without a StatusCode",
            doc(&[("Status", "<samlp:Status/>")]),
            changed(|response| response.status = StatusCode::Responder),
        ),
        (
            "no Status",
            doc(&[("Status", "")]),
            changed(|response| response.status = StatusCode::Responder),
        ),
    ]);
}

// ── Namespaces ───────────────────────────────────────────────────────────────

#[test]
fn an_element_in_another_namespace_is_skipped() {
    // The second assertion as an element of another namespace, and of
    // the protocol namespace.
    let other_assertion = OTHER_ASSERTION
        .replacen(
            "<saml:Assertion ",
            r#"<x:Assertion xmlns:x="urn:example:other" "#,
            1,
        )
        .replace("</saml:Assertion>", "</x:Assertion>");
    let protocol_assertion = OTHER_ASSERTION
        .replacen("<saml:Assertion ", "<samlp:Assertion ", 1)
        .replace("</saml:Assertion>", "</samlp:Assertion>");

    assert_cases(vec![
        (
            "an Issuer in no namespace",
            doc(&[("AfterIssuer", "<Issuer>https://idp.example.org</Issuer>")]),
            unchanged(),
        ),
        (
            "an Issuer in the protocol namespace",
            doc(&[(
                "AfterIssuer",
                "<samlp:Issuer>https://idp.example.org</samlp:Issuer>",
            )]),
            unchanged(),
        ),
        (
            "the only Issuer of the Response in another namespace",
            doc(&[(
                "Issuer",
                r#"<x:Issuer xmlns:x="urn:example:other">https://idp.example.org</x:Issuer>"#,
            )]),
            Expect::Missing("Response/Issuer"),
        ),
        (
            "a Status in another namespace",
            doc(&[(
                "AfterAssertion",
                concat!(
                    r#"<x:Status xmlns:x="urn:example:other">"#,
                    r#"<samlp:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Responder"/>"#,
                    "</x:Status>",
                ),
            )]),
            unchanged(),
        ),
        (
            "the only StatusCode in the assertion namespace",
            doc(&[(
                "Status",
                concat!(
                    "<samlp:Status>",
                    r#"<saml:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Success"/>"#,
                    "</samlp:Status>",
                ),
            )]),
            changed(|response| response.status = StatusCode::Responder),
        ),
        (
            "an Assertion in another namespace",
            doc(&[("AfterAssertion", &other_assertion)]),
            unchanged(),
        ),
        (
            "an Assertion in the protocol namespace",
            doc(&[("AfterAssertion", &protocol_assertion)]),
            unchanged(),
        ),
        (
            "the only Assertion in another namespace",
            doc(&[("Assertion", &other_assertion)]),
            changed(|response| response.assertion = None),
        ),
        (
            "a NameID in another namespace",
            doc(&[(
                "Subject",
                concat!(
                    "<saml:Subject>",
                    r#"<saml:NameID Format="urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress">"#,
                    "alice@example.com</saml:NameID>",
                    r#"<x:NameID xmlns:x="urn:example:other">bob@example.org</x:NameID>"#,
                    "</saml:Subject>",
                ),
            )]),
            unchanged(),
        ),
        (
            "Conditions and an AuthnStatement in another namespace",
            doc(&[(
                "AfterAttributeStatement",
                concat!(
                    r#"<x:Conditions xmlns:x="urn:example:other" NotBefore="2026-02-02T00:00:00Z""#,
                    r#" NotOnOrAfter="2026-02-02T00:05:00Z">"#,
                    "<saml:AudienceRestriction>",
                    "<saml:Audience>https://sp.example.org</saml:Audience>",
                    "</saml:AudienceRestriction></x:Conditions>",
                    r#"<x:AuthnStatement xmlns:x="urn:example:other" SessionIndex="_s2"/>"#,
                ),
            )]),
            unchanged(),
        ),
        (
            "an AudienceRestriction and an Audience in another namespace",
            doc(&[(
                "Conditions",
                concat!(
                    r#"<saml:Conditions xmlns:x="urn:example:other""#,
                    r#" NotBefore="2026-01-01T00:00:00Z" NotOnOrAfter="2026-01-01T00:05:00Z">"#,
                    "<saml:AudienceRestriction>",
                    "<saml:Audience>https://sp.example.com</saml:Audience>",
                    "<x:Audience>https://sp.example.net</x:Audience>",
                    "</saml:AudienceRestriction>",
                    "<x:AudienceRestriction>",
                    "<saml:Audience>https://sp.example.org</saml:Audience>",
                    "</x:AudienceRestriction>",
                    "</saml:Conditions>",
                ),
            )]),
            unchanged(),
        ),
        (
            "an AttributeStatement, an Attribute and an AttributeValue in another namespace",
            doc(&[(
                "AttributeStatement",
                concat!(
                    r#"<saml:AttributeStatement xmlns:x="urn:example:other">"#,
                    r#"<saml:Attribute Name="role">"#,
                    "<saml:AttributeValue>member</saml:AttributeValue>",
                    "<x:AttributeValue>reviewer</x:AttributeValue>",
                    "</saml:Attribute>",
                    r#"<x:Attribute Name="role">"#,
                    "<saml:AttributeValue>owner</saml:AttributeValue>",
                    "</x:Attribute>",
                    "</saml:AttributeStatement>",
                    r#"<x:AttributeStatement xmlns:x="urn:example:other">"#,
                    r#"<saml:Attribute Name="team">"#,
                    "<saml:AttributeValue>a</saml:AttributeValue>",
                    "</saml:Attribute></x:AttributeStatement>",
                ),
            )]),
            unchanged(),
        ),
    ]);
}

#[test]
fn a_namespace_declaration_is_in_scope_in_its_element_only() {
    // The attributes of the root, and the assertion namespace as the
    // default namespace of the document.
    let assertion_namespace_as_default = format!(
        r#"{} xmlns="urn:oasis:names:tc:SAML:2.0:assertion""#,
        default_part("ResponseAttributes")
    );
    assert_cases(vec![
        (
            "the assertion prefix bound to another namespace in one element",
            doc(&[(
                "AfterIssuer",
                concat!(
                    r#"<saml:Issuer xmlns:saml="urn:example:other">"#,
                    "https://idp.example.org</saml:Issuer>",
                ),
            )]),
            unchanged(),
        ),
        (
            "the assertion prefix bound to another namespace for the Subject",
            doc(&[(
                "Subject",
                concat!(
                    r#"<saml:Subject xmlns:saml="urn:example:other">"#,
                    "<saml:NameID>alice@example.com</saml:NameID></saml:Subject>",
                ),
            )]),
            Expect::Missing("Assertion/NameID"),
        ),
        (
            "the prefixes of the two SAML namespaces exchanged inside one element",
            doc(&[(
                "AfterAssertion",
                concat!(
                    r#"<samlp:Extensions xmlns:saml="urn:oasis:names:tc:SAML:2.0:protocol""#,
                    r#" xmlns:samlp="urn:oasis:names:tc:SAML:2.0:assertion"/>"#,
                    r#"<saml:Status xmlns:saml="urn:oasis:names:tc:SAML:2.0:protocol""#,
                    r#" xmlns:samlp="urn:oasis:names:tc:SAML:2.0:assertion">"#,
                    r#"<saml:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Responder"/>"#,
                    "</saml:Status>",
                ),
            )]),
            Expect::ParseError("more than one Response/Status element"),
        ),
        (
            "a default namespace that ends with its element",
            doc(&[(
                "AfterIssuer",
                concat!(
                    r#"<Extensions xmlns="urn:oasis:names:tc:SAML:2.0:protocol"/>"#,
                    "<Issuer>https://idp.example.org</Issuer>",
                ),
            )]),
            unchanged(),
        ),
        (
            "a default namespace that is declared empty for one element",
            doc(&[
                ("ResponseAttributes", &assertion_namespace_as_default),
                (
                    "AfterIssuer",
                    r#"<Issuer xmlns="">https://idp.example.org</Issuer>"#,
                ),
            ]),
            unchanged(),
        ),
        (
            "a default namespace that an element inherits",
            doc(&[
                ("ResponseAttributes", &assertion_namespace_as_default),
                ("AfterIssuer", "<Issuer>https://idp.example.org</Issuer>"),
            ]),
            Expect::ParseError("more than one Response/Issuer element"),
        ),
        (
            "a prefix that was declared on an element that has ended",
            doc(&[(
                "AfterAssertionIssuer",
                concat!(
                    r#"<saml:Advice xmlns:a="urn:oasis:names:tc:SAML:2.0:assertion"/>"#,
                    "<a:Subject><a:NameID>bob@example.org</a:NameID></a:Subject>",
                ),
            )]),
            Expect::ParseError(NOT_BOUND),
        ),
    ]);
}

#[test]
fn a_prefix_without_a_declaration_is_a_parse_error() {
    let undeclared_root =
        plain().replace(r#" xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol""#, "");
    let undeclared_assertion_prefix =
        plain().replace(r#" xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion""#, "");
    assert_cases(vec![
        (
            "the prefix of the root",
            undeclared_root,
            Expect::ParseError(NOT_BOUND),
        ),
        (
            "the prefix of the elements in the root",
            undeclared_assertion_prefix,
            Expect::ParseError(NOT_BOUND),
        ),
        (
            "the prefix of an element the reader does not use",
            doc(&[("AfterIssuer", "<x:Hint/>")]),
            Expect::ParseError(NOT_BOUND),
        ),
        (
            "the prefix of an attribute",
            doc(&[(
                "Issuer",
                r#"<saml:Issuer x:kind="a">https://idp.example.com</saml:Issuer>"#,
            )]),
            Expect::ParseError(NOT_BOUND),
        ),
        (
            "a prefix that is declared empty",
            doc(&[("AfterIssuer", r#"<saml:Advice xmlns:saml=""/>"#)]),
            Expect::ParseError(NOT_BOUND),
        ),
        (
            "an empty prefix",
            doc(&[(
                "AfterIssuer",
                r#"<:Issuer xmlns="urn:oasis:names:tc:SAML:2.0:assertion">https://idp.example.org</:Issuer>"#,
            )]),
            Expect::ParseError(NOT_BOUND),
        ),
    ]);
}

#[test]
fn the_prefixes_xml_and_xmlns_are_reserved() {
    assert_cases(vec![
        (
            "xml bound to the assertion namespace",
            doc(&[(
                "AfterIssuer",
                concat!(
                    r#"<xml:Issuer xmlns:xml="urn:oasis:names:tc:SAML:2.0:assertion">"#,
                    "https://idp.example.org</xml:Issuer>",
                ),
            )]),
            Expect::ParseError(DECLARATION),
        ),
        (
            "xmlns bound to a namespace",
            doc(&[(
                "AfterIssuer",
                r#"<saml:Advice xmlns:xmlns="urn:example:other"/>"#,
            )]),
            Expect::ParseError(DECLARATION),
        ),
        (
            "a declaration without a prefix behind the colon",
            doc(&[(
                "AfterIssuer",
                r#"<saml:Advice xmlns:="urn:example:other"/>"#,
            )]),
            Expect::ParseError(DECLARATION),
        ),
        (
            "xml bound to the namespace it stands for",
            doc(&[(
                "AfterIssuer",
                concat!(
                    r#"<saml:Advice xmlns:xml="http://www.w3.org/XML/1998/namespace""#,
                    r#" xml:lang="en"/>"#,
                ),
            )]),
            unchanged(),
        ),
        (
            "xml used without a declaration",
            doc(&[(
                "AfterIssuer",
                r#"<saml:Advice xml:lang="en"/><xml:Issuer>https://idp.example.org</xml:Issuer>"#,
            )]),
            unchanged(),
        ),
    ]);
}

#[test]
fn attributes_are_the_ones_without_a_prefix() {
    assert_cases(vec![
        (
            "xmlns:ID on the Response, which has no ID",
            doc(&[(
                "ResponseAttributes",
                concat!(
                    r#" xmlns:ID="_r2" Version="2.0" IssueInstant="2026-01-01T00:00:00Z""#,
                    r#" Destination="https://sp.example.com/acs" InResponseTo="_q1""#,
                ),
            )]),
            Expect::Missing("Response/ID"),
        ),
        (
            "xmlns:Destination on the Response, which has no Destination",
            doc(&[(
                "ResponseAttributes",
                concat!(
                    r#" ID="_r1" Version="2.0" IssueInstant="2026-01-01T00:00:00Z""#,
                    r#" xmlns:Destination="https://sp.example.org/acs" InResponseTo="_q1""#,
                ),
            )]),
            Expect::Missing("Response/Destination"),
        ),
        (
            "namespace declarations behind the attributes of the Response",
            doc(&[(
                "ResponseAttributes",
                concat!(
                    r#" ID="_r1" Version="2.0" IssueInstant="2026-01-01T00:00:00Z""#,
                    r#" Destination="https://sp.example.com/acs" InResponseTo="_q1""#,
                    r#" xmlns:ID="_r2" xmlns:IssueInstant="2026-02-02T00:00:00Z""#,
                    r#" xmlns:Destination="https://sp.example.org/acs" xmlns:InResponseTo="_q2""#,
                ),
            )]),
            unchanged(),
        ),
        (
            "attributes with a prefix behind the attributes of the Response",
            doc(&[(
                "ResponseAttributes",
                concat!(
                    r#" xmlns:x="urn:example:other""#,
                    r#" ID="_r1" Version="2.0" IssueInstant="2026-01-01T00:00:00Z""#,
                    r#" Destination="https://sp.example.com/acs" InResponseTo="_q1""#,
                    r#" x:ID="_r2" x:IssueInstant="2026-02-02T00:00:00Z""#,
                    r#" x:Destination="https://sp.example.org/acs" x:InResponseTo="_q2""#,
                    r#" samlp:ID="_r3" saml:Destination="https://sp.example.net/acs""#,
                ),
            )]),
            unchanged(),
        ),
        (
            "xmlns:InResponseTo on the Response, which has no InResponseTo",
            doc(&[(
                "ResponseAttributes",
                concat!(
                    r#" ID="_r1" Version="2.0" IssueInstant="2026-01-01T00:00:00Z""#,
                    r#" Destination="https://sp.example.com/acs" xmlns:InResponseTo="_q2""#,
                ),
            )]),
            changed(|response| response.in_response_to = None),
        ),
        (
            "xmlns:Value on the StatusCode, which has no Value",
            doc(&[(
                "Status",
                concat!(
                    "<samlp:Status>",
                    r#"<samlp:StatusCode xmlns:Value="urn:oasis:names:tc:SAML:2.0:status:Success"/>"#,
                    "</samlp:Status>",
                ),
            )]),
            changed(|response| response.status = StatusCode::Responder),
        ),
        (
            "Value with a prefix behind the Value of the StatusCode",
            doc(&[(
                "Status",
                concat!(
                    "<samlp:Status>",
                    r#"<samlp:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Success""#,
                    r#" samlp:Value="urn:oasis:names:tc:SAML:2.0:status:Responder"/>"#,
                    "</samlp:Status>",
                ),
            )]),
            unchanged(),
        ),
        (
            "xmlns:ID on the Assertion, which has no ID",
            doc(&[(
                "AssertionAttributes",
                r#" xmlns:ID="_a2" Version="2.0" IssueInstant="2026-01-01T00:00:01Z""#,
            )]),
            // An Assertion without ID is not returned.
            changed(|response| response.assertion = None),
        ),
        (
            "attributes with a prefix behind the attributes of the Assertion",
            doc(&[(
                "AssertionAttributes",
                concat!(
                    r#" ID="_a1" Version="2.0" IssueInstant="2026-01-01T00:00:01Z""#,
                    r#" saml:ID="_a2" saml:IssueInstant="2026-02-02T00:00:00Z""#,
                    r#" xmlns:IssueInstant="2026-03-03T00:00:00Z""#,
                ),
            )]),
            unchanged(),
        ),
        (
            "Format with a prefix behind the Format of the NameID",
            doc(&[(
                "Subject",
                concat!(
                    "<saml:Subject>",
                    r#"<saml:NameID Format="urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress""#,
                    r#" saml:Format="urn:oasis:names:tc:SAML:2.0:nameid-format:persistent""#,
                    r#" xmlns:Format="urn:oasis:names:tc:SAML:2.0:nameid-format:transient">"#,
                    "alice@example.com</saml:NameID>",
                    "</saml:Subject>",
                ),
            )]),
            unchanged(),
        ),
        (
            "NotBefore and NotOnOrAfter with a prefix behind the ones of the Conditions",
            doc(&[(
                "Conditions",
                concat!(
                    r#"<saml:Conditions NotBefore="2026-01-01T00:00:00Z""#,
                    r#" NotOnOrAfter="2026-01-01T00:05:00Z""#,
                    r#" saml:NotBefore="2026-02-02T00:00:00Z" saml:NotOnOrAfter="2026-02-02T00:05:00Z""#,
                    r#" xmlns:NotBefore="2026-03-03T00:00:00Z" xmlns:NotOnOrAfter="2026-03-03T00:05:00Z">"#,
                    "<saml:AudienceRestriction>",
                    "<saml:Audience>https://sp.example.com</saml:Audience>",
                    "</saml:AudienceRestriction>",
                    "</saml:Conditions>",
                ),
            )]),
            unchanged(),
        ),
        (
            "xmlns:NotBefore on the Conditions, which have no NotBefore",
            doc(&[(
                "Conditions",
                concat!(
                    r#"<saml:Conditions xmlns:NotBefore="2026-01-01T00:00:00Z""#,
                    r#" NotOnOrAfter="2026-01-01T00:05:00Z"/>"#,
                ),
            )]),
            Expect::Missing("Conditions/NotBefore"),
        ),
        (
            "SessionIndex with a prefix behind the one of the AuthnStatement",
            doc(&[(
                "AuthnStatement",
                concat!(
                    r#"<saml:AuthnStatement AuthnInstant="2026-01-01T00:00:01Z" SessionIndex="_s1""#,
                    r#" saml:SessionIndex="_s2" xmlns:SessionIndex="_s3"/>"#,
                ),
            )]),
            unchanged(),
        ),
        (
            "Name with a prefix behind the Name of the Attribute",
            doc(&[(
                "AttributeStatement",
                concat!(
                    r#"<saml:AttributeStatement><saml:Attribute Name="role""#,
                    r#" saml:Name="team" xmlns:Name="group">"#,
                    "<saml:AttributeValue>member</saml:AttributeValue>",
                    "</saml:Attribute></saml:AttributeStatement>",
                ),
            )]),
            unchanged(),
        ),
        (
            "xmlns:Name on the Attribute, which has no Name",
            doc(&[(
                "AttributeStatement",
                concat!(
                    r#"<saml:AttributeStatement><saml:Attribute xmlns:Name="role">"#,
                    "<saml:AttributeValue>member</saml:AttributeValue>",
                    "</saml:Attribute></saml:AttributeStatement>",
                ),
            )]),
            changed_assertion(|assertion| assertion.attributes.clear()),
        ),
    ]);
}

/// `doc` with `attributes` added to the first start tag of `tag`.
fn with_attributes(doc: &str, tag: &str, attributes: &str) -> String {
    let open = format!("<{tag}");
    let mut from = 0;
    loop {
        let start = from
            + doc[from..]
                .find(&open)
                .unwrap_or_else(|| panic!("no element {tag} in {doc}"));
        let after_name = start + open.len();
        // `<saml:Attribute` is also how `<saml:AttributeValue` begins.
        if doc[after_name..].starts_with([' ', '>', '/']) {
            return format!("{} {attributes}{}", &doc[..after_name], &doc[after_name..]);
        }
        from = after_name;
    }
}

#[test]
fn an_attribute_that_cannot_be_read_is_a_parse_error_on_every_element() {
    // The fixture with an element the reader does not use in the
    // Response and in the Assertion.
    let plain = doc(&[
        (
            "AfterIssuer",
            r#"<x:Hint xmlns:x="urn:example:other"><x:Value>1</x:Value></x:Hint>"#,
        ),
        ("AfterSubject", "<saml:Advice></saml:Advice>"),
    ]);
    let tags = [
        // The elements at a position, and the ones in their place that
        // the reader does not use.
        "samlp:Response",
        "saml:Issuer",
        "x:Hint",
        "samlp:Status",
        "samlp:StatusCode",
        "saml:Assertion",
        "saml:Subject",
        "saml:NameID",
        "saml:Advice",
        "saml:Conditions",
        "saml:AudienceRestriction",
        "saml:Audience",
        "saml:AuthnStatement",
        "saml:AttributeStatement",
        "saml:Attribute",
        "saml:AttributeValue",
        // Elements inside an element that is skipped.
        "x:Value",
        "saml:AuthnContext",
        "saml:AuthnContextClassRef",
    ];
    // An attribute written twice, one without a value, one whose value
    // is not quoted and one with a malformed reference in its value.
    let unreadable = [
        r#"extra="1" extra="2""#,
        "extra",
        "extra=1",
        r#"extra="a & b""#,
    ];

    let mut cases: Vec<Case> = vec![("the fixture", plain.clone(), unchanged())];
    for tag in tags {
        cases.push((
            tag,
            with_attributes(&plain, tag, r#"extra="1""#),
            unchanged(),
        ));
        for attributes in unreadable {
            cases.push((
                tag,
                with_attributes(&plain, tag, attributes),
                Expect::ParseError(""),
            ));
        }
    }
    assert_cases(cases);
}

// ── The root element and what follows it ─────────────────────────────────────

#[test]
fn the_root_element_is_the_response() {
    let inside_another_element = format!("<x>{}</x>", plain());
    let in_the_assertion_namespace = plain()
        .replace("<samlp:Response ", "<saml:Response ")
        .replace("</samlp:Response>", "</saml:Response>");
    let in_no_namespace = plain()
        .replace("<samlp:Response ", "<Response ")
        .replace("</samlp:Response>", "</Response>");
    let in_another_namespace = plain().replace(
        r#"xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol""#,
        r#"xmlns:samlp="urn:example:other""#,
    );
    let another_protocol_element = plain()
        .replace("<samlp:Response ", "<samlp:LogoutResponse ")
        .replace("</samlp:Response>", "</samlp:LogoutResponse>");
    assert_cases(vec![
        (
            "another element",
            "<x/>".to_string(),
            Expect::ParseError(ROOT),
        ),
        (
            "a Response inside another element",
            inside_another_element,
            Expect::ParseError(ROOT),
        ),
        (
            "a Response in the assertion namespace",
            in_the_assertion_namespace,
            Expect::ParseError(ROOT),
        ),
        (
            "a Response in no namespace",
            in_no_namespace,
            Expect::ParseError(ROOT),
        ),
        (
            "a Response in another namespace",
            in_another_namespace,
            Expect::ParseError(ROOT),
        ),
        (
            "another element of the protocol namespace",
            another_protocol_element,
            Expect::ParseError(ROOT),
        ),
        (
            "an Assertion",
            OTHER_ASSERTION.replacen(
                "<saml:Assertion ",
                r#"<saml:Assertion xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion" "#,
                1,
            ),
            Expect::ParseError(ROOT),
        ),
    ]);
}

#[test]
fn an_element_behind_the_root_element_is_a_parse_error() {
    let second_response = plain().replace("_r1", "_r2");
    let empty_root = concat!(
        r#"<samlp:Response xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol""#,
        r#" ID="_r1" Version="2.0" IssueInstant="2026-01-01T00:00:00Z""#,
        r#" Destination="https://sp.example.com/acs"/>"#,
    );
    assert_cases(vec![
        (
            "an element the reader does not use",
            doc(&[("AfterRoot", "<x/>")]),
            Expect::ParseError(AFTER_ROOT),
        ),
        (
            "a second Response",
            doc(&[("AfterRoot", &second_response)]),
            Expect::ParseError(AFTER_ROOT),
        ),
        (
            "an Assertion behind a Response that has none",
            doc(&[
                ("Assertion", ""),
                (
                    "AfterRoot",
                    &OTHER_ASSERTION.replacen(
                        "<saml:Assertion ",
                        r#"<saml:Assertion xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion" "#,
                        1,
                    ),
                ),
            ]),
            Expect::ParseError(AFTER_ROOT),
        ),
        (
            "an element behind a comment behind the root",
            doc(&[("AfterRoot", "\n<!-- c -->\n<x></x>")]),
            Expect::ParseError(AFTER_ROOT),
        ),
        (
            "an element behind a root that is an empty-element tag",
            format!(
                "{empty_root}<saml:Issuer xmlns:saml=\"urn:oasis:names:tc:SAML:2.0:assertion\">https://idp.example.org</saml:Issuer>"
            ),
            Expect::ParseError(AFTER_ROOT),
        ),
        (
            "a root that is an empty-element tag",
            empty_root.to_string(),
            Expect::Missing("Response/Issuer"),
        ),
    ]);
}

// ── Elements the schema allows once ──────────────────────────────────────────

#[test]
fn a_second_element_where_the_schema_allows_one_is_a_parse_error() {
    assert_cases(vec![
        (
            "a second Issuer in the Response",
            doc(&[(
                "AfterIssuer",
                "<saml:Issuer>https://idp.example.org</saml:Issuer>",
            )]),
            Expect::ParseError("more than one Response/Issuer element"),
        ),
        (
            "a second Issuer in the Response, the first one without text",
            doc(&[(
                "Issuer",
                "<saml:Issuer/><saml:Issuer>https://idp.example.com</saml:Issuer>",
            )]),
            Expect::ParseError("more than one Response/Issuer element"),
        ),
        (
            "a second Issuer in the Response, itself without text",
            doc(&[("AfterAssertion", "<saml:Issuer/>")]),
            Expect::ParseError("more than one Response/Issuer element"),
        ),
        (
            "a second Status",
            doc(&[(
                "AfterAssertion",
                concat!(
                    "<samlp:Status>",
                    r#"<samlp:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Responder"/>"#,
                    "</samlp:Status>",
                ),
            )]),
            Expect::ParseError("more than one Response/Status element"),
        ),
        (
            "a second StatusCode in the Status",
            doc(&[(
                "Status",
                concat!(
                    "<samlp:Status>",
                    r#"<samlp:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Responder"/>"#,
                    r#"<samlp:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Success"/>"#,
                    "</samlp:Status>",
                ),
            )]),
            Expect::ParseError("more than one Status/StatusCode element"),
        ),
        (
            "a second Issuer in the Assertion",
            doc(&[(
                "AfterSubject",
                "<saml:Issuer>https://idp.example.org</saml:Issuer>",
            )]),
            Expect::ParseError("more than one Assertion/Issuer element"),
        ),
        (
            "a second Subject",
            doc(&[(
                "AfterSubject",
                "<saml:Subject><saml:NameID>bob@example.org</saml:NameID></saml:Subject>",
            )]),
            Expect::ParseError("more than one Assertion/Subject element"),
        ),
        (
            "a second Subject, itself empty",
            doc(&[("AfterAttributeStatement", "<saml:Subject/>")]),
            Expect::ParseError("more than one Assertion/Subject element"),
        ),
        (
            "a second NameID in the Subject",
            doc(&[(
                "Subject",
                concat!(
                    "<saml:Subject><saml:NameID>alice@example.com</saml:NameID>",
                    "<saml:NameID>bob@example.org</saml:NameID></saml:Subject>",
                ),
            )]),
            Expect::ParseError("more than one Subject/NameID element"),
        ),
        (
            "Conditions twice",
            doc(&[(
                "AfterAttributeStatement",
                concat!(
                    r#"<saml:Conditions NotBefore="2026-02-02T00:00:00Z""#,
                    r#" NotOnOrAfter="2026-02-02T00:05:00Z"/>"#,
                ),
            )]),
            Expect::ParseError("more than one Assertion/Conditions element"),
        ),
    ]);
}

#[test]
fn a_second_assertion_is_a_parse_error() {
    let empty_assertion =
        r#"<saml:Assertion ID="_a2" Version="2.0" IssueInstant="2026-02-02T00:00:00Z"/>"#;
    assert_cases(vec![
        (
            "two Assertions",
            doc(&[("AfterAssertion", OTHER_ASSERTION)]),
            Expect::ParseError("more than one Response/Assertion element"),
        ),
        (
            "an Assertion that is an empty-element tag behind an Assertion",
            doc(&[("AfterAssertion", empty_assertion)]),
            Expect::ParseError("more than one Response/Assertion element"),
        ),
        (
            "an Assertion behind an Assertion that is an empty-element tag",
            doc(&[("Assertion", &format!("{empty_assertion}{ASSERTION}"))]),
            Expect::ParseError("more than one Response/Assertion element"),
        ),
    ]);
}

#[test]
fn an_encrypted_assertion_is_a_parse_error() {
    let encrypted = concat!(
        "<saml:EncryptedAssertion>",
        r#"<xenc:EncryptedData xmlns:xenc="http://www.w3.org/2001/04/xmlenc#">"#,
        "<xenc:CipherData><xenc:CipherValue>AAAA</xenc:CipherValue></xenc:CipherData>",
        "</xenc:EncryptedData></saml:EncryptedAssertion>",
    );
    assert_cases(vec![
        (
            "an EncryptedAssertion and no Assertion",
            doc(&[("Assertion", encrypted)]),
            Expect::ParseError(ENCRYPTED),
        ),
        (
            "an EncryptedAssertion behind an Assertion",
            doc(&[("AfterAssertion", encrypted)]),
            Expect::ParseError(ENCRYPTED),
        ),
        (
            "an EncryptedAssertion in front of an Assertion",
            doc(&[("AfterIssuer", encrypted)]),
            Expect::ParseError(ENCRYPTED),
        ),
        (
            "an EncryptedAssertion in another namespace",
            doc(&[(
                "AfterAssertion",
                r#"<x:EncryptedAssertion xmlns:x="urn:example:other"/>"#,
            )]),
            unchanged(),
        ),
    ]);
}

// ── Attribute values ─────────────────────────────────────────────────────────

#[test]
fn an_attribute_value_belongs_to_the_attribute_it_is_a_child_of() {
    assert_cases(vec![
        (
            "an AttributeValue behind an Attribute that is an empty-element tag",
            doc(&[(
                "AttributeStatement",
                concat!(
                    r#"<saml:AttributeStatement><saml:Attribute Name="role"/>"#,
                    "<saml:AttributeValue>owner</saml:AttributeValue>",
                    "</saml:AttributeStatement>",
                ),
            )]),
            changed_assertion(|assertion| assertion.attributes.clear()),
        ),
        (
            "an Attribute without Name behind an Attribute that is an empty-element tag",
            doc(&[(
                "AttributeStatement",
                concat!(
                    r#"<saml:AttributeStatement><saml:Attribute Name="role"/>"#,
                    "<saml:Attribute><saml:AttributeValue>owner</saml:AttributeValue>",
                    "</saml:Attribute></saml:AttributeStatement>",
                ),
            )]),
            changed_assertion(|assertion| assertion.attributes.clear()),
        ),
        (
            "an AttributeValue in a later AttributeStatement",
            doc(&[(
                "AttributeStatement",
                concat!(
                    r#"<saml:AttributeStatement><saml:Attribute Name="role"/>"#,
                    "</saml:AttributeStatement><saml:AttributeStatement>",
                    "<saml:AttributeValue>owner</saml:AttributeValue>",
                    "</saml:AttributeStatement>",
                ),
            )]),
            changed_assertion(|assertion| assertion.attributes.clear()),
        ),
        (
            "an AttributeValue in the AttributeStatement, behind an Attribute with a value",
            doc(&[(
                "AttributeStatement",
                concat!(
                    r#"<saml:AttributeStatement><saml:Attribute Name="role">"#,
                    "<saml:AttributeValue>member</saml:AttributeValue></saml:Attribute>",
                    r#"<saml:Attribute Name="team"/>"#,
                    "<saml:AttributeValue>owner</saml:AttributeValue>",
                    "</saml:AttributeStatement>",
                ),
            )]),
            unchanged(),
        ),
    ]);
}

// ── Time ─────────────────────────────────────────────────────────────────────

/// `count` namespace declarations, each for a prefix of its own.
fn declarations(count: usize) -> String {
    (0..count)
        .map(|n| format!(r#" xmlns:p{n}="urn:example:other""#))
        .collect()
}

/// The shorter of two readings of `document`, which reads as [`plain`].
fn reading_time(document: &str) -> Duration {
    let mut shortest = Duration::MAX;
    for _ in 0..2 {
        let start = Instant::now();
        let read = Response::from_xml(document.as_bytes());
        shortest = shortest.min(start.elapsed());
        assert_eq!(read.ok(), Some(plain_response()));
    }
    shortest
}

#[test]
fn the_declarations_in_scope_do_not_multiply_the_time_to_read_a_document() {
    // Two documents of the same size and with the same elements: 24,000
    // namespace declarations and 100,000 elements that are skipped. In
    // the first the declarations are on an element of their own, so they
    // are in scope of nothing else. In the second they are on the root
    // element, in scope of every element of the document. Reading a
    // document takes time in proportion to its size, so the second may
    // take a few times as long as the first, but not its number of
    // declarations times as long.
    let declarations = declarations(24_000);
    let skipped = "<e/>".repeat(100_000);
    let out_of_scope = doc(&[
        ("AfterIssuer", &format!("<e{declarations}/>")),
        ("AfterAssertion", &skipped),
    ]);
    let in_scope = doc(&[
        (
            "ResponseAttributes",
            &format!("{}{declarations}", default_part("ResponseAttributes")),
        ),
        ("AfterIssuer", "<e/>"),
        ("AfterAssertion", &skipped),
    ]);
    let baseline = reading_time(&out_of_scope);
    let measured = reading_time(&in_scope);
    assert!(
        measured < baseline * 20 + Duration::from_millis(200),
        "declarations out of scope: {baseline:?}, in scope: {measured:?}"
    );
}
