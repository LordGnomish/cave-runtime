// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A response that is signed is still one for this service, this request
//! and this moment.

use crate::document::{
    ACS, Assertion, IDP, REQUEST, Response, SP, accepted, at, audience, check, check_with,
    conditions, confirmation, data, element, signer, status, subject,
};

fn with(change: impl FnOnce(&mut Assertion)) -> bool {
    let mut assertion = Assertion::default();
    change(&mut assertion);
    accepted(&assertion)
}

fn with_confirmation(confirmations: &str) -> bool {
    with(|it| it.subject = subject("alice", confirmations))
}

fn with_conditions(xml: String) -> bool {
    with(|it| it.conditions = xml)
}

#[test]
fn an_assertion_is_from_the_provider_that_was_asked() {
    assert!(with(|_| {}));
    assert!(!with(
        |it| it.issuer = element("Issuer", "https://idp.example.org")
    ));
    assert!(!with(|it| it.issuer = String::new()));
    let persistent = format!(
        r#"<saml:Issuer Format="urn:oasis:names:tc:SAML:2.0:nameid-format:persistent">{IDP}</saml:Issuer>"#
    );
    assert!(!with(|it| it.issuer = persistent));
}

#[test]
fn an_assertion_has_version_2_0_and_a_time() {
    let attributes = |text: String| with(|it| it.attributes = text);
    assert!(!attributes(format!(
        r#" IssueInstant="{}" Version="1.1""#,
        at(0)
    )));
    assert!(!attributes(format!(r#" IssueInstant="{}""#, at(0))));
    assert!(!attributes(r#" Version="2.0""#.into()));
    assert!(!attributes(r#" IssueInstant="today" Version="2.0""#.into()));
    assert!(!attributes(format!(
        r#" IssueInstant="{}" Version="2.0""#,
        at(600)
    )));
}

#[test]
fn an_assertion_is_for_this_service() {
    let audiences = |content: String| with_conditions(conditions(&at(-10), &at(300), &content));
    assert!(audiences(audience(&["https://other.example.com", SP])));
    assert!(!audiences(audience(&["https://other.example.com"])));
    assert!(!audiences(audience(&[])));
    assert!(!audiences(String::new()));
    // Every restriction has to be met (section 2.5.1.4).
    let both = [audience(&[SP]), audience(&["https://other.example.com"])].concat();
    assert!(!audiences(both));
    assert!(audiences([audience(&[SP]), audience(&[SP])].concat()));
}

#[test]
fn an_assertion_is_for_this_moment() {
    let times =
        |from: i64, to: i64| with_conditions(conditions(&at(from), &at(to), &audience(&[SP])));
    assert!(times(0, 1));
    // Half a minute is allowed for clocks that differ.
    assert!(times(20, 300));
    assert!(times(-300, -20));
    assert!(!times(40, 300));
    assert!(!times(-300, -40));
    assert!(!with_conditions(conditions(
        "now",
        &at(300),
        &audience(&[SP])
    )));
    // Both limits are optional.
    let open = format!("<saml:Conditions>{}</saml:Conditions>", audience(&[SP]));
    assert!(with_conditions(open));
    assert!(!with_conditions(String::new()));
}

#[test]
fn a_condition_that_is_not_understood_is_not_met() {
    // Section 2.5.1.1, step 3.
    let more = |content: &str| {
        with_conditions(conditions(
            &at(-10),
            &at(300),
            &format!("{}{content}", audience(&[SP])),
        ))
    };
    assert!(more("<saml:OneTimeUse></saml:OneTimeUse>"));
    assert!(more("<saml:ProxyRestriction></saml:ProxyRestriction>"));
    assert!(!more("<saml:Condition></saml:Condition>"));
    assert!(!more(r#"<x:Limit xmlns:x="urn:x"></x:Limit>"#));
}

#[test]
fn the_subject_is_confirmed_for_this_request_and_address() {
    assert!(with_confirmation(&confirmation(&data(REQUEST, ACS, 300))));
    for wrong in [
        data("_request-2", ACS, 300),
        data(REQUEST, "https://sp.example.org/acs", 300),
        data(REQUEST, "https://sp.example.com/acs/", 300),
        data(REQUEST, ACS, -40),
        // Each of the three is required (section 4.1.4.2).
        format!(
            r#"<saml:SubjectConfirmationData NotOnOrAfter="{}" Recipient="{ACS}"></saml:SubjectConfirmationData>"#,
            at(300)
        ),
        format!(
            r#"<saml:SubjectConfirmationData InResponseTo="{REQUEST}" Recipient="{ACS}"></saml:SubjectConfirmationData>"#
        ),
        format!(
            r#"<saml:SubjectConfirmationData InResponseTo="{REQUEST}" NotOnOrAfter="{}"></saml:SubjectConfirmationData>"#,
            at(300)
        ),
        // NotBefore must not be there.
        format!(
            r#"<saml:SubjectConfirmationData InResponseTo="{REQUEST}" NotBefore="{}" NotOnOrAfter="{}" Recipient="{ACS}"></saml:SubjectConfirmationData>"#,
            at(-10),
            at(300)
        ),
        String::new(),
    ] {
        assert!(!with_confirmation(&confirmation(&wrong)), "{wrong}");
        // One that is good is enough.
        let both = [confirmation(&wrong), confirmation(&data(REQUEST, ACS, 300))].concat();
        assert!(with_confirmation(&both), "{wrong}");
    }
    assert!(!with_confirmation(""));
    let holder_of_key = confirmation(&data(REQUEST, ACS, 300)).replace("bearer", "holder-of-key");
    assert!(!with_confirmation(&holder_of_key));
}

#[test]
fn the_subject_has_one_name() {
    let good = confirmation(&data(REQUEST, ACS, 300));
    let subject = |names: &str| {
        let xml = element("Subject", &format!("{names}{good}"));
        with(|it| it.subject = xml)
    };
    assert!(subject("<saml:NameID>alice</saml:NameID>"));
    assert!(!subject(""));
    assert!(!subject("<saml:NameID></saml:NameID>"));
    assert!(!subject(
        "<saml:NameID>alice</saml:NameID><saml:NameID>bob</saml:NameID>"
    ));
    assert!(!subject("<saml:EncryptedID></saml:EncryptedID>"));
    assert!(!subject(
        "<saml:NameID>al<saml:x></saml:x>ice</saml:NameID>"
    ));
}

#[test]
fn there_is_a_statement_of_a_sign_in() {
    assert!(!with(|it| it.statements = String::new()));
    let ends = |seconds: i64| {
        format!(
            r#"<saml:AuthnStatement AuthnInstant="{}" SessionNotOnOrAfter="{}"><saml:AuthnContext></saml:AuthnContext></saml:AuthnStatement>"#,
            at(0),
            at(seconds)
        )
    };
    assert!(with(|it| it.statements = ends(600)));
    assert!(!with(|it| it.statements = ends(-600)));
}

#[test]
fn an_encrypted_attribute_is_not_passed_over() {
    let more = "<saml:AttributeStatement><saml:EncryptedAttribute></saml:EncryptedAttribute></saml:AttributeStatement>";
    assert!(!with(|it| it.statements.push_str(more)));
}

#[test]
fn the_response_around_the_assertion_is_checked() {
    let response = |change: &dyn Fn(&mut Response)| {
        let mut unsigned = Response::with(Assertion::default().signed());
        change(&mut unsigned);
        let mut signed = Response::with(Assertion::default().xml(""));
        change(&mut signed);
        [
            check(&unsigned.xml("")).is_ok(),
            check(&signed.signed()).is_ok(),
        ]
    };
    assert_eq!(response(&|_| {}), [true; 2]);
    let other = || Some("https://sp.example.org/acs".to_owned());
    assert_eq!(response(&|it| it.destination = other()), [false; 2]);
    // Required in a message that is signed (Bindings, section 3.5.5.2).
    assert_eq!(response(&|it| it.destination = None), [true, false]);
    let request = || Some("_request-2".to_owned());
    assert_eq!(response(&|it| it.in_response_to = request()), [false; 2]);
    assert_eq!(response(&|it| it.version = "1.1".into()), [false; 2]);
    let issuer = r#"<saml:Issuer xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion">https://idp.example.org</saml:Issuer>"#;
    assert_eq!(response(&|it| it.issuer = issuer.into()), [false; 2]);
    let denied = "urn:oasis:names:tc:SAML:2.0:status:Responder";
    assert_eq!(response(&|it| it.status = status(denied)), [false; 2]);
    assert_eq!(response(&|it| it.status = String::new()), [false; 2]);
}

#[test]
fn a_response_without_an_assertion_or_with_an_encrypted_one_is_refused() {
    let encrypted = r#"<saml:EncryptedAssertion xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion"></saml:EncryptedAssertion>"#;
    assert!(check(&Response::with("").signed()).is_err());
    assert!(check(&Response::with(encrypted).signed()).is_err());
    let both = format!("{}{encrypted}", Assertion::default().xml(""));
    assert!(check(&Response::with(both).signed()).is_err());
}

#[test]
fn a_response_nobody_asked_for_says_so() {
    // Section 4.1.5: no InResponseTo.
    let keys = [signer().trusted()];
    let unsolicited = data(REQUEST, ACS, 300).replace(&format!(r#" InResponseTo="{REQUEST}""#), "");
    let assertion = Assertion {
        subject: subject("alice", &confirmation(&unsolicited)),
        ..Assertion::default()
    };
    let mut response = Response::with(assertion.signed());
    response.in_response_to = None;
    let xml = response.xml("");
    assert!(check_with(&xml, &keys, None).is_ok());
    assert!(check_with(&xml, &keys, Some(REQUEST)).is_err());
    let answer = Response::with(Assertion::default().signed()).xml("");
    assert!(check_with(&answer, &keys, None).is_err());
}

#[test]
fn the_result_names_the_assertion_and_its_end() {
    // For a list of the ones that were used: up to the last moment the
    // assertion is accepted.
    let verified = check(&Response::with(Assertion::default().signed()).xml("")).expect("accepted");
    assert_eq!(verified.assertion_id, "_assertion-1");
    assert_eq!(verified.not_on_or_after.timestamp(), 1_800_000_330);
}
