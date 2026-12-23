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
//! are checked if the token has them (an empty list turns that off); and a
//! token whose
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

/// Set in [`PluginCtx::ctx`] while the consumer is the one of `anonymous`.
const IS_ANONYMOUS: &str = "is_anonymous";

pub struct JwtPlugin {
    store: SharedStore,
}

/// The settings, with the defaults of Kong. What is not here, or has another
/// shape, is refused: a rule that cannot be read is not one that is off.
#[derive(Debug, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Settings {
    header_names: Vec<String>,
    uri_param_names: Vec<String>,
    cookie_names: Vec<String>,
    key_claim_name: String,
    secret_is_base64: bool,
    claims_to_verify: Option<Vec<TimeClaim>>,
    maximum_expiration: f64,
    run_on_preflight: bool,
    anonymous: Option<String>,
    realm: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
enum TimeClaim {
    Exp,
    Nbf,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            header_names: vec!["authorization".into()],
            uri_param_names: vec!["jwt".into()],
            cookie_names: Vec::new(),
            key_claim_name: "iss".into(),
            secret_is_base64: false,
            claims_to_verify: None,
            maximum_expiration: 0.0,
            run_on_preflight: true,
            anonymous: None,
            realm: None,
        }
    }
}

impl Settings {
    /// 365 days, as in Kong.
    const LONGEST_EXPIRATION: f64 = 31_536_000.0;

    fn read(config: &Value) -> Result<Self, String> {
        // A list would be taken for the fields in their order.
        if !config.is_object() {
            return Err("the settings are an object".into());
        }
        let settings = Self::deserialize(config).map_err(|e| e.to_string())?;
        if settings.key_claim_name.is_empty() {
            return Err("key_claim_name is empty".into());
        }
        if !(0.0..=Self::LONGEST_EXPIRATION).contains(&settings.maximum_expiration) {
            return Err("maximum_expiration is between 0 and 31536000".into());
        }
        // It is written between quotes in a header.
        let is_plain = |c: char| (c == ' ' || c.is_ascii_graphic()) && c != '"' && c != '\\';
        if settings
            .realm
            .as_ref()
            .is_some_and(|realm| !realm.chars().all(is_plain))
        {
            return Err("realm has a character that cannot be in the header".into());
        }
        Ok(settings)
    }
}

/// Why `config` cannot be the settings of this plugin, if so.
pub fn check_config(config: &Value) -> Result<(), String> {
    Settings::read(config).map(|_| ())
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
    #[error("the settings of the plugin cannot be read")]
    Settings,
    #[error("the credential has no consumer")]
    NoConsumer,
}

/// Every token in the request, each once.
fn tokens(ctx: &PluginCtx, settings: &Settings) -> BTreeSet<String> {
    let mut found = BTreeSet::new();

    for (name, value) in url::form_urlencoded::parse(ctx.query.as_bytes()) {
        if settings.uri_param_names.iter().any(|one| *one == name) {
            found.insert(value.into_owned());
        }
    }

    let header = ctx.headers.get("cookie").map_or("", String::as_str);
    for (name, value) in header.split(';').filter_map(|pair| pair.split_once('=')) {
        if settings.cookie_names.iter().any(|one| one == name.trim()) {
            found.insert(value.trim().to_owned());
        }
    }

    for name in &settings.header_names {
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
pub(crate) fn key_of(credential: &JwtCredential, secret_is_base64: bool) -> Option<DecodingKey> {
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
fn check_times(claims: &Map<String, Value>, settings: &Settings) -> Result<(), Refusal> {
    let asked_for = settings.claims_to_verify.as_deref();
    let is_asked_for = |claim| asked_for.is_some_and(|list| list.contains(&claim));
    // `None` is a claim that is not looked at.
    let time = |claim, name: &'static str| match claims.get(name).and_then(Value::as_f64) {
        None if is_asked_for(claim) => Err(Refusal::MissingClaim(name)),
        time => Ok(time.filter(|_| asked_for.is_none() || is_asked_for(claim))),
    };
    let now = Utc::now().timestamp() as f64;
    if time(TimeClaim::Exp, "exp")?.is_some_and(|exp| exp <= now) {
        return Err(Refusal::Expired);
    }
    if time(TimeClaim::Nbf, "nbf")?.is_some_and(|nbf| nbf > now) {
        return Err(Refusal::NotYetValid);
    }
    if settings.maximum_expiration > 0.0 {
        let exp = claims.get("exp").and_then(Value::as_f64);
        if exp.ok_or(Refusal::MissingClaim("exp"))? - now > settings.maximum_expiration {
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
        let settings = Settings::read(config).map_err(|_| Refusal::Settings)?;
        self.check(ctx, &settings)
    }

    fn check(&self, ctx: &PluginCtx, settings: &Settings) -> Result<Accepted, Refusal> {
        let mut tokens = tokens(ctx, settings).into_iter();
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
        let name = &settings.key_claim_name;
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
        let decoding_key = key_of(&credential, settings.secret_is_base64).ok_or(Refusal::NoKey)?;
        let mut validation = Validation::new(algorithm);
        // The signature only. The claims are the ones that were read above.
        validation.required_spec_claims.clear();
        validation.validate_exp = false;
        validation.validate_nbf = false;
        validation.validate_aud = false;
        decode::<IgnoredAny>(&token, &decoding_key, &validation)
            .map_err(|_| Refusal::InvalidSignature)?;
        check_times(&claims, settings)?;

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
        ctx.ctx.remove(IS_ANONYMOUS);
        if credential.is_none() {
            ctx.ctx.insert(IS_ANONYMOUS.to_owned(), Value::Bool(true));
        }
        ctx.consumer_id = Some(consumer.id);
        ctx.consumer_username = consumer.username.clone();
        let groups = self.store.groups_of_consumer(&consumer.id);
        ctx.ctx.insert("consumer_groups".to_owned(), groups.into());
    }
}

/// Takes away what the client says about the consumer, also where it is written
/// with underscores: CGI and what follows it do not tell the two apart.
fn remove_consumer_headers(ctx: &mut PluginCtx) {
    let names = [
        CONSUMER_ID,
        CONSUMER_CUSTOM_ID,
        CONSUMER_USERNAME,
        CREDENTIAL_IDENTIFIER,
        ANONYMOUS_CONSUMER,
    ];
    ctx.headers
        .retain(|name, _| !names.contains(&name.replace('_', "-").as_str()));
}

fn unauthorized(refusal: &Refusal, realm: Option<&str>) -> Response {
    let mut challenge = "Bearer".to_owned();
    if let Some(realm) = realm {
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
        // By this plugin or by another one that has run before.
        let authenticated = ctx.consumer_id.is_some() && !ctx.ctx.contains_key(IS_ANONYMOUS);
        if !authenticated {
            remove_consumer_headers(ctx);
        }
        let settings = match Settings::read(config) {
            Ok(settings) => settings,
            Err(reason) => {
                tracing::error!(plugin = "jwt", route = ?ctx.route_id, %reason, "settings");
                return PluginResult::Halt(unauthorized(&Refusal::Settings, None));
            }
        };
        if !settings.run_on_preflight && ctx.method.eq_ignore_ascii_case("OPTIONS") {
            return PluginResult::Continue;
        }
        if settings.anonymous.is_some() && authenticated {
            return PluginResult::Continue;
        }

        let refusal = match self.check(ctx, &settings) {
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
        if let Some(name) = &settings.anonymous {
            if let Some(consumer) = self.store.get_consumer_by_id_or_name(name) {
                self.set_consumer(ctx, &consumer, None);
                return PluginResult::Continue;
            }
            tracing::warn!(plugin = "jwt", "there is no consumer `{name}`");
        }
        tracing::debug!(plugin = "jwt", route = ?ctx.route_id, reason = %refusal, "refused");
        PluginResult::Halt(unauthorized(&refusal, settings.realm.as_deref()))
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
