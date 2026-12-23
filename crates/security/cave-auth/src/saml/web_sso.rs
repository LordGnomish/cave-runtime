// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The service provider's side of the Web Browser SSO profile (SAML 2.0
//! Profiles, section 4.1.4): from the octets of a `Response` to the subject
//! that is signed in.
//!
//! [`verify_response`] checks, in this order:
//!
//! 1. The document is a `Response` with one `Assertion`, which is its child.
//!    An `Assertion` anywhere else, for example in `Extensions` or `Advice`,
//!    is refused, as is an `EncryptedAssertion`.
//! 2. The `Response`, the `Assertion` or both are signed by the provider,
//!    see [`super::xml_signature`]. A signature that is there is valid.
//! 3. `Version`, `Status`, `Destination`, `InResponseTo` and `Issuer` of the
//!    `Response`.
//! 4. `Version`, `IssueInstant` and `Issuer` of the `Assertion`; one bearer
//!    confirmation with the recipient, the request and a time that is not
//!    over; the conditions, with this service in every audience restriction;
//!    a statement about a sign-in whose session is not over.
//!
//! Not supported, and refused: encrypted assertions, names and attributes,
//! holder-of-key confirmation, conditions other than the ones of the core
//! specification. `ProxyRestriction` is for a party that issues further
//! assertions, which nothing here does. The address in `SubjectLocality` and
//! in `SubjectConfirmationData` is not compared.

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, Utc};

use super::response::StatusCode;
use super::xml_signature::{TrustedKey, verify_element};
use super::xml_tree::{ElementId, Tree};
use super::{NameIdFormat, SamlError, SamlSubject, ns};

/// How far the clocks of the two parties may be apart, as in
/// [`Assertion::is_time_valid`](super::response::Assertion::is_time_valid).
const SKEW_SECONDS: i64 = 30;

const ENTITY: &str = "urn:oasis:names:tc:SAML:2.0:nameid-format:entity";

/// What a response has to be.
#[derive(Clone, Copy)]
pub struct ResponseCheck<'a> {
    /// The provider the user was sent to.
    pub idp_entity_id: &'a str,
    /// The keys of that provider, from its metadata.
    pub idp_keys: &'a [TrustedKey],
    /// This service.
    pub sp_entity_id: &'a str,
    /// The address the response has arrived at.
    pub acs_url: &'a str,
    /// The ID of the request this is the answer to; `None` for a sign-in
    /// that the provider has started.
    pub in_response_to: Option<&'a str>,
    pub now: DateTime<Utc>,
}

/// A response that was accepted.
#[derive(Debug, Clone)]
pub struct VerifiedResponse {
    pub subject: SamlSubject,
    /// The ID of the assertion. It is good for one sign-in (Profiles section
    /// 4.1.4.5): the caller keeps it until [`Self::not_on_or_after`] and
    /// refuses it when it comes again. For an answer to a request it is
    /// enough that the request is answered once.
    pub assertion_id: String,
    /// The end of the confirmation, with the tolerance for clocks.
    pub not_on_or_after: DateTime<Utc>,
}

fn addressed(reason: &str) -> SamlError {
    SamlError::WrongDestination(reason.to_owned())
}

fn missing(name: &str) -> SamlError {
    SamlError::MissingField(name.to_owned())
}

/// The one child element with this name.
fn one(tree: &Tree, parent: ElementId, name: (&str, &str)) -> Result<ElementId, SamlError> {
    match tree.named(parent, name).as_slice() {
        [child] => Ok(*child),
        [] => Err(missing(name.1)),
        _ => Err(SamlError::Parse(format!("more than one {}", name.1))),
    }
}

fn time(tree: &Tree, element: ElementId, name: &str) -> Result<Option<DateTime<Utc>>, SamlError> {
    tree.attribute(element, name)
        .map(|text| {
            DateTime::parse_from_rfc3339(text)
                .map(|time| time.with_timezone(&Utc))
                .map_err(|e| SamlError::Parse(format!("{name}: {e}")))
        })
        .transpose()
}

/// Checks `Version`, and an `IssueInstant` that is not in the future.
fn check_message(tree: &Tree, element: ElementId, now: DateTime<Utc>) -> Result<(), SamlError> {
    if tree.attribute(element, "Version") != Some("2.0") {
        return Err(SamlError::Other("Version is not 2.0".into()));
    }
    let issued = time(tree, element, "IssueInstant")?.ok_or_else(|| missing("IssueInstant"))?;
    if issued > now + Duration::seconds(SKEW_SECONDS) {
        return Err(SamlError::Expired);
    }
    Ok(())
}

/// Checks an `Issuer` (Profiles section 4.1.4.2).
fn check_issuer(tree: &Tree, issuer: ElementId, expected: &str) -> Result<(), SamlError> {
    let entity = tree
        .attribute(issuer, "Format")
        .is_none_or(|format| format == ENTITY);
    if !entity || expected.is_empty() || tree.text(issuer)? != expected {
        return Err(addressed("the issuer is not the identity provider"));
    }
    Ok(())
}

/// Verifies a response of an identity provider. See the module for what is
/// checked.
pub fn verify_response(
    document: &[u8],
    check: &ResponseCheck<'_>,
) -> Result<VerifiedResponse, SamlError> {
    let tree = Tree::parse(document)?;
    let response = tree.root();
    if tree.name(response) != (ns::SAML_PROTOCOL, "Response") {
        return Err(SamlError::Parse(
            "the root element is not a Response".into(),
        ));
    }
    const ASSERTION: (&str, &str) = (ns::SAML_ASSERTION, "Assertion");
    let count = |wanted: (&str, &str)| tree.all().filter(|id| tree.name(*id) == wanted).count();
    if count((ns::SAML_ASSERTION, "EncryptedAssertion")) > 0 {
        return Err(SamlError::Other(
            "an EncryptedAssertion is not supported".into(),
        ));
    }
    if count(ASSERTION) > 1 {
        return Err(SamlError::Parse("more than one Assertion".into()));
    }
    let assertion = one(&tree, response, ASSERTION)?;

    let response_signed = verify_element(&tree, response, check.idp_keys)?.is_some();
    let assertion_signed = verify_element(&tree, assertion, check.idp_keys)?.is_some();
    if !response_signed && !assertion_signed {
        return Err(SamlError::InvalidSignature(
            "neither the Response nor the Assertion is signed".into(),
        ));
    }

    check_response(&tree, response, response_signed, check)?;
    check_assertion(&tree, assertion, check)
}

fn check_response(
    tree: &Tree,
    response: ElementId,
    signed: bool,
    check: &ResponseCheck<'_>,
) -> Result<(), SamlError> {
    check_message(tree, response, check.now)?;
    let status = one(tree, response, (ns::SAML_PROTOCOL, "Status"))?;
    let code = one(tree, status, (ns::SAML_PROTOCOL, "StatusCode"))?;
    if tree.attribute(code, "Value") != Some(StatusCode::Success.as_urn()) {
        return Err(SamlError::Other("Response status is not Success".into()));
    }
    match tree.attribute(response, "Destination") {
        Some(destination) if destination == check.acs_url => {}
        // Bindings section 3.5.5.2.
        None if !signed => {}
        _ => return Err(addressed("Destination is not this address")),
    }
    // What the assertion says about the request is checked in any case.
    let in_response_to = tree.attribute(response, "InResponseTo");
    if in_response_to.is_some() && in_response_to != check.in_response_to {
        return Err(addressed("InResponseTo is not the request"));
    }
    match tree
        .named(response, (ns::SAML_ASSERTION, "Issuer"))
        .as_slice()
    {
        [] => Ok(()),
        [issuer] => check_issuer(tree, *issuer, check.idp_entity_id),
        _ => Err(SamlError::Parse("more than one Issuer".into())),
    }
}

fn check_assertion(
    tree: &Tree,
    assertion: ElementId,
    check: &ResponseCheck<'_>,
) -> Result<VerifiedResponse, SamlError> {
    let own = |name: &'static str| (ns::SAML_ASSERTION, name);
    check_message(tree, assertion, check.now)?;
    let issuer = one(tree, assertion, own("Issuer"))?;
    check_issuer(tree, issuer, check.idp_entity_id)?;

    let subject = one(tree, assertion, own("Subject"))?;
    let name_id = one(tree, subject, own("NameID"))?;
    let name = tree.text(name_id)?;
    if name.is_empty() {
        return Err(missing("NameID"));
    }
    let not_on_or_after = tree
        .named(subject, own("SubjectConfirmation"))
        .into_iter()
        .filter_map(|confirmation| confirmed_until(tree, confirmation, check))
        .max()
        .ok_or_else(|| addressed("no bearer confirmation for this request, address and time"))?;

    check_conditions(tree, one(tree, assertion, own("Conditions"))?, check)?;

    let statements = tree.named(assertion, own("AuthnStatement"));
    if statements.is_empty() {
        return Err(missing("AuthnStatement"));
    }
    let mut session_index = None;
    for statement in statements {
        if time(tree, statement, "SessionNotOnOrAfter")?.is_some_and(|end| end <= check.now) {
            return Err(SamlError::Expired);
        }
        session_index = session_index.or(tree.attribute(statement, "SessionIndex"));
    }

    let format = tree
        .attribute(name_id, "Format")
        .and_then(NameIdFormat::from_urn)
        .unwrap_or(NameIdFormat::Unspecified);
    let assertion_id = tree
        .attribute(assertion, "ID")
        .filter(|id| !id.is_empty())
        .ok_or_else(|| missing("Assertion/ID"))?;
    Ok(VerifiedResponse {
        subject: SamlSubject {
            name_id: name.to_owned(),
            name_id_format: format,
            issuer: check.idp_entity_id.to_owned(),
            attributes: attributes(tree, assertion)?,
            session_index: session_index.map(str::to_owned),
        },
        assertion_id: assertion_id.to_owned(),
        not_on_or_after,
    })
}

/// The end of a bearer confirmation, if it is one for `check` (Profiles
/// section 4.1.4.2): recipient and end are there, there is no start, and the
/// request is named exactly if there was one.
fn confirmed_until(
    tree: &Tree,
    confirmation: ElementId,
    check: &ResponseCheck<'_>,
) -> Option<DateTime<Utc>> {
    use super::assertion::SubjectConfirmationMethod::Bearer;

    if tree.attribute(confirmation, "Method") != Some(Bearer.as_urn()) {
        return None;
    }
    let data = one(
        tree,
        confirmation,
        (ns::SAML_ASSERTION, "SubjectConfirmationData"),
    )
    .ok()?;
    let end = time(tree, data, "NotOnOrAfter").ok()?? + Duration::seconds(SKEW_SECONDS);
    let valid = check.now < end
        && tree.attribute(data, "NotBefore").is_none()
        && tree.attribute(data, "Recipient") == Some(check.acs_url)
        && tree.attribute(data, "InResponseTo") == check.in_response_to;
    valid.then_some(end)
}

/// Checks the conditions (Core section 2.5.1). One that is not known makes
/// the assertion neither valid nor invalid, so it is not used.
fn check_conditions(
    tree: &Tree,
    conditions: ElementId,
    check: &ResponseCheck<'_>,
) -> Result<(), SamlError> {
    let skew = Duration::seconds(SKEW_SECONDS);
    let early = time(tree, conditions, "NotBefore")?.is_some_and(|start| check.now + skew < start);
    let late = time(tree, conditions, "NotOnOrAfter")?.is_some_and(|end| check.now >= end + skew);
    if early || late {
        return Err(SamlError::Expired);
    }
    let mut restricted = false;
    for condition in tree.children(conditions) {
        match tree.name(condition) {
            (ns::SAML_ASSERTION, "AudienceRestriction") => {
                let audiences = tree.named(condition, (ns::SAML_ASSERTION, "Audience"));
                let mut names = Vec::with_capacity(audiences.len());
                for audience in audiences {
                    names.push(tree.text(audience)?);
                }
                if check.sp_entity_id.is_empty() || !names.contains(&check.sp_entity_id) {
                    return Err(addressed("the audience is another service"));
                }
                restricted = true;
            }
            (ns::SAML_ASSERTION, "OneTimeUse" | "ProxyRestriction") => {}
            (_, name) => {
                return Err(SamlError::Other(format!(
                    "the condition {name} is not supported"
                )));
            }
        }
    }
    if restricted {
        Ok(())
    } else {
        Err(missing("AudienceRestriction"))
    }
}

fn attributes(
    tree: &Tree,
    assertion: ElementId,
) -> Result<BTreeMap<String, Vec<String>>, SamlError> {
    let mut attributes: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for statement in tree.named(assertion, (ns::SAML_ASSERTION, "AttributeStatement")) {
        for attribute in tree.children(statement) {
            if tree.name(attribute) != (ns::SAML_ASSERTION, "Attribute") {
                return Err(SamlError::Other(format!(
                    "{} is not supported",
                    tree.name(attribute).1
                )));
            }
            let name = tree
                .attribute(attribute, "Name")
                .ok_or_else(|| missing("Attribute/Name"))?;
            let values = attributes.entry(name.to_owned()).or_default();
            for value in tree.named(attribute, (ns::SAML_ASSERTION, "AttributeValue")) {
                values.push(tree.text(value)?.to_owned());
            }
        }
    }
    Ok(attributes)
}
