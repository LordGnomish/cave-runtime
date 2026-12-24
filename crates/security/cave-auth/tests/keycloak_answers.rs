// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What a real Keycloak answers, and what this crate does with the same
//! request. The scripts in `tests/keycloak` write the answers down; each says
//! of which release they are. Where the two differ on purpose, the case is in a
//! list here with the reason.

use std::sync::Arc;

use cave_auth::token_exchange::{
    ActorClaim, ExchangePolicy, ExchangeRequest, KeyBinding, MayAct, SubjectTokenType,
    SubjectTokenVerifier, TokenExchanger, VerifiedToken,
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
            "front" | "bob" => ("front", ["req", "off"], 600),
            "own" | "bob at req" => ("req", ["target", "target2"], 298),
            "short" => ("short", ["req", "account"], 38),
            "elsewhere" | "bob elsewhere" => ("target", ["account", "account"], 298),
            "bound" | "bob bound" => ("bound", ["req", "target"], 298),
            name if name.starts_with("acting") => ("acting", ["req", "bound"], 298),
            _ => return Err("nobody has signed it".into()),
        };
        let may_act = |sub: &str, iss: Option<&str>, client_id: Option<&str>| MayAct {
            sub: sub.into(),
            iss: iss.map(String::from),
            client_id: client_id.map(String::from),
        };
        let user = if token.starts_with("bob") {
            "bob"
        } else {
            "alice"
        };
        Ok(VerifiedToken {
            subject: user.into(),
            issuer: None,
            expires_at: now + Duration::seconds(seconds),
            issued_to: Some(issued_to.into()),
            audience: audience.map(String::from).to_vec(),
            bound_to: token.ends_with("bound").then(key),
            may_act: match token {
                "acting" => Some(may_act("bob", None, None)),
                "acting else" => Some(may_act("somebody", None, None)),
                "acting at req" => Some(may_act("bob", None, Some("req"))),
                "acting there" => Some(may_act("bob", Some("https://there.example.com"), None)),
                "acting self" => Some(may_act("alice", None, None)),
                _ => None,
            },
            act: None,
        })
    }
}

fn key() -> KeyBinding {
    KeyBinding::Jkt("the thumbprint".into())
}

/// The cases with another answer here, and why.
const DIFFERENT: [(&str, &str); 2] = [
    (
        "an audience that nobody knows",
        "the policy does not know the clients, so it is one that is not allowed",
    ),
    (
        "no audience",
        "there are no mappers that would add one, so the request has to name it",
    ),
];

#[test]
fn token_exchange() {
    let policy = ExchangePolicy::new();
    for client in ["req", "bound"] {
        policy.allow(client, "target");
        policy.allow(client, "target2");
        policy.allow_scope(client, "email");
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
                scope: text("scope")
                    .map_or(vec![], |all| all.split(' ').map(String::from).collect()),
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
                    "act": claims.act,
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
            _: SubjectTokenType,
            _: DateTime<Utc>,
        ) -> Result<VerifiedToken, String> {
            Ok(self.0.clone())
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
        may_act: None,
        act: None,
    };
    let exchange = |token: &VerifiedToken, kind: SubjectTokenType, proven_key, asked| {
        let exchanger = TokenExchanger::new("https://idp.example.com", 300);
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
    use SubjectTokenType::{AccessToken, IdToken, Saml2};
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
        assert_eq!(of(exchange(&bound, AccessToken, other, None)), refused);
    }
    let answer = of(exchange(
        &bound,
        AccessToken,
        Some(certificate.clone()),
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
    ));
    assert_eq!(answer, Ok(("N_A".into(), 60, None)));

    let over = VerifiedToken {
        expires_at: now,
        ..token.clone()
    };
    assert_eq!(of(exchange(&over, AccessToken, None, None)), refused);

    // A provider does not know the clients. The verifier looks at whom the
    // assertion is for.
    let assertion = VerifiedToken {
        issued_to: None,
        ..token.clone()
    };
    let answer = of(exchange(&assertion, Saml2, None, None));
    assert_eq!(answer, Ok(("Bearer".into(), 60, None)));
    let answer = of(exchange(&assertion, AccessToken, None, None));
    assert_eq!(answer, Err((403, "access_denied")));

    // A token that says who has acted is for no other exchange.
    let acted = VerifiedToken {
        act: Some(ActorClaim {
            sub: "bob".into(),
            iss: None,
            client_id: None,
            act: None,
        }),
        ..token.clone()
    };
    assert_eq!(of(exchange(&acted, AccessToken, None, None)), refused);
}

/// Who has acted for the actor stays in the new token (RFC 8693 section 4.1).
#[test]
fn an_actor_brings_those_before_along() {
    struct Chain;
    impl SubjectTokenVerifier for Chain {
        fn verify(
            &self,
            token: &str,
            _: SubjectTokenType,
            now: DateTime<Utc>,
        ) -> Result<VerifiedToken, String> {
            let is_subject = token == "alice";
            Ok(VerifiedToken {
                subject: token.into(),
                issuer: None,
                expires_at: now + Duration::seconds(60),
                issued_to: Some("req".into()),
                audience: vec![],
                bound_to: None,
                may_act: is_subject.then(|| MayAct {
                    sub: "bob".into(),
                    iss: Some("https://idp.example.com".into()),
                    client_id: None,
                }),
                act: (!is_subject).then(|| ActorClaim {
                    sub: "carol".into(),
                    iss: None,
                    client_id: None,
                    act: None,
                }),
            })
        }
    }
    let access_token = SubjectTokenType::AccessToken.as_uri();
    let policy = ExchangePolicy::new();
    policy.allow("req", "target");
    let exchanger = TokenExchanger::new("https://idp.example.com", 300);
    let answer = exchanger.with_verifier(Arc::new(Chain)).exchange(
        ExchangeRequest {
            grant_type: "urn:ietf:params:oauth:grant-type:token-exchange".into(),
            client_id: "req".into(),
            subject_token: "alice".into(),
            subject_token_type: access_token.into(),
            actor_token: Some("bob".into()),
            actor_token_type: Some(access_token.into()),
            requested_token_type: None,
            audience: vec!["target".into()],
            resource: vec![],
            scope: vec![],
            proven_key: None,
        },
        &policy,
        Utc::now(),
    );
    let act = answer.expect("exchanged").claims.act;
    let expected = json!({
        "sub": "bob", "iss": "https://idp.example.com", "act": {"sub": "carol"},
    });
    assert_eq!(serde_json::to_value(act).expect("JSON"), expected);
}

/// Each reason is about a case that there is.
#[test]
fn the_differences_are_in_the_record() {
    let cases = cases(include_str!("keycloak/token_exchange.json"));
    for (name, _) in DIFFERENT {
        assert!(cases.iter().any(|case| case["name"] == name), "{name}");
    }
}
