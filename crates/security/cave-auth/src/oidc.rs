// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! OIDC authentication flow — authorization code with PKCE.
//!
//! Implements RFC 7636 (PKCE) and RFC 6749 (OAuth2 authorization code grant).
//! The platform acts as an OAuth2 relying party talking to Okta/Keycloak.
//!
//! An ID token is verified as OpenID Connect Core 1.0, section 3.1.3.7, asks
//! for, see [`OidcClient::verify_id_token`]. The keys come from the key set
//! of [`OidcClient::with_key_set`]; a client without one accepts no ID
//! token, and so cannot end a flow with the scope `openid`.
//!
//! Not supported: ID tokens that are encrypted (JWE) or signed with the
//! client secret (HS256), and the hybrid flow.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, Validation};
use rand::RngCore;
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::warn;
use uuid::Uuid;

use crate::checks::ct_eq;
use crate::jwks::{JwksCache, verify_with_cache};
use crate::token::IdTokenClaims;

/// How long an answer to an authorization request is waited for.
const PENDING_TTL_MINUTES: i64 = 10;

/// How far the clock of the provider may be off, in seconds.
const LEEWAY: i64 = 60;

/// PKCE code verifier (random bytes, base64url encoded, 43-128 chars per RFC 7636).
#[derive(Clone)]
pub struct PkceVerifier(pub String);

impl std::fmt::Debug for PkceVerifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PkceVerifier(..)")
    }
}

/// PKCE code challenge = BASE64URL(SHA256(verifier)).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PkceChallenge(pub String);

impl PkceVerifier {
    /// Generate a cryptographically random code verifier.
    pub fn new() -> Self {
        let mut bytes = [0u8; 64];
        rand::thread_rng().fill_bytes(&mut bytes);
        PkceVerifier(URL_SAFE_NO_PAD.encode(bytes))
    }

    /// Derive the S256 code challenge from this verifier.
    pub fn challenge(&self) -> PkceChallenge {
        let hash = digest(&SHA256, self.0.as_bytes());
        PkceChallenge(URL_SAFE_NO_PAD.encode(hash.as_ref()))
    }

    /// Verify that this verifier matches the given challenge (S256 method).
    pub fn verify_s256(&self, challenge: &PkceChallenge) -> bool {
        ct_eq(self.challenge().0.as_bytes(), challenge.0.as_bytes())
    }
}

impl Default for PkceVerifier {
    fn default() -> Self {
        Self::new()
    }
}

/// Authorization request parameters sent to the IdP.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthorizationRequest {
    pub client_id: String,
    pub redirect_uri: String,
    pub response_type: String, // "code"
    pub scope: String,
    pub state: String,
    pub nonce: Option<String>,
    pub code_challenge: String,
    pub code_challenge_method: String, // "S256"
}

impl AuthorizationRequest {
    pub fn new(
        client_id: String,
        redirect_uri: String,
        scope: String,
        challenge: &PkceChallenge,
    ) -> Self {
        Self {
            client_id,
            redirect_uri,
            response_type: "code".to_string(),
            scope,
            state: Uuid::new_v4().to_string(),
            nonce: Some(Uuid::new_v4().to_string()),
            code_challenge: challenge.0.clone(),
            code_challenge_method: "S256".to_string(),
        }
    }

    /// Build query string for redirect to IdP authorization endpoint.
    pub fn to_query_string(&self) -> String {
        let mut params = vec![
            ("client_id", self.client_id.clone()),
            ("redirect_uri", self.redirect_uri.clone()),
            ("response_type", self.response_type.clone()),
            ("scope", self.scope.clone()),
            ("state", self.state.clone()),
            ("code_challenge", self.code_challenge.clone()),
            ("code_challenge_method", self.code_challenge_method.clone()),
        ];
        if let Some(ref nonce) = self.nonce {
            params.push(("nonce", nonce.clone()));
        }
        params
            .iter()
            .map(|(k, v)| format!("{}={}", k, urlencoding::encode(v)))
            .collect::<Vec<_>>()
            .join("&")
    }
}

/// Authorization code returned by IdP after user authenticates.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthorizationCode {
    pub code: String,
    pub state: String,
    pub session_state: Option<String>,
}

/// Token exchange request (authorization code → tokens).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenExchangeRequest {
    pub grant_type: String, // "authorization_code" or "refresh_token"
    pub code: Option<String>,
    pub redirect_uri: Option<String>,
    pub code_verifier: Option<String>, // PKCE
    pub refresh_token: Option<String>,
    pub client_id: String,
    pub client_secret: Option<String>,
}

/// Tokens returned by the IdP.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OidcTokenResponse {
    pub access_token: String,
    pub token_type: String,
    pub expires_in: u64,
    pub refresh_token: Option<String>,
    pub id_token: Option<String>,
    pub scope: String,
}

/// Pending authorization — stored server-side until code is exchanged.
#[derive(Debug, Clone)]
pub struct PendingAuth {
    pub request: AuthorizationRequest,
    pub verifier: PkceVerifier,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

impl PendingAuth {
    fn is_current(&self) -> bool {
        chrono::Utc::now() - self.created_at < chrono::Duration::minutes(PENDING_TTL_MINUTES)
    }
}

/// The claims of an ID token beyond [`IdTokenClaims`].
#[derive(Deserialize)]
struct VerifiedIdToken {
    #[serde(flatten)]
    claims: IdTokenClaims,
    azp: Option<String>,
    at_hash: Option<String>,
}

/// OIDC client — manages authorization flows for the platform.
pub struct OidcClient {
    pub issuer_url: String,
    pub client_id: String,
    pub client_secret: Option<String>,
    pub redirect_uri: String,
    /// Pending auth flows keyed by `state`
    pending: Arc<RwLock<HashMap<String, PendingAuth>>>,
    http: reqwest::Client,
    key_set: Option<Arc<JwksCache>>,
    id_token_algorithm: Algorithm,
}

impl OidcClient {
    pub fn new(
        issuer_url: String,
        client_id: String,
        client_secret: Option<String>,
        redirect_uri: String,
    ) -> Self {
        Self {
            issuer_url,
            client_id,
            client_secret,
            redirect_uri,
            pending: Arc::new(RwLock::new(HashMap::new())),
            // A token endpoint does not redirect, and the request has the
            // secrets of the client in it.
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("the TLS backend starts, as for `Client::new`"),
            key_set: None,
            id_token_algorithm: Algorithm::RS256,
        }
    }

    /// Sets the key set ID tokens are verified with.
    pub fn with_key_set(mut self, key_set: Arc<JwksCache>) -> Self {
        self.key_set = Some(key_set);
        self
    }

    /// Sets `id_token_signed_response_alg`, the one algorithm an ID token
    /// may have; RS256 without this. There is no key for the HMAC
    /// algorithms.
    pub fn with_id_token_algorithm(mut self, algorithm: Algorithm) -> Self {
        self.id_token_algorithm = algorithm;
        self
    }

    /// Begin an authorization code + PKCE flow.
    /// Returns (AuthorizationRequest, state) — caller redirects user to IdP URL.
    pub async fn begin_auth(&self, scope: &str) -> (AuthorizationRequest, PkceVerifier) {
        let verifier = PkceVerifier::new();
        let challenge = verifier.challenge();
        let req = AuthorizationRequest::new(
            self.client_id.clone(),
            self.redirect_uri.clone(),
            scope.to_string(),
            &challenge,
        );
        let state = req.state.clone();
        let mut pending = self.pending.write().await;
        pending.retain(|_, auth| auth.is_current());
        pending.insert(
            state,
            PendingAuth {
                request: req.clone(),
                verifier: verifier.clone(),
                created_at: chrono::Utc::now(),
            },
        );
        (req, verifier)
    }

    /// Complete authorization by exchanging code for tokens.
    ///
    /// `state` has to be the one of a request made in the last ten minutes,
    /// and is good for one answer. `code_verifier` has to match the
    /// challenge of that request. If the request asked for `openid`, the
    /// answer has to have an ID token, and an ID token in it has to be valid
    /// for the `nonce` of the request.
    pub async fn complete_auth(
        &self,
        code: &str,
        state: &str,
        code_verifier: &str,
        token_endpoint: &str,
    ) -> Result<OidcTokenResponse, String> {
        // Retrieve and remove pending auth
        let pending = self
            .pending
            .write()
            .await
            .remove(state)
            .filter(PendingAuth::is_current)
            .ok_or("Unknown or expired state")?;

        // Validate PKCE
        let challenge = PkceChallenge(pending.request.code_challenge.clone());
        if !PkceVerifier(code_verifier.to_string()).verify_s256(&challenge) {
            return Err("PKCE code_verifier does not match code_challenge".to_string());
        }

        // Exchange code for tokens
        let mut form = vec![
            ("grant_type", "authorization_code".to_string()),
            ("code", code.to_string()),
            ("redirect_uri", self.redirect_uri.clone()),
            ("code_verifier", code_verifier.to_string()),
            ("client_id", self.client_id.clone()),
        ];
        if let Some(ref secret) = self.client_secret {
            form.push(("client_secret", secret.clone()));
        }

        let tokens = self.request_tokens(token_endpoint, &form).await?;
        let openid = pending
            .request
            .scope
            .split_whitespace()
            .any(|scope| scope == "openid");
        match &tokens.id_token {
            Some(id_token) => {
                let nonce = pending.request.nonce.as_deref();
                self.verify_id_token(id_token, nonce, Some(&tokens.access_token))
                    .await?;
            }
            None if openid => return Err("The token response has no ID token".to_string()),
            None => {}
        }
        Ok(tokens)
    }

    /// Sends `form` to the token endpoint and reads the tokens.
    async fn request_tokens(
        &self,
        token_endpoint: &str,
        form: &[(&str, String)],
    ) -> Result<OidcTokenResponse, String> {
        let resp = self
            .http
            .post(token_endpoint)
            .form(form)
            .send()
            .await
            .map_err(|e| format!("Token request failed: {e}"))?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            warn!(%status, %body, "Token endpoint returned an error");
            return Err(format!("Token endpoint returned {status}"));
        }

        let tokens = resp
            .json::<OidcTokenResponse>()
            .await
            .map_err(|e| format!("Token response parse failed: {e}"))?;
        // RFC 6749 section 7.1: a token of an unknown type is not used.
        if !tokens.token_type.eq_ignore_ascii_case("Bearer") {
            return Err("The token type of the response is not Bearer".to_string());
        }
        Ok(tokens)
    }

    /// Verifies an ID token (OpenID Connect Core 1.0, section 3.1.3.7):
    ///
    /// * the signature, with the key set and the one configured algorithm;
    /// * `iss` is the issuer, `aud` has the client ID; with several
    ///   audiences `azp` is there, and it is the client ID if it is there;
    /// * the time is before `exp` and not before `nbf`, and `iat` is not in
    ///   the future; a minute of difference is allowed;
    /// * `sub` is not empty;
    /// * `nonce` is the one that was sent, if one was sent;
    /// * `at_hash`, if it is there, is the hash of `access_token`, if that
    ///   is given (section 3.1.3.8). For EdDSA no specification names the
    ///   hash function, so an ID token with both is refused there.
    pub async fn verify_id_token(
        &self,
        id_token: &str,
        nonce: Option<&str>,
        access_token: Option<&str>,
    ) -> Result<IdTokenClaims, String> {
        const REFUSED: &str = "The ID token is not valid";
        match self.check_id_token(id_token, nonce, access_token).await {
            Ok(claims) => Ok(claims),
            Err(reason) => {
                warn!(%reason, "ID token refused");
                Err(REFUSED.to_string())
            }
        }
    }

    async fn check_id_token(
        &self,
        id_token: &str,
        nonce: Option<&str>,
        access_token: Option<&str>,
    ) -> Result<IdTokenClaims, String> {
        let key_set = self.key_set.as_ref().ok_or("no key set is configured")?;
        if self.issuer_url.is_empty() || self.client_id.is_empty() {
            return Err("no issuer or no client ID is configured".to_string());
        }
        let mut validation = Validation::new(self.id_token_algorithm);
        validation.set_issuer(&[&self.issuer_url]);
        validation.set_audience(&[&self.client_id]);
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        validation.validate_nbf = true;
        validation.leeway = LEEWAY.unsigned_abs();
        let VerifiedIdToken {
            claims,
            azp,
            at_hash,
        } = verify_with_cache::<VerifiedIdToken>(id_token, key_set, &validation)
            .await?
            .map_err(|refusal| refusal.to_string())?
            .claims;

        let several = claims.aud.as_array().is_some_and(|list| list.len() > 1);
        match azp {
            Some(azp) if azp != self.client_id => return Err("azp is another client".into()),
            None if several => return Err("several audiences and no azp".into()),
            _ => {}
        }
        if claims.sub.is_empty() {
            return Err("sub is empty".into());
        }
        if claims.iat > chrono::Utc::now().timestamp() + LEEWAY {
            return Err("iat is in the future".into());
        }
        if let Some(sent) = nonce {
            let received = claims.nonce.as_deref().ok_or("no nonce")?;
            if !ct_eq(sent.as_bytes(), received.as_bytes()) {
                return Err("nonce is not the one that was sent".into());
            }
        }
        if let (Some(at_hash), Some(access_token)) = (at_hash, access_token) {
            let expected = left_half_hash(self.id_token_algorithm, access_token)
                .ok_or("at_hash is not supported for this algorithm")?;
            if !ct_eq(expected.as_bytes(), at_hash.as_bytes()) {
                return Err("at_hash is not the one of the access token".into());
            }
        }
        Ok(claims)
    }

    /// Refresh tokens using a refresh_token. An ID token in the answer is
    /// verified. Its `sub` is not compared with the one of the first ID
    /// token (OpenID Connect Core section 12.2), which this client does not
    /// keep: [`Self::verify_id_token`] returns the claims for that.
    pub async fn refresh_tokens(
        &self,
        refresh_token: &str,
        token_endpoint: &str,
    ) -> Result<OidcTokenResponse, String> {
        let mut form = vec![
            ("grant_type", "refresh_token".to_string()),
            ("refresh_token", refresh_token.to_string()),
            ("client_id", self.client_id.clone()),
        ];
        if let Some(ref secret) = self.client_secret {
            form.push(("client_secret", secret.clone()));
        }

        let tokens = self.request_tokens(token_endpoint, &form).await?;
        if let Some(id_token) = &tokens.id_token {
            self.verify_id_token(id_token, None, Some(&tokens.access_token))
                .await?;
        }
        Ok(tokens)
    }
}

/// `at_hash`: the left half of the hash of `token`, with the hash function
/// of the signature algorithm, in base64url.
fn left_half_hash(algorithm: Algorithm, token: &str) -> Option<String> {
    use ring::digest::{SHA384, SHA512};
    let function = match algorithm {
        Algorithm::RS256 | Algorithm::PS256 | Algorithm::ES256 => &SHA256,
        Algorithm::RS384 | Algorithm::PS384 | Algorithm::ES384 => &SHA384,
        Algorithm::RS512 | Algorithm::PS512 => &SHA512,
        _ => return None,
    };
    let hash = digest(function, token.as_bytes());
    let hash = hash.as_ref();
    Some(URL_SAFE_NO_PAD.encode(&hash[..hash.len() / 2]))
}

/// Simple percent-encoding for query string building.
mod urlencoding {
    pub fn encode(s: &str) -> String {
        let mut result = String::new();
        for byte in s.bytes() {
            match byte {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    result.push(byte as char);
                }
                _ => {
                    result.push_str(&format!("%{byte:02X}"));
                }
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_verifier_challenge_roundtrip() {
        let verifier = PkceVerifier::new();
        let challenge = verifier.challenge();
        assert!(verifier.verify_s256(&challenge));
    }

    #[test]
    fn pkce_challenge_is_deterministic() {
        let verifier = PkceVerifier("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk".to_string());
        let c1 = verifier.challenge();
        let c2 = verifier.challenge();
        assert_eq!(c1, c2);
    }

    #[test]
    fn pkce_wrong_verifier_fails() {
        let v1 = PkceVerifier::new();
        let v2 = PkceVerifier::new();
        let challenge = v1.challenge();
        // v2 must not verify against v1's challenge
        assert!(!v2.verify_s256(&challenge));
    }

    #[test]
    fn pkce_rfc7636_test_vector() {
        // RFC 7636 §B test vector
        let verifier = PkceVerifier("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk".to_string());
        let challenge = verifier.challenge();
        assert_eq!(challenge.0, "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    #[test]
    fn authorization_request_has_required_fields() {
        let verifier = PkceVerifier::new();
        let challenge = verifier.challenge();
        let req = AuthorizationRequest::new(
            "cave-client".to_string(),
            "https://app.example.com/callback".to_string(),
            "openid profile email".to_string(),
            &challenge,
        );
        assert_eq!(req.response_type, "code");
        assert_eq!(req.code_challenge_method, "S256");
        assert_eq!(req.code_challenge, challenge.0);
        assert!(!req.state.is_empty());
    }

    #[test]
    fn authorization_request_query_string() {
        let verifier = PkceVerifier("test-verifier-abc123".to_string());
        let challenge = verifier.challenge();
        let req = AuthorizationRequest {
            client_id: "myclient".to_string(),
            redirect_uri: "https://example.com/cb".to_string(),
            response_type: "code".to_string(),
            scope: "openid".to_string(),
            state: "mystate".to_string(),
            nonce: None,
            code_challenge: challenge.0,
            code_challenge_method: "S256".to_string(),
        };
        let qs = req.to_query_string();
        assert!(qs.contains("client_id=myclient"));
        assert!(qs.contains("response_type=code"));
        assert!(qs.contains("code_challenge_method=S256"));
    }

    #[tokio::test]
    async fn begin_auth_stores_pending_flow() {
        let client = OidcClient::new(
            "https://example.okta.com".to_string(),
            "cave-client".to_string(),
            None,
            "https://app.cave.dev/callback".to_string(),
        );
        let (req, _verifier) = client.begin_auth("openid profile email").await;
        let pending = client.pending.read().await;
        assert!(pending.contains_key(&req.state));
    }
}
