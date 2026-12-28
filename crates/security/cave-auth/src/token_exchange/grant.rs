// SPDX-License-Identifier: AGPL-3.0-or-later
// Ported in part from keycloak/keycloak, Apache-2.0: Copyright Red Hat, Inc. and/or its affiliates
// Source: keycloak/keycloak@26.8.4 services/.../protocol/oidc/tokenexchange/StandardTokenExchangeProvider.java + RFC 8693 §2
//
//! `grant_type=urn:ietf:params:oauth:grant-type:token-exchange` request/response.
//!
//! `tests/keycloak_answers.rs` compares this with a Keycloak, and has the
//! differences with their reasons.

use std::collections::HashSet;
use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use super::actor_token::{ActorClaim, ActorTokenError, MayAct};
use super::audience_switch::{AudienceError, AudienceRequest};
use super::policy::{ExchangePolicy, PolicyDecision};
use super::subject_token::{SubjectTokenError, SubjectTokenType};

pub const GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:token-exchange";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ExchangeRequest {
    pub grant_type: String,
    pub client_id: String,
    pub subject_token: String,
    pub subject_token_type: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub actor_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub actor_token_type: Option<String>,
    /// `requested_token_type` per RFC 8693 §2.1. Defaults to `access_token`
    /// when omitted (Keycloak behaviour).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub requested_token_type: Option<String>,
    #[serde(default)]
    pub audience: Vec<String>,
    #[serde(default)]
    pub resource: Vec<String>,
    #[serde(default)]
    pub scope: Vec<String>,
    /// The key that the client has proven to have, with a proof of DPoP or a
    /// certificate of its connection. The caller verifies that; it is nothing
    /// that a request says.
    #[serde(skip)]
    pub proven_key: Option<KeyBinding>,
}

/// The key a token is bound to: `cnf` (RFC 7800).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum KeyBinding {
    /// The thumbprint of a key of DPoP (RFC 9449 section 6.1)
    #[serde(rename = "jkt")]
    Jkt(String),
    /// The thumbprint of a certificate (RFC 8705 section 3.1)
    #[serde(rename = "x5t#S256")]
    X5tS256(String),
}

/// RFC 8693 §2.2 — successful response.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ExchangeResponse {
    pub access_token: String,
    pub issued_token_type: String,
    pub token_type: String,
    pub expires_in: i64,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub refresh_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub scope: Option<String>,
    /// Convenience: machine-readable claims (audience, sub, act).
    /// Not part of the wire response but useful for downstream signers.
    #[serde(skip)]
    pub claims: ExchangedClaims,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ExchangedClaims {
    pub jti: String,
    pub sub: String,
    pub iss: String,
    pub aud: Vec<String>,
    /// The client that the token is for
    pub azp: String,
    pub scopes: Vec<String>,
    pub iat: i64,
    pub exp: i64,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub act: Option<ActorClaim>,
    /// The key of the subject token, which this one is bound to as well, or the
    /// one of the proof of DPoP that came with the request
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub cnf: Option<KeyBinding>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ExchangeError {
    #[error("grant_type must be {0:?}, got {1:?}")]
    BadGrantType(&'static str, String),
    #[error("subject_token + subject_token_type are both required")]
    SubjectMissing,
    #[error("subject token parse failed: {0}")]
    Subject(#[from] SubjectTokenError),
    #[error("actor token parse failed: {0}")]
    Actor(#[from] ActorTokenError),
    #[error("audience invalid: {0}")]
    Audience(#[from] AudienceError),
    #[error("exchange policy denied client {0:?} -> audience {1:?}")]
    PolicyDenied(String, String),
    /// The reason is for the log.
    #[error("subject or actor token is not verified: {0}")]
    NotVerified(String),
    #[error("requested_token_type is not supported: {0:?}")]
    UnsupportedRequestedType(String),
    #[error("a subject token of the type {0:?} is not exchanged")]
    UnsupportedSubjectType(&'static str),
    #[error("the subject token is not for the client {0:?}")]
    NotForClient(String),
    #[error("the token is bound to a key, and {0}")]
    Bound(&'static str),
    #[error("a token that says who acts is exchanged by the actor that it names")]
    SaysWhoActs,
    #[error("the client {0:?} does not have the scope {1:?}")]
    Scope(String, String),
}

impl ExchangeError {
    /// The status and the `error` of the answer (RFC 6749 section 5.2). The
    /// text of the error is for the log.
    pub fn answer(&self) -> (u16, &'static str) {
        match self {
            Self::BadGrantType(..) => (400, "unsupported_grant_type"),
            Self::NotForClient(_) => (403, "access_denied"),
            Self::Scope(..) => (400, "invalid_scope"),
            _ => (400, "invalid_request"),
        }
    }
}

/// Verifies the tokens of a request: signature, issuer, time, revocation
/// (RFC 8693 section 2.1: the server performs "the appropriate validation
/// procedures" for the type of token). The error is the reason for the log.
///
/// What this returns is all the exchange knows of a token: nothing reads the
/// text of it a second time. For a SAML response that is what
/// [`crate::saml::web_sso::verify_response`] returns.
pub trait SubjectTokenVerifier: Send + Sync {
    fn verify(
        &self,
        token: &str,
        token_type: SubjectTokenType,
        now: DateTime<Utc>,
    ) -> Result<VerifiedToken, String>;
}

/// What a [`SubjectTokenVerifier`] has verified.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedToken {
    /// Whom the token is about: `sub`, or the `NameID` of an assertion.
    pub subject: String,
    pub issuer: Option<String>,
    /// When it ends. The new token does not go on after that.
    pub expires_at: DateTime<Utc>,
    /// The client it was issued to: `azp` or `client_id`.
    pub issued_to: Option<String>,
    /// `aud`. Whoever exchanges an access token is one of these, or the client
    /// it was issued to.
    pub audience: Vec<String>,
    /// `cnf`
    pub bound_to: Option<KeyBinding>,
    /// `may_act`
    pub may_act: Option<MayAct>,
    /// `act`: who acts for the subject already
    pub act: Option<ActorClaim>,
}

impl VerifiedToken {
    /// A token that is bound to a key is for the client that has the key, and
    /// for the one it was issued to.
    fn check_binding(&self, req: &ExchangeRequest) -> Result<(), ExchangeError> {
        let Some(key) = &self.bound_to else {
            return Ok(());
        };
        if self.issued_to.as_ref() != Some(&req.client_id) {
            return Err(ExchangeError::Bound("was issued to another client"));
        }
        match &req.proven_key {
            None => Err(ExchangeError::Bound("there is no proof of it")),
            Some(proven) if proven != key => Err(ExchangeError::Bound("the proof has another")),
            Some(_) => Ok(()),
        }
    }

    fn is_for(&self, client_id: &String) -> bool {
        self.issued_to.as_ref() == Some(client_id) || self.audience.contains(client_id)
    }
}

/// The exchanger — wires the parsers + policy + audience into the issuance path.
pub struct TokenExchanger {
    pub issuer: String,
    pub default_lifespan_seconds: i64,
    verifier: Option<Arc<dyn SubjectTokenVerifier>>,
}

impl TokenExchanger {
    pub fn new(issuer: impl Into<String>, lifespan_seconds: i64) -> Self {
        Self {
            issuer: issuer.into(),
            default_lifespan_seconds: lifespan_seconds,
            verifier: None,
        }
    }

    /// Sets what verifies subject and actor tokens. Without this no token is
    /// exchanged.
    pub fn with_verifier(mut self, verifier: Arc<dyn SubjectTokenVerifier>) -> Self {
        self.verifier = Some(verifier);
        self
    }

    fn verify(
        &self,
        token: &str,
        token_type: SubjectTokenType,
        now: DateTime<Utc>,
    ) -> Result<VerifiedToken, ExchangeError> {
        match &self.verifier {
            Some(verifier) => verifier.verify(token, token_type, now),
            None => Err("no verifier is configured".to_string()),
        }
        .and_then(|token| {
            if token.subject.is_empty() {
                return Err("the token names no subject".to_string());
            }
            if token.expires_at <= now {
                return Err("the token is over".to_string());
            }
            Ok(token)
        })
        .map_err(ExchangeError::NotVerified)
    }

    /// Exchanges the subject token of `req`, for the client that has
    /// authenticated as `req.client_id`. A public client has not.
    pub fn exchange(
        &self,
        req: ExchangeRequest,
        policy: &ExchangePolicy,
        now: DateTime<Utc>,
    ) -> Result<ExchangeResponse, ExchangeError> {
        if req.grant_type != GRANT_TYPE {
            return Err(ExchangeError::BadGrantType(GRANT_TYPE, req.grant_type));
        }
        if req.subject_token.is_empty() || req.subject_token_type.is_empty() {
            return Err(ExchangeError::SubjectMissing);
        }

        let subject_type: SubjectTokenType = req
            .subject_token_type
            .parse()
            .map_err(ExchangeError::Subject)?;
        // An assertion is what another provider says of somebody. It is for this
        // server, and the verifier looks at that.
        let is_assertion = match subject_type {
            SubjectTokenType::AccessToken => false,
            SubjectTokenType::Saml1 | SubjectTokenType::Saml2 => true,
            SubjectTokenType::RefreshToken | SubjectTokenType::IdToken | SubjectTokenType::Jwt => {
                return Err(ExchangeError::UnsupportedSubjectType(subject_type.as_uri()));
            }
        };

        // RFC 8693 §2.1 — default requested type is access_token.
        let requested_type_str = req
            .requested_token_type
            .clone()
            .unwrap_or_else(|| SubjectTokenType::AccessToken.as_uri().to_string());
        let requested_type: SubjectTokenType = requested_type_str
            .parse()
            .map_err(|_| ExchangeError::UnsupportedRequestedType(requested_type_str.clone()))?;

        if !matches!(
            requested_type,
            SubjectTokenType::AccessToken | SubjectTokenType::IdToken
        ) {
            return Err(ExchangeError::UnsupportedRequestedType(requested_type_str));
        }

        let aud_req = AudienceRequest::new(
            req.audience.clone(),
            req.resource.clone(),
            requested_type,
            req.scope.clone(),
        )
        .map_err(ExchangeError::Audience)?;

        // Policy: every audience and every resource must be allowed for this
        // client.
        for aud in aud_req.audiences.iter().chain(&aud_req.resources) {
            if policy.decide(&req.client_id, aud) == PolicyDecision::Deny {
                return Err(ExchangeError::PolicyDenied(req.client_id, aud.clone()));
            }
        }

        let mut scopes = aud_req.scopes.clone();
        let of_others = scopes
            .iter()
            .find(|it| !policy.has_scope(&req.client_id, it));
        if let Some(scope) = of_others {
            return Err(ExchangeError::Scope(req.client_id, scope.clone()));
        }
        let mut asked = HashSet::new();
        scopes.retain(|scope| asked.insert(scope.clone()));

        let subject = self.verify(&req.subject_token, subject_type, now)?;
        subject.check_binding(&req)?;
        if !is_assertion && !subject.is_for(&req.client_id) {
            return Err(ExchangeError::NotForClient(req.client_id));
        }
        let act = match &req.actor_token {
            Some(token) => {
                if requested_type != SubjectTokenType::AccessToken {
                    return Err(ActorTokenError::NotAccessToken.into());
                }
                Some(self.actor(token, &subject, &req, now)?)
            }
            None if subject.may_act.is_some() || subject.act.is_some() => {
                return Err(ExchangeError::SaysWhoActs);
            }
            None => None,
        };

        let iat = now.timestamp();
        // Otherwise a client could go on with a token for as long as it likes.
        let exp = (now + Duration::seconds(self.default_lifespan_seconds)).min(subject.expires_at);
        let exp = exp.timestamp();
        let is_id_token = requested_type == SubjectTokenType::IdToken;
        // Whoever sends a proof of DPoP gets a token for that key. With a
        // certificate it is up to the client, and nobody has asked for it here.
        let is_of_dpop = |key: &KeyBinding| matches!(key, KeyBinding::Jkt(_));
        let bound_to = (subject.bound_to).or(req.proven_key.filter(is_of_dpop));
        let token_type = match &bound_to {
            // It is no token for a request (section 2.2.1).
            _ if is_id_token => "N_A",
            Some(KeyBinding::Jkt(_)) => "DPoP",
            _ => "Bearer",
        };
        let claims = ExchangedClaims {
            jti: Uuid::new_v4().to_string(),
            sub: subject.subject,
            iss: self.issuer.clone(),
            // An ID token is for the client that has asked for it.
            aud: if is_id_token {
                vec![req.client_id.clone()]
            } else if !aud_req.audiences.is_empty() {
                aud_req.audiences.clone()
            } else {
                aud_req.resources.clone()
            },
            azp: req.client_id,
            scopes: scopes.clone(),
            iat,
            exp,
            act,
            cnf: bound_to.filter(|_| !is_id_token),
        };

        let access_token = serialise_for_response(&claims);
        Ok(ExchangeResponse {
            access_token,
            issued_token_type: requested_type.as_uri().to_string(),
            token_type: token_type.to_string(),
            expires_in: exp - iat,
            refresh_token: None,
            scope: (!scopes.is_empty()).then(|| scopes.join(" ")),
            claims,
        })
    }

    /// Who acts for `subject` with the actor token of `req`. The subject token
    /// has to name them, and their token has to be one for the client.
    fn actor(
        &self,
        token: &str,
        subject: &VerifiedToken,
        req: &ExchangeRequest,
        now: DateTime<Utc>,
    ) -> Result<ActorClaim, ExchangeError> {
        match req.actor_token_type.as_deref().unwrap_or_default() {
            "" => return Err(ActorTokenError::TypeRequired.into()),
            SubjectTokenType::ACCESS_TOKEN => {}
            _ => return Err(ActorTokenError::NotAccessToken.into()),
        }
        let actor = self.verify(token, SubjectTokenType::AccessToken, now)?;
        actor.check_binding(req)?;
        if !actor.is_for(&req.client_id) {
            return Err(ExchangeError::NotForClient(req.client_id.clone()));
        }
        let may_not = |why| Err(ActorTokenError::MayNotAct(why).into());
        if actor.subject == subject.subject {
            return may_not("they are the same");
        }
        let Some(named) = &subject.may_act else {
            return may_not("the subject token names nobody");
        };
        if named.sub != actor.subject {
            return may_not("the subject token names somebody else");
        }
        if named.iss.as_ref().is_some_and(|iss| *iss != self.issuer) {
            return may_not("the subject token names somebody of another issuer");
        }
        let is_other =
            |client| client != actor.issued_to.as_ref() || client != Some(&req.client_id);
        if named.client_id.is_some() && is_other(named.client_id.as_ref()) {
            return may_not("the subject token names another client");
        }
        Ok(ActorClaim {
            sub: named.sub.clone(),
            iss: named.iss.clone(),
            client_id: named.client_id.clone(),
            act: actor.act.map(Box::new),
        })
    }
}

/// Produces an opaque (un-signed) access_token blob for the response. The
/// production code path replaces this with the JWS-signed JWT, but we keep
/// the in-tree mint deterministic for tests.
fn serialise_for_response(claims: &ExchangedClaims) -> String {
    use base64::Engine;
    let json = serde_json::to_string(claims).expect("ExchangedClaims is always Serialize");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::token_exchange::subject_token::SubjectToken;
    use base64::Engine;

    fn b64u(s: &str) -> String {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(s.as_bytes())
    }

    fn jwt(sub: &str) -> String {
        let body = format!(r#"{{"sub":"{sub}","iss":"idp","aud":"rs"}}"#);
        format!(
            "{}.{}.{}",
            b64u(r#"{"alg":"none"}"#),
            b64u(&body),
            b64u("sig")
        )
    }

    /// Takes every token: what these tests are about comes before or after
    /// the verification.
    struct Every;

    impl SubjectTokenVerifier for Every {
        fn verify(
            &self,
            token: &str,
            token_type: SubjectTokenType,
            now: DateTime<Utc>,
        ) -> Result<VerifiedToken, String> {
            let token = SubjectToken::parse(token, token_type).map_err(|e| e.to_string())?;
            // The token of `bob` names who may act.
            let may_act = (token.subject == "bob").then(|| MayAct {
                sub: "service-acct".into(),
                iss: None,
                client_id: None,
            });
            Ok(VerifiedToken {
                subject: token.subject,
                issuer: token.issuer,
                expires_at: now + Duration::hours(1),
                issued_to: Some("client-x".into()),
                audience: vec![],
                bound_to: None,
                may_act,
                act: None,
            })
        }
    }

    fn exchanger(lifespan: i64) -> TokenExchanger {
        TokenExchanger::new("iss", lifespan).with_verifier(std::sync::Arc::new(Every))
    }

    fn req() -> ExchangeRequest {
        ExchangeRequest {
            grant_type: GRANT_TYPE.into(),
            client_id: "client-x".into(),
            subject_token: jwt("alice"),
            subject_token_type: SubjectTokenType::AccessToken.as_uri().into(),
            actor_token: None,
            actor_token_type: None,
            requested_token_type: None,
            audience: vec!["billing".into()],
            resource: vec![],
            scope: vec!["read".into()],
            proven_key: None,
        }
    }

    fn allow_billing_for_client_x() -> ExchangePolicy {
        let p = ExchangePolicy::new();
        p.allow("client-x", "billing");
        p.allow_scope("client-x", "read");
        p
    }

    #[test]
    fn happy_exchange() {
        let ex = exchanger(300);
        let resp = ex
            .exchange(req(), &allow_billing_for_client_x(), Utc::now())
            .unwrap();
        assert_eq!(resp.token_type, "Bearer");
        assert_eq!(
            resp.issued_token_type,
            SubjectTokenType::AccessToken.as_uri()
        );
        assert_eq!(resp.claims.sub, "alice");
    }

    #[test]
    fn wrong_grant_type_rejected() {
        let ex = exchanger(300);
        let mut r = req();
        r.grant_type = "client_credentials".into();
        let err = ex
            .exchange(r, &allow_billing_for_client_x(), Utc::now())
            .unwrap_err();
        assert!(matches!(err, ExchangeError::BadGrantType(_, _)));
    }

    #[test]
    fn missing_subject_token_rejected() {
        let ex = exchanger(300);
        let mut r = req();
        r.subject_token = String::new();
        let err = ex
            .exchange(r, &allow_billing_for_client_x(), Utc::now())
            .unwrap_err();
        assert_eq!(err, ExchangeError::SubjectMissing);
    }

    #[test]
    fn missing_audience_and_resource_rejected() {
        let ex = exchanger(300);
        let mut r = req();
        r.audience.clear();
        r.resource.clear();
        let err = ex
            .exchange(r, &allow_billing_for_client_x(), Utc::now())
            .unwrap_err();
        assert!(matches!(err, ExchangeError::Audience(_)));
    }

    #[test]
    fn policy_denial_blocks() {
        let ex = exchanger(300);
        let policy = ExchangePolicy::new(); // no grants
        let err = ex.exchange(req(), &policy, Utc::now()).unwrap_err();
        assert!(matches!(err, ExchangeError::PolicyDenied(_, _)));
    }

    #[test]
    fn requested_id_token_supported() {
        let ex = exchanger(300);
        let mut r = req();
        r.requested_token_type = Some(SubjectTokenType::IdToken.as_uri().into());
        let resp = ex
            .exchange(r, &allow_billing_for_client_x(), Utc::now())
            .unwrap();
        assert_eq!(resp.issued_token_type, SubjectTokenType::IdToken.as_uri());
    }

    #[test]
    fn unsupported_requested_type_refused() {
        let ex = exchanger(300);
        let mut r = req();
        r.requested_token_type = Some(SubjectTokenType::Saml2.as_uri().into());
        let err = ex
            .exchange(r, &allow_billing_for_client_x(), Utc::now())
            .unwrap_err();
        assert!(matches!(err, ExchangeError::UnsupportedRequestedType(_)));
    }

    #[test]
    fn actor_token_added_to_claims() {
        let ex = exchanger(300);
        let mut r = req();
        r.subject_token = jwt("bob");
        r.actor_token = Some(jwt("service-acct"));
        r.actor_token_type = Some(SubjectTokenType::AccessToken.as_uri().into());
        let resp = ex
            .exchange(r, &allow_billing_for_client_x(), Utc::now())
            .unwrap();
        let act = resp.claims.act.expect("act claim missing");
        assert_eq!(act.sub, "service-acct");
    }

    #[test]
    fn actor_token_without_type_rejected() {
        let ex = exchanger(300);
        let mut r = req();
        r.actor_token = Some(jwt("svc"));
        let err = ex
            .exchange(r, &allow_billing_for_client_x(), Utc::now())
            .unwrap_err();
        assert!(matches!(err, ExchangeError::Actor(_)));
    }

    #[test]
    fn multi_audience_each_must_be_allowed() {
        let ex = exchanger(300);
        let p = ExchangePolicy::new();
        p.allow("client-x", "a");
        // not allowing "b" → should fail
        let mut r = req();
        r.audience = vec!["a".into(), "b".into()];
        let err = ex.exchange(r, &p, Utc::now()).unwrap_err();
        assert!(matches!(err, ExchangeError::PolicyDenied(_, _)));
    }

    #[test]
    fn resource_only_uses_resource_as_aud() {
        let ex = exchanger(300);
        let p = ExchangePolicy::new();
        p.allow_any_audience("client-x");
        p.allow_scope("client-x", "read");
        let mut r = req();
        r.audience.clear();
        r.resource = vec!["https://api/cave".into()];
        let resp = ex.exchange(r, &p, Utc::now()).unwrap();
        assert_eq!(resp.claims.aud, vec!["https://api/cave".to_string()]);
    }

    #[test]
    fn exp_is_iat_plus_lifespan() {
        let ex = exchanger(600);
        let resp = ex
            .exchange(req(), &allow_billing_for_client_x(), Utc::now())
            .unwrap();
        assert_eq!(resp.claims.exp - resp.claims.iat, 600);
    }
}
