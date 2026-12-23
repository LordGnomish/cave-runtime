// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `saml::broker::SamlBroker`.

use cave_auth::saml::authn_request::AuthnRequest;
use cave_auth::saml::binding::{BINDING_POST, redirect_decode, redirect_encode};
use cave_auth::saml::bindings::http_redirect;
use cave_auth::saml::broker::SamlBroker;
use cave_auth::saml::metadata::EntityDescriptor;
use cave_auth::saml::response;
use cave_auth::saml::xml_signature::TrustedKey;

use crate::document::{ACS, Assertion, IDP, REQUEST, Response, SP, signer};

const SSO: &str = "https://idp.example.com/sso";

/// A broker that has sent one request, and the ID of it.
fn waiting() -> (SamlBroker, String) {
    let broker = SamlBroker::new();
    let (_, id) = broker
        .start_sp_initiated_login(SP, SSO, IDP, ACS)
        .expect("a request");
    (broker, id)
}

/// The document of [`crate::document`], around the clock and for `request`.
fn answer(request: &str) -> String {
    // The broker takes the time of the system, so the times of the document
    // are moved to it.
    let then = crate::document::now();
    let shift = chrono::Utc::now() - then;
    let moved = |text: &str| {
        let mut text = text.replace(REQUEST, request);
        for seconds in [-10, 0, 300] {
            let old = crate::document::at(seconds);
            let new = (then + shift + chrono::Duration::seconds(seconds))
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
            text = text.replace(&old, &new);
        }
        text
    };
    let default = Assertion::default();
    let assertion = Assertion {
        id: default.id.clone(),
        attributes: moved(&default.attributes),
        issuer: default.issuer.clone(),
        subject: moved(&default.subject),
        conditions: moved(&default.conditions),
        statements: moved(&default.statements),
    };
    let mut response = Response::with(assertion.signed());
    response.in_response_to = Some(request.into());
    // The assertion has its times already.
    moved(&response.xml(""))
}

fn keys() -> Vec<TrustedKey> {
    vec![signer().trusted()]
}

#[test]
fn an_answer_is_taken_once_for_a_request_that_was_sent() {
    let (broker, id) = waiting();
    let xml = answer(&id);
    let process = |xml: &str| broker.process_signed_response(xml.as_bytes(), &keys());
    assert!(process(&answer("_request-of-nobody")).is_err());
    assert!(process(&xml.replace("alice", "bob")).is_err());
    // An answer that is refused does not end the wait for the right one.
    assert_eq!(broker.in_flight_count(), 1);
    assert_eq!(process(&xml).expect("accepted").name_id, "alice");
    assert_eq!(broker.in_flight_count(), 0);
    assert!(process(&xml).is_err());
}

#[test]
fn an_answer_belongs_to_the_service_that_asked() {
    let broker = SamlBroker::new();
    for (service, address, provider) in [
        ("https://other.example.com", ACS, IDP),
        (SP, "https://sp.example.com/other", IDP),
        (SP, ACS, "https://other-idp.example.com"),
    ] {
        let (_, id) = broker
            .start_sp_initiated_login(service, SSO, provider, address)
            .expect("a request");
        let result = broker.process_signed_response(answer(&id).as_bytes(), &keys());
        assert!(result.is_err(), "{service} {address} {provider}");
    }
}

#[test]
fn a_parsed_response_is_for_the_service_that_asked() {
    // `process_response` leaves the signature to its caller, and nothing
    // else.
    let process = |audience: Option<&str>, destination: &str| {
        let (broker, id) = waiting();
        let mut assertion = response::Assertion::new(IDP, "alice");
        assertion.audiences = audience.map(str::to_owned).into_iter().collect();
        let response = response::Response::success(IDP, destination, Some(id), assertion);
        broker.process_response(response).is_ok()
    };
    assert!(process(Some(SP), ACS));
    assert!(!process(Some("https://other.example.com"), ACS));
    assert!(!process(None, ACS));
    assert!(!process(Some(SP), "https://sp.example.org/acs"));
}

#[test]
fn a_response_goes_to_an_address_of_the_metadata() {
    let broker = SamlBroker::new();
    let service = EntityDescriptor::new_sp(SP).add_endpoint(BINDING_POST, ACS);
    let accept =
        |request: AuthnRequest| broker.accept_registered_authn_request(request, SSO, &service);
    let good = accept(AuthnRequest::new(SP, SSO).with_acs_url(ACS)).expect("accepted");
    assert_eq!(good.acs_url.as_deref(), Some(ACS));
    // Without an address in the request it is the first one.
    let default = accept(AuthnRequest::new(SP, SSO)).expect("accepted");
    assert_eq!(default.acs_url.as_deref(), Some(ACS));

    let elsewhere = "https://sp.example.org/acs";
    assert!(accept(AuthnRequest::new(SP, SSO).with_acs_url(elsewhere)).is_err());
    assert!(accept(AuthnRequest::new("https://other.example.com", SSO)).is_err());
    assert!(accept(AuthnRequest::new(SP, "https://idp.example.org/sso")).is_err());
    assert!(accept(AuthnRequest::new(SP, "")).is_err());
    for minutes in [-10, 10] {
        let mut request = AuthnRequest::new(SP, SSO);
        request.issue_instant += chrono::Duration::minutes(minutes);
        assert!(accept(request).is_err(), "{minutes}");
    }
}

#[test]
fn a_deflated_message_has_a_limited_size() {
    let small = redirect_encode(&vec![b'a'; 100_000]).expect("encoded");
    let large = redirect_encode(&vec![b'a'; 5_000_000]).expect("encoded");
    assert!(large.len() < 20_000);
    assert!(redirect_decode(&small).is_ok());
    assert!(redirect_decode(&large).is_err());
    assert!(http_redirect::decode(&small).is_ok());
    assert!(http_redirect::decode(&large).is_err());
}
