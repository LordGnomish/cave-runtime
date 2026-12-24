// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What a real Keycloak answers, and what this crate does with the same
//! request. The scripts in `tests/keycloak` write the answers down; each says
//! of which release they are. Where the two differ on purpose, the case is in a
//! list here with the reason.

use std::sync::Arc;

use cave_auth::token_exchange::{
    ExchangePolicy, ExchangeRequest, KeyBinding, SubjectTokenType, SubjectTokenVerifier,
    TokenExchanger, VerifiedToken,
};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};

/// The release that all records are of.
const KEYCLOAK: &str = "26.8.4";

fn cases(record: &str) -> Vec<Value> {
    let record: Value = serde_json::from_str(record).expect("a record");
    assert_eq!(record["keycloak"], KEYCLOAK);
    record["cases"].as_array().expect("cases").clone()
}

/// The tokens that the script gets from the Keycloak, by their names.
struct Tokens;

impl SubjectTokenVerifier for Tokens {
    fn verify(
        &self,
        token: &str,
        _: SubjectTokenType,
        now: DateTime<Utc>,
    ) -> Result<VerifiedToken, String> {
        let (issued_to, audience, seconds) = match token {
            "front" => ("front", ["req", "off"], 600),
            "own" => ("req", ["target", "target2"], 298),
            "short" => ("short", ["req", "account"], 38),
            "elsewhere" => ("target", ["account", "account"], 298),
            "acting" => ("acting", ["req", "account"], 298),
            "bound" => ("bound", ["req", "target"], 298),
            _ => return Err("nobody has signed it".into()),
        };
        Ok(VerifiedToken {
            subject: "alice".into(),
            issuer: None,
            expires_at: now + Duration::seconds(seconds),
            issued_to: Some(issued_to.into()),
            audience: audience.map(String::from).to_vec(),
            bound_to: (token == "bound").then(key),
            says_who_acts: token == "acting",
        })
    }
}

fn key() -> KeyBinding {
    KeyBinding::Jkt("the thumbprint".into())
}

/// The cases with another answer here, and why.
const DIFFERENT: [(&str, &str); 4] = [
    (
        "an audience that nobody knows",
        "the policy does not know the clients, so it is one that is not allowed",
    ),
    (
        "no audience",
        "there are no mappers that would add one, so the request has to name it",
    ),
    (
        "an actor",
        "RFC 8693 section 4.1: the actor is in the new token",
    ),
    (
        "an actor without its type",
        "RFC 8693 section 2.1: the type is required",
    ),
];

#[test]
fn token_exchange() {
    let policy = ExchangePolicy::new();
    for client in ["req", "bound"] {
        policy.allow(client, "target");
        policy.allow(client, "target2");
    }
    let exchanger = TokenExchanger::new("https://idp.example.com", 300);
    let exchanger = exchanger.with_verifier(Arc::new(Tokens));
    let now = Utc::now();
    for case in cases(include_str!("keycloak/token_exchange.json")) {
        let name = case["name"].as_str().expect("a name");
        let text = |key: &str| case["request"][key].as_str().map(str::to_owned);
        let audience = case["request"].get("audience").cloned();
        let answer = exchanger.exchange(
            ExchangeRequest {
                grant_type: text("grant_type").unwrap_or_default(),
                client_id: case["client"].as_str().expect("a client").into(),
                subject_token: text("subject_token").unwrap_or_default(),
                subject_token_type: text("subject_token_type").unwrap_or_default(),
                actor_token: text("actor_token"),
                actor_token_type: text("actor_token_type"),
                requested_token_type: text("requested_token_type"),
                audience: audience.map_or(vec![], |all| {
                    serde_json::from_value(all).expect("audiences")
                }),
                resource: vec![],
                scope: vec![],
                proven_key: (case["request"]["proof"] == true).then(key),
            },
            &policy,
            now,
        );
        let ours = match answer {
            Ok(answer) => {
                let claims = answer.claims;
                assert_eq!(answer.expires_in, claims.exp - claims.iat, "{name}");
                let subject = text("subject_token").expect("a token");
                let ends = Tokens.verify(&subject, SubjectTokenType::AccessToken, now);
                let ends = ends.expect("a good one").expires_at.timestamp();
                json!({"status": 200, "answer": {
                    "token_type": answer.token_type,
                    "issued_token_type": answer.issued_token_type,
                    "aud": claims.aud,
                    "azp": claims.azp,
                    "same_subject": claims.sub == "alice",
                    "ends_with_the_subject_token": claims.exp == ends,
                    "bound": claims.cnf.is_some(),
                    "act": claims.act.is_some(),
                }})
            }
            Err(error) => {
                let (status, code) = error.answer();
                json!({"status": status, "answer": {"error": code}})
            }
        };
        let theirs = json!({"status": case["status"], "answer": case["answer"]});
        match DIFFERENT.iter().find(|(other, _)| *other == name) {
            None => assert_eq!(ours, theirs, "{name}"),
            Some((_, why)) => assert_ne!(ours, theirs, "{name} is the same now, and not: {why}"),
        }
    }
}

/// What the record cannot have: another key, a certificate, a token that has
/// just ended, an assertion of a provider, an actor with a key.
#[test]
fn token_exchange_with_keys_and_assertions() {
    struct Same(VerifiedToken);
    impl SubjectTokenVerifier for Same {
        fn verify(
            &self,
            _: &str,
            kind: SubjectTokenType,
            _: DateTime<Utc>,
        ) -> Result<VerifiedToken, String> {
            // The actor is somebody with a key.
            let is_actor = kind == SubjectTokenType::Jwt;
            let bound_to = is_actor.then(key).or(self.0.bound_to.clone());
            Ok(VerifiedToken {
                bound_to,
                ..self.0.clone()
            })
        }
    }

    let now = Utc::now();
    let policy = ExchangePolicy::new();
    policy.allow("req", "target");
    let token = VerifiedToken {
        subject: "alice".into(),
        issuer: None,
        expires_at: now + Duration::seconds(60),
        issued_to: Some("req".into()),
        audience: vec![],
        bound_to: None,
        says_who_acts: false,
    };
    let exchange = |token: &VerifiedToken, kind: SubjectTokenType, proven_key, asked, actor| {
        let exchanger = TokenExchanger::new("https://idp.example.com", 300);
        let actor: Option<SubjectTokenType> = actor;
        let asked: Option<SubjectTokenType> = asked;
        let answer = exchanger
            .with_verifier(Arc::new(Same(token.clone())))
            .exchange(
                ExchangeRequest {
                    grant_type: "urn:ietf:params:oauth:grant-type:token-exchange".into(),
                    client_id: "req".into(),
                    subject_token: "a token".into(),
                    subject_token_type: kind.as_uri().into(),
                    actor_token: actor.map(|_| "another one".into()),
                    actor_token_type: actor.map(|kind| kind.as_uri().into()),
                    requested_token_type: asked.map(|kind| kind.as_uri().into()),
                    audience: vec!["target".into()],
                    resource: vec![],
                    scope: vec![],
                    proven_key,
                },
                &policy,
                now,
            );
        answer.map_err(|error| error.answer())
    };
    use SubjectTokenType::{AccessToken, IdToken, Jwt, Saml2};
    let refused = Err((400, "invalid_request"));
    let of = |answer: Result<cave_auth::token_exchange::ExchangeResponse, (u16, &'static str)>| {
        answer.map(|answer| (answer.token_type, answer.expires_in, answer.claims.cnf))
    };

    let certificate = KeyBinding::X5tS256("a certificate".into());
    let bound = VerifiedToken {
        bound_to: Some(certificate.clone()),
        ..token.clone()
    };
    for other in [
        None,
        Some(key()),
        Some(KeyBinding::Jkt("a certificate".into())),
    ] {
        assert_eq!(
            of(exchange(&bound, AccessToken, other, None, None)),
            refused
        );
    }
    let answer = of(exchange(
        &bound,
        AccessToken,
        Some(certificate.clone()),
        None,
        None,
    ));
    let cnf = json!({"x5t#S256": "a certificate"});
    assert_eq!(serde_json::to_value(&certificate).expect("JSON"), cnf);
    assert_eq!(answer, Ok(("Bearer".into(), 60, Some(certificate.clone()))));
    // An ID token is no token for a request, so it is bound to nothing.
    let answer = of(exchange(
        &bound,
        AccessToken,
        Some(certificate),
        Some(IdToken),
        None,
    ));
    assert_eq!(answer, Ok(("N_A".into(), 60, None)));

    let over = VerifiedToken {
        expires_at: now,
        ..token.clone()
    };
    assert_eq!(of(exchange(&over, AccessToken, None, None, None)), refused);

    // A provider does not know the clients. The verifier looks at whom the
    // assertion is for.
    let assertion = VerifiedToken {
        issued_to: None,
        ..token.clone()
    };
    let answer = of(exchange(&assertion, Saml2, None, None, None));
    assert_eq!(answer, Ok(("Bearer".into(), 60, None)));
    let answer = of(exchange(&assertion, AccessToken, None, None, None));
    assert_eq!(answer, Err((403, "access_denied")));

    // An actor proves the key as well.
    let answer = of(exchange(&token, AccessToken, None, None, Some(Jwt)));
    assert_eq!(answer, refused);
    let answer = of(exchange(&token, AccessToken, Some(key()), None, Some(Jwt)));
    assert_eq!(answer, Ok(("DPoP".into(), 60, Some(key()))));
}

/// Each reason is about a case that there is.
#[test]
fn the_differences_are_in_the_record() {
    let cases = cases(include_str!("keycloak/token_exchange.json"));
    for (name, _) in DIFFERENT {
        assert!(cases.iter().any(|case| case["name"] == name), "{name}");
    }
}
