// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A response as the subject token of a token exchange (RFC 8693): the
//! subject is the one of the signed assertion.

use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use cave_auth::token_exchange::grant::GRANT_TYPE;
use cave_auth::token_exchange::{
    ExchangePolicy, ExchangeRequest, SubjectTokenType, SubjectTokenVerifier, TokenExchanger,
    VerifiedToken,
};
use chrono::{DateTime, Utc};

use crate::document::{ACS, element};
use crate::document::{Assertion, IDP, REQUEST, Response, check, confirmation, data, subject};

struct Provider;

impl SubjectTokenVerifier for Provider {
    fn verify(
        &self,
        token: &str,
        _: SubjectTokenType,
        _: DateTime<Utc>,
    ) -> Result<VerifiedToken, String> {
        let xml = STANDARD.decode(token).map_err(|e| e.to_string())?;
        let xml = String::from_utf8(xml).map_err(|e| e.to_string())?;
        let response = check(&xml).map_err(|e| e.to_string())?;
        Ok(VerifiedToken {
            subject: response.subject.name_id,
            issuer: Some(IDP.into()),
            expires_at: response.not_on_or_after,
            issued_to: None,
            audience: vec![],
            bound_to: None,
            says_who_acts: false,
        })
    }
}

/// The subject and the actor of the token that is given for `xml` as both.
fn exchanged(xml: &str) -> (String, String) {
    let saml = SubjectTokenType::Saml2.as_uri().to_owned();
    let policy = ExchangePolicy::new();
    policy.allow("app", "api");
    let request = ExchangeRequest {
        grant_type: GRANT_TYPE.into(),
        client_id: "app".into(),
        subject_token: STANDARD.encode(xml),
        subject_token_type: saml.clone(),
        actor_token: Some(STANDARD.encode(xml)),
        actor_token_type: Some(saml),
        requested_token_type: None,
        audience: vec!["api".into()],
        resource: vec![],
        scope: vec![],
        proven_key: None,
    };
    let claims = TokenExchanger::new("https://sp.example.com", 300)
        .with_verifier(Arc::new(Provider))
        .exchange(request, &policy, Utc::now())
        .expect("exchanged")
        .claims;
    (claims.sub, claims.act.expect("an actor").sub)
}

#[test]
fn a_comment_in_the_name_does_not_end_it() {
    let assertion = Assertion {
        subject: subject("admin.smith", &confirmation(&data(REQUEST, ACS, 300))),
        ..Assertion::default()
    };
    // A comment is not part of the canonical form, so the signature stays
    // valid.
    let signed = assertion
        .signed()
        .replace("admin.smith", "admin<!-- -->.smith");
    let name = "admin.smith".to_owned();
    let response = Response::with(signed).xml("");
    assert_eq!(exchanged(&response), (name.clone(), name));
}

#[test]
fn a_name_outside_of_the_assertion_is_not_the_subject() {
    let mut response = Response::with(Assertion::default().signed());
    response.issuer.push_str(&format!(
        r#"<samlp:Extensions xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion">{}</samlp:Extensions>"#,
        element("NameID", "root")
    ));
    let name = "alice".to_owned();
    assert_eq!(exchanged(&response.xml("")), (name.clone(), name));
}
