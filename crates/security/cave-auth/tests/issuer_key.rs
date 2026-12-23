// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The key an issuer of credentials signs with comes from outside.

use axum::http::HeaderMap;
use cave_auth::oid4vc::issuance::credential_endpoint::{
    IssuanceTicket, IssueRequest, IssuerKeys, IssuerState, issue,
};
use cave_auth::oid4vc::vc::proof::verify_credential;
use cave_core::secret_key::SecretKey;

const ISSUER: &str = "did:example:issuer";
const METHOD: &str = "did:example:issuer#key-1";

#[test]
fn the_key_of_an_issuer_follows_from_the_one_it_is_given() {
    let key = SecretKey::random().expect("a key");
    let other = SecretKey::random().expect("a key");
    let public = |key: &SecretKey| {
        IssuerKeys::new(key, ISSUER, METHOD)
            .signing_key
            .verifying_key()
    };
    // The next start with the same key has the same issuer.
    assert_eq!(public(&key), public(&key));
    assert_ne!(public(&key), public(&other));

    let state = IssuerState::new(IssuerKeys::new(&key, ISSUER, METHOD));
    state.add_bearer_token(
        "one",
        IssuanceTicket {
            subject_did: "did:example:alice".into(),
            claims: Default::default(),
            credential_type: "EmployeeCredential".into(),
            used: false,
        },
    );
    let mut headers = HeaderMap::new();
    headers.insert("authorization", "Bearer one".parse().expect("a header"));
    let request = IssueRequest {
        credential_configuration_id: None,
        pre_authorized_code: None,
    };
    let credential = issue(&state, &headers, &request).expect("a credential");
    assert!(verify_credential(&credential, &public(&key)).is_ok());
    assert!(verify_credential(&credential, &public(&other)).is_err());
}
