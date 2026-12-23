// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! JWT plugin — a request needs a token that a consumer has signed.
//!
//! The settings and what they do are those of the `jwt` plugin of Kong 3.9:
//!
//! * `header_names` (`["authorization"]`), `uri_param_names` (`["jwt"]`),
//!   `cookie_names` (`[]`): where the token may be. In a header it follows
//!   the word `Bearer`. Two different tokens in one request are refused.
//! * `key_claim_name` (`"iss"`): the claim, or else the header parameter,
//!   that names the credential ([`JwtCredential::key`]).
//! * `secret_is_base64` (`false`): the secret of an HMAC credential is
//!   written in base64.
//! * `claims_to_verify`: `exp` and `nbf` have to be there and are checked.
//! * `maximum_expiration` (`0`, no limit): `exp` is at most this many seconds
//!   away.
//! * `run_on_preflight` (`true`): `OPTIONS` requests need a token too.
//! * `anonymous`: the id or name of the consumer that a request without a
//!   good token goes on as.
//! * `realm`: for the `WWW-Authenticate` header.
//!
//! In this order: the token is read, its key claim finds the credential, its
//! `alg` has to be the algorithm of the credential, the signature is checked
//! with the key of the credential, then the times, then the consumer is looked
//! up. Until all of that has succeeded nothing of the token is used but the
//! key claim, and that for the look-up alone. The answer to every refusal is
//! the same; the reason is in the log at the level `debug`.
//!
//! Where it is stricter than Kong: without `claims_to_verify`, `exp` and `nbf`
//! are checked if the token has them (an empty list turns that off); a name
//! other than the two in the list refuses every token; and a token whose
//! registered claims do not have their shape, or that has an `aud`, is
//! refused (`UnverifiedClaims`). `ES512` is not supported.

use super::{GatewayPlugin, PluginCtx, PluginResult};
use crate::models::{Consumer, JwtAlgorithm, JwtCredential};
use crate::store::SharedStore;
use async_trait::async_trait;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::Utc;
use jsonwebtoken::dangerous::insecure_decode;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use serde::de::{self, Deserialize, Deserializer, IgnoredAny, MapAccess, Visitor};
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::fmt;

/// What the service behind the gateway learns about the consumer. The gateway
/// alone sets these.
const CONSUMER_ID: &str = "x-consumer-id";
const CONSUMER_CUSTOM_ID: &str = "x-consumer-custom-id";
const CONSUMER_USERNAME: &str = "x-consumer-username";
const CREDENTIAL_IDENTIFIER: &str = "x-credential-identifier";
const ANONYMOUS_CONSUMER: &str = "x-anonymous-consumer";

pub struct JwtPlugin {
    store: SharedStore,
}

/// A token that has passed every check, and who it belongs to.
pub struct Accepted {
    token: String,
    key: String,
    algorithm: Algorithm,
    consumer: Consumer,
}

/// Why a request does not go on. For the log and for tests: the client is not
/// told.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("no token")]
    NoToken,
    #[error("more than one token")]
    SeveralTokens,
    #[error("Bad token; invalid JWT")]
    UnreadableHeader,
    #[error("Invalid JWT")]
    UnreadableClaims,
    #[error("Invalid JWT: missing key claim")]
    NoKeyClaim,
    #[error("no credential for the key claim")]
    NoCredential,
    #[error("another algorithm than the credential has")]
    AnotherAlgorithm,
    #[error("the credential has no key for its algorithm")]
    NoKey,
    #[error("invalid signature")]
    InvalidSignature,
    #[error("`{0}` is missing")]
    MissingClaim(&'static str),
    #[error("`exp` has passed")]
    Expired,
    #[error("`nbf` has not come yet")]
    NotYetValid,
    #[error("`exp` is later than maximum_expiration allows")]
    LivesTooLong,
    #[error("claims_to_verify has something else than `exp` and `nbf`")]
    UnknownClaimToVerify,
    #[error("the credential has no consumer")]
    NoConsumer,
}

/// The texts of a list in the configuration, or `default` if there is none.
fn names<'a>(setting: &'a Value, default: &[&'a str]) -> Vec<&'a str> {
    match setting.as_array() {
        Some(list) => list.iter().filter_map(Value::as_str).collect(),
        None => default.to_vec(),
    }
}

/// Every token in the request, each once.
fn tokens(ctx: &PluginCtx, config: &Value) -> BTreeSet<String> {
    let mut found = BTreeSet::new();

    let parameters = names(&config["uri_param_names"], &["jwt"]);
    for (name, value) in url::form_urlencoded::parse(ctx.query.as_bytes()) {
        if parameters.contains(&name.as_ref()) {
            found.insert(value.into_owned());
        }
    }

    let cookies = names(&config["cookie_names"], &[]);
    let header = ctx.headers.get("cookie").map_or("", String::as_str);
    for (name, value) in header.split(';').filter_map(|pair| pair.split_once('=')) {
        if cookies.contains(&name.trim()) {
            found.insert(value.trim().to_owned());
        }
    }

    for name in names(&config["header_names"], &["authorization"]) {
        // The names in `headers` are in lower case.
        let header = ctx.headers.get(&name.to_ascii_lowercase());
        let words = header.and_then(|value| value.trim().split_once(char::is_whitespace));
        if let Some((scheme, token)) = words {
            if scheme.eq_ignore_ascii_case("bearer") {
                found.insert(token.trim().to_owned());
            }
        }
    }

    found.remove("");
    found
}

fn algorithm_of(credential: &JwtCredential) -> Algorithm {
    match credential.algorithm {
        JwtAlgorithm::HS256 => Algorithm::HS256,
        JwtAlgorithm::HS384 => Algorithm::HS384,
        JwtAlgorithm::HS512 => Algorithm::HS512,
        JwtAlgorithm::RS256 => Algorithm::RS256,
        JwtAlgorithm::RS384 => Algorithm::RS384,
        JwtAlgorithm::RS512 => Algorithm::RS512,
        JwtAlgorithm::PS256 => Algorithm::PS256,
        JwtAlgorithm::PS384 => Algorithm::PS384,
        JwtAlgorithm::PS512 => Algorithm::PS512,
        JwtAlgorithm::ES256 => Algorithm::ES256,
        JwtAlgorithm::ES384 => Algorithm::ES384,
        JwtAlgorithm::EdDSA => Algorithm::EdDSA,
    }
}

/// What a signature of this credential is checked with: the secret for HMAC,
/// the public key for everything else, and never the one for the other.
fn key_of(credential: &JwtCredential, secret_is_base64: bool) -> Option<DecodingKey> {
    let secret = || credential.secret.as_deref();
    let public = || credential.rsa_public_key.as_deref().map(str::as_bytes);
    match algorithm_of(credential) {
        Algorithm::HS256 | Algorithm::HS384 | Algorithm::HS512 => {
            let bytes = match secret()? {
                text if secret_is_base64 => {
                    // With either alphabet, with or without the padding.
                    let text = text.trim_end_matches('=');
                    let text = text.replace('+', "-").replace('/', "_");
                    URL_SAFE_NO_PAD.decode(text).ok()?
                }
                text => text.as_bytes().to_vec(),
            };
            // Everybody knows the empty one.
            (!bytes.is_empty()).then(|| DecodingKey::from_secret(&bytes))
        }
        Algorithm::ES256 | Algorithm::ES384 => DecodingKey::from_ec_pem(public()?).ok(),
        Algorithm::EdDSA => DecodingKey::from_ed_pem(public()?).ok(),
        Algorithm::RS256
        | Algorithm::RS384
        | Algorithm::RS512
        | Algorithm::PS256
        | Algorithm::PS384
        | Algorithm::PS512 => DecodingKey::from_rsa_pem(public()?).ok(),
    }
}

/// Whether the token is in its time. For the claims of a token whose signature
/// has been checked.
fn check_times(claims: &Map<String, Value>, config: &Value) -> Result<(), Refusal> {
    let asked_for = config["claims_to_verify"].as_array();
    let is_asked_for = |name: &str| asked_for.is_some_and(|list| list.iter().any(|v| v == name));
    if asked_for.is_some_and(|list| list.iter().any(|v| v != "exp" && v != "nbf")) {
        return Err(Refusal::UnknownClaimToVerify);
    }
    // `None` is a claim that is not looked at.
    let time = |name: &'static str| match claims.get(name).and_then(Value::as_f64) {
        None if is_asked_for(name) => Err(Refusal::MissingClaim(name)),
        time => Ok(time.filter(|_| asked_for.is_none() || is_asked_for(name))),
    };
    let now = Utc::now().timestamp() as f64;
    if time("exp")?.is_some_and(|exp| exp <= now) {
        return Err(Refusal::Expired);
    }
    if time("nbf")?.is_some_and(|nbf| nbf > now) {
        return Err(Refusal::NotYetValid);
    }
    let longest = config["maximum_expiration"].as_f64().unwrap_or(0.0);
    if longest > 0.0 {
        let exp = claims.get("exp").and_then(Value::as_f64);
        if exp.ok_or(Refusal::MissingClaim("exp"))? - now > longest {
            return Err(Refusal::LivesTooLong);
        }
    }
    Ok(())
}

impl JwtPlugin {
    /// A plugin that takes credentials and consumers from `store`.
    pub fn new(store: SharedStore) -> Self {
        Self { store }
    }

    /// Whose token the request has, if it has a good one.
    pub fn authenticate(&self, ctx: &PluginCtx, config: &Value) -> Result<Accepted, Refusal> {
        let mut tokens = tokens(ctx, config).into_iter();
        let token = match (tokens.next(), tokens.next()) {
            (Some(token), None) => token,
            (None, _) => return Err(Refusal::NoToken),
            (Some(_), Some(_)) => return Err(Refusal::SeveralTokens),
        };

        let header = decode_header(&token).map_err(|_| Refusal::UnreadableHeader)?;
        // RFC 7515, section 4.1.11: what is listed there has to be understood,
        // and nothing that could be is.
        if header.crit.is_some() {
            return Err(Refusal::UnreadableHeader);
        }
        // Read without the signature: the key claim says what to check it with.
        let claims = insecure_decode::<UnverifiedClaims>(&token)
            .map_err(|_| Refusal::UnreadableClaims)?
            .claims
            .0;
        let name = config["key_claim_name"].as_str().unwrap_or("iss");
        let parameters = serde_json::to_value(&header).unwrap_or_default();
        let key = claims.get(name).or_else(|| parameters.get(name));
        let key = key
            .and_then(Value::as_str)
            .filter(|key| !key.is_empty())
            .ok_or(Refusal::NoKeyClaim)?;

        let credential = self
            .store
            .jwt_credential(key)
            .ok_or(Refusal::NoCredential)?;
        let algorithm = algorithm_of(&credential);
        if header.alg != algorithm {
            return Err(Refusal::AnotherAlgorithm);
        }
        let secret_is_base64 = config["secret_is_base64"].as_bool().unwrap_or(false);
        let decoding_key = key_of(&credential, secret_is_base64).ok_or(Refusal::NoKey)?;
        let mut validation = Validation::new(algorithm);
        // The signature only. The claims are the ones that were read above.
        validation.required_spec_claims.clear();
        validation.validate_exp = false;
        validation.validate_nbf = false;
        validation.validate_aud = false;
        decode::<IgnoredAny>(&token, &decoding_key, &validation)
            .map_err(|_| Refusal::InvalidSignature)?;
        check_times(&claims, config)?;

        let consumer = self
            .store
            .consumers
            .get(&credential.consumer_id)
            .map(|entry| entry.value().clone())
            .ok_or(Refusal::NoConsumer)?;
        Ok(Accepted {
            key: key.to_owned(),
            token,
            algorithm,
            consumer,
        })
    }

    /// Makes `consumer` the one the request is from, for the plugins after
    /// this one and for the service.
    fn set_consumer(&self, ctx: &mut PluginCtx, consumer: &Consumer, credential: Option<&str>) {
        remove_consumer_headers(ctx);
        let mut set = |name: &str, value: Option<String>| {
            if let Some(value) = value {
                ctx.headers.insert(name.to_owned(), value);
            }
        };
        set(CONSUMER_ID, Some(consumer.id.to_string()));
        set(CONSUMER_CUSTOM_ID, consumer.custom_id.clone());
        set(CONSUMER_USERNAME, consumer.username.clone());
        set(CREDENTIAL_IDENTIFIER, credential.map(str::to_owned));
        let anonymous = credential.is_none().then(|| "true".to_owned());
        set(ANONYMOUS_CONSUMER, anonymous);
        ctx.consumer_id = Some(consumer.id);
        ctx.consumer_username = consumer.username.clone();
        let groups = self.store.groups_of_consumer(&consumer.id);
        ctx.ctx.insert("consumer_groups".to_owned(), groups.into());
    }
}

/// Takes away what the client says about the consumer.
fn remove_consumer_headers(ctx: &mut PluginCtx) {
    for name in [
        CONSUMER_ID,
        CONSUMER_CUSTOM_ID,
        CONSUMER_USERNAME,
        CREDENTIAL_IDENTIFIER,
        ANONYMOUS_CONSUMER,
    ] {
        ctx.headers.remove(name);
    }
}

fn unauthorized(refusal: &Refusal, config: &Value) -> Response {
    let mut challenge = "Bearer".to_owned();
    // A realm that would end the quoted text is left out.
    let realm = config["realm"].as_str();
    if let Some(realm) = realm.filter(|realm| !realm.contains(['"', '\\'])) {
        challenge += &format!(" realm=\"{realm}\"");
    }
    if *refusal != Refusal::NoToken {
        challenge += " error=\"invalid_token\"";
    }
    let challenge = HeaderValue::from_str(&challenge).unwrap_or(HeaderValue::from_static("Bearer"));
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, challenge)],
        axum::Json(serde_json::json!({"message": "Unauthorized"})),
    )
        .into_response()
}

#[async_trait]
impl GatewayPlugin for JwtPlugin {
    fn name(&self) -> &'static str {
        "jwt"
    }

    async fn access(&self, ctx: &mut PluginCtx, config: &Value) -> PluginResult {
        // Set by an instance of this plugin that has run before.
        let authenticated = ctx.ctx.contains_key("jwt_token");
        if !authenticated {
            remove_consumer_headers(ctx);
        }
        let on_preflight = config["run_on_preflight"].as_bool().unwrap_or(true);
        if !on_preflight && ctx.method.eq_ignore_ascii_case("OPTIONS") {
            return PluginResult::Continue;
        }
        let anonymous = config["anonymous"].as_str();
        if anonymous.is_some() && authenticated {
            return PluginResult::Continue;
        }

        let refusal = match self.authenticate(ctx, config) {
            Ok(accepted) => {
                self.set_consumer(ctx, &accepted.consumer, Some(&accepted.key));
                let algorithm = format!("{:?}", accepted.algorithm);
                for (name, value) in [
                    ("jwt_token", accepted.token),
                    ("jwt_iss", accepted.key),
                    ("jwt_alg", algorithm),
                ] {
                    ctx.ctx.insert(name.to_owned(), Value::String(value));
                }
                return PluginResult::Continue;
            }
            Err(refusal) => refusal,
        };
        if let Some(name) = anonymous {
            if let Some(consumer) = self.store.get_consumer_by_id_or_name(name) {
                self.set_consumer(ctx, &consumer, None);
                return PluginResult::Continue;
            }
            tracing::warn!(plugin = "jwt", "there is no consumer `{name}`");
        }
        tracing::debug!(plugin = "jwt", route = ?ctx.route_id, reason = %refusal, "refused");
        PluginResult::Halt(unauthorized(&refusal, config))
    }
}

/// The claims of a token as the access phase reads them, before any
/// signature is verified: a JSON object in which
///
/// * `exp` and `nbf`, when present, are JSON numbers (NumericDate, RFC 7519
///   sections 4.1.4 and 4.1.5),
/// * `iss` and `sub`, when present, are text (StringOrURI, sections 4.1.1
///   and 4.1.2),
/// * there is no `aud` member, whatever it holds (section 4.1.3; the plugin
///   has no audience of its own to compare it with), and
/// * none of these five names occurs more than once (section 4: claim
///   names are unique).
///
/// Anything else does not deserialize. A member that is not one of the
/// five may repeat, and its last value is kept. Values are not judged here:
/// whether `exp` has passed is asked after the signature is checked.
///
/// This is deliberately stricter than the read through `decode` that
/// `jsonwebtoken` 9 allowed here, and never more lenient. That read also
/// passed `exp` or `nbf` holding text, a boolean, null, or an empty list or
/// object; `sub` holding a number, a boolean or null; `iss` holding
/// anything; and an `aud` that was neither text nor a list of text.
struct UnverifiedClaims(Map<String, Value>);

impl<'de> Deserialize<'de> for UnverifiedClaims {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ClaimsVisitor;

        impl<'de> Visitor<'de> for ClaimsVisitor {
            type Value = UnverifiedClaims;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON object of claims")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut claims = Map::new();
                while let Some((name, value)) = map.next_entry::<String, Value>()? {
                    let (registered, expected_shape) = match name.as_str() {
                        "exp" | "nbf" => (true, value.is_number()),
                        "iss" | "sub" => (true, value.is_string()),
                        "aud" => (true, false),
                        _ => (false, true),
                    };
                    if !expected_shape {
                        return Err(de::Error::custom(format_args!(
                            "claim `{name}` does not have the shape this read expects"
                        )));
                    }
                    if registered && claims.contains_key(&name) {
                        return Err(de::Error::custom(format_args!(
                            "claim `{name}` occurs more than once"
                        )));
                    }
                    claims.insert(name, value);
                }
                Ok(UnverifiedClaims(claims))
            }
        }

        deserializer.deserialize_map(ClaimsVisitor)
    }
}

/// Verify a JWT against a specific secret/key, for a caller that has it at hand.
pub fn verify_jwt_hs256(token: &str, secret: &str, validate_exp: bool) -> bool {
    let mut validation = Validation::new(Algorithm::HS256);
    validation.validate_exp = validate_exp;
    decode::<Value>(
        token,
        &DecodingKey::from_secret(secret.as_bytes()),
        &validation,
    )
    .is_ok()
}

pub fn verify_jwt_rs256(token: &str, public_key_pem: &str, validate_exp: bool) -> bool {
    let mut validation = Validation::new(Algorithm::RS256);
    validation.validate_exp = validate_exp;
    DecodingKey::from_rsa_pem(public_key_pem.as_bytes())
        .ok()
        .and_then(|key| decode::<Value>(token, &key, &validation).ok())
        .is_some()
}

pub fn verify_jwt_es256(token: &str, public_key_pem: &str, validate_exp: bool) -> bool {
    let mut validation = Validation::new(Algorithm::ES256);
    validation.validate_exp = validate_exp;
    DecodingKey::from_ec_pem(public_key_pem.as_bytes())
        .ok()
        .and_then(|key| decode::<Value>(token, &key, &validation).ok())
        .is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::GatewayStore;
    use bytes::Bytes;
    use jsonwebtoken::{EncodingKey, Header, encode};
    use serde_json::json;
    use std::collections::HashMap;

    fn make_token(secret: &str) -> String {
        let claims = json!({"sub": "test", "iss": "my-key", "exp": 9999999999u64});
        encode(
            &Header::default(),
            &claims,
            &EncodingKey::from_secret(secret.as_bytes()),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn extracts_bearer_token() {
        let store = GatewayStore::new();
        let consumer = Consumer::new(None, None);
        let credential = JwtCredential {
            id: uuid::Uuid::new_v4(),
            consumer_id: consumer.id,
            algorithm: JwtAlgorithm::HS256,
            key: "my-key".into(),
            rsa_public_key: None,
            secret: Some("secret".into()),
            tags: Vec::new(),
            created_at: Utc::now(),
        };
        store.insert_consumer(consumer);
        store.jwt_key_idx.insert("my-key".into(), credential.id);
        store.jwt_creds.insert(credential.id, credential);
        let plugin = JwtPlugin::new(store);
        let token = make_token("secret");
        let mut headers = HashMap::new();
        headers.insert("authorization".to_string(), format!("Bearer {}", token));

        let mut ctx = PluginCtx::new(
            "GET".into(),
            "/".into(),
            headers,
            Bytes::new(),
            "1.2.3.4".into(),
        );
        let config = json!({"key_claim_name": "iss"});
        let result = plugin.access(&mut ctx, &config).await;
        assert!(matches!(result, PluginResult::Continue));
        assert_eq!(
            ctx.ctx.get("jwt_iss").and_then(|v| v.as_str()),
            Some("my-key")
        );
    }

    #[test]
    fn verify_hs256() {
        let token = make_token("mysecret");
        assert!(verify_jwt_hs256(&token, "mysecret", true));
        assert!(!verify_jwt_hs256(&token, "wrongsecret", true));
    }
}
