// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A provider elsewhere that people sign in at: OpenID Connect with an
//! authorization code and PKCE, for a server that keeps nothing in between.
//!
//! The caller keeps what it has sent ([`Sent`]) with the browser that has begun,
//! compares `state`, and gets an [`Account`]: the issuer and the subject, and
//! nothing that somebody at the provider could change into that of another
//! person. Who that is here, [`crate::people::People::with_account`] says.
//!
//! What the provider says about itself is read from its document (OpenID
//! Connect Discovery 1.0, section 4), at the first use and once an hour after
//! that. Its certificate has to be one that everybody trusts.

use crate::jwks::JwksCache;
use crate::oidc::OidcClient;
use crate::people::Account;
use jsonwebtoken::Algorithm;
use reqwest::{RequestBuilder, Url};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::fmt;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

/// How long a document is used.
const DOCUMENT_LASTS: Duration = Duration::from_secs(60 * 60);
/// How long nobody asks for it again when there was none: everybody who wants to
/// sign in would wait for that, one after the other.
const NONE_LASTS: Duration = Duration::from_secs(10);
/// How long the provider can take for an answer.
const PATIENCE: Duration = Duration::from_secs(10);
/// The longest answer that is read.
const LONGEST: usize = 1024 * 1024;
/// The first one that the provider has as well. RS256 is the one that every
/// provider has to have (OpenID Connect Discovery 1.0, section 3).
const ALGORITHMS: [(&str, Algorithm); 4] = [
    ("RS256", Algorithm::RS256),
    ("ES256", Algorithm::ES256),
    ("PS256", Algorithm::PS256),
    ("EdDSA", Algorithm::EdDSA),
];

/// Why nobody has come from the provider. The text is for the log: it has
/// neither the secret nor what the provider has answered.
#[derive(Debug, thiserror::Error)]
pub enum OutsideError {
    #[error("the setting: {0}")]
    Setting(&'static str),
    /// It does not answer, or not what it has to.
    #[error("{0}")]
    Provider(String),
    /// The answer to the browser does not count.
    #[error("the answer: {0}")]
    Answer(&'static str),
}

/// What the browser comes back with.
#[derive(Debug, Clone, Copy)]
pub struct Answer<'a> {
    pub code: &'a str,
    /// Whose answer it is (RFC 9207), if it says so.
    pub iss: Option<&'a str>,
}

/// What it was sent away with.
#[derive(Clone, Copy)]
pub struct Sent<'a> {
    pub callback: &'a str,
    pub nonce: &'a str,
    /// The verifier of the challenge (RFC 7636).
    pub verifier: &'a str,
}

/// What came of the last question, or why nothing did.
type Asked = Result<Arc<Known>, String>;

pub struct Provider {
    issuer: String,
    client_id: String,
    secret: Option<String>,
    http: reqwest::Client,
    known: Mutex<Option<(Instant, Asked)>>,
}

impl fmt::Debug for Provider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Provider")
            .field("issuer", &self.issuer)
            .field("client_id", &self.client_id)
            .finish_non_exhaustive()
    }
}

/// OpenID Connect Discovery 1.0, section 3.
#[derive(Deserialize)]
struct Document {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    jwks_uri: String,
    #[serde(default)]
    id_token_signing_alg_values_supported: Vec<String>,
    #[serde(default)]
    token_endpoint_auth_methods_supported: Vec<String>,
    #[serde(default)]
    authorization_response_iss_parameter_supported: bool,
}

struct Known {
    authorization_endpoint: Url,
    token_endpoint: Url,
    /// Whether the secret goes into the form, and not into `Authorization`.
    in_the_form: bool,
    says_iss: bool,
    /// Checks the ID tokens.
    client: OidcClient,
}

/// RFC 6749, section 5.1. The rest of it is not used.
#[derive(Deserialize)]
struct Tokens {
    access_token: String,
    token_type: String,
    id_token: Option<String>,
}

/// Whether a secret can go there: with `https`, or to this computer.
fn is_safe(url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default();
    let address = host.trim_start_matches('[').trim_end_matches(']');
    let is_here = address.parse::<IpAddr>().map(|ip| ip.is_loopback());
    match url.scheme() {
        "https" => true,
        "http" => is_here.unwrap_or(host == "localhost"),
        _ => false,
    }
}

impl Provider {
    pub fn new(issuer: &str, client_id: &str, secret: Option<&str>) -> Result<Self, OutsideError> {
        let url = Url::parse(issuer).ok().filter(is_safe);
        let is_plain = |url: &Url| {
            let has_name = !url.username().is_empty() || url.password().is_some();
            !has_name && url.query().is_none() && url.fragment().is_none()
        };
        if !url.is_some_and(|url| is_plain(&url)) {
            let why = "the issuer is an address with https, or one of this computer, with neither \
                       a name nor a query in it";
            return Err(OutsideError::Setting(why));
        }
        if client_id.is_empty() {
            return Err(OutsideError::Setting("there is no client ID"));
        }
        // An endpoint does not lead elsewhere, and what goes there has the secret
        // in it.
        let http = reqwest::Client::builder()
            .timeout(PATIENCE)
            .redirect(reqwest::redirect::Policy::none())
            .build();
        let no_tls = |_| OutsideError::Setting("there is no TLS on this computer");
        Ok(Self {
            issuer: issuer.into(),
            client_id: client_id.into(),
            secret: secret.map(str::to_owned),
            http: http.map_err(no_tls)?,
            known: Mutex::default(),
        })
    }

    pub fn issuer(&self) -> &str {
        &self.issuer
    }

    /// Where a browser goes to sign in. `challenge` is the one of the verifier,
    /// with S256.
    pub async fn address(
        &self,
        callback: &str,
        state: &str,
        nonce: &str,
        challenge: &str,
    ) -> Result<String, OutsideError> {
        let mut address = self.known().await?.authorization_endpoint.clone();
        address.query_pairs_mut().extend_pairs([
            ("client_id", self.client_id.as_str()),
            ("redirect_uri", callback),
            ("response_type", "code"),
            ("scope", "openid"),
            ("state", state),
            ("nonce", nonce),
            ("code_challenge", challenge),
            ("code_challenge_method", "S256"),
        ]);
        Ok(address.into())
    }

    /// Whose account the code is of.
    pub async fn redeem(
        &self,
        answer: Answer<'_>,
        sent: Sent<'_>,
    ) -> Result<Account, OutsideError> {
        let known = self.known().await?;
        match answer.iss {
            Some(iss) if iss != self.issuer => {
                return Err(OutsideError::Answer("it is of another provider"));
            }
            None if known.says_iss => {
                return Err(OutsideError::Answer("it does not say whose it is"));
            }
            _ => {}
        }
        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("code", answer.code),
            ("redirect_uri", sent.callback),
            ("code_verifier", sent.verifier),
        ];
        let mut request = self.http.post(known.token_endpoint.clone());
        match &self.secret {
            Some(secret) if !known.in_the_form => {
                // RFC 6749, section 2.3.1.
                let written = |text: &str| form_urlencoded(text);
                request = request.basic_auth(written(&self.client_id), Some(written(secret)));
            }
            secret => {
                form.push(("client_id", &self.client_id));
                form.extend(
                    secret
                        .as_ref()
                        .map(|secret| ("client_secret", secret.as_str())),
                );
            }
        }
        let tokens: Tokens = read(request.form(&form)).await?;
        if !tokens.token_type.eq_ignore_ascii_case("Bearer") {
            let why = "the token of the provider is of an unknown type";
            return Err(OutsideError::Provider(why.into()));
        }
        let id_token = tokens.id_token.as_deref();
        let id_token = id_token.ok_or(OutsideError::Answer("there is no ID token"))?;
        let access = Some(tokens.access_token.as_str());
        let claims = known
            .client
            .verify_id_token(id_token, Some(sent.nonce), access);
        let claims = claims.await;
        let claims = claims.map_err(|_| OutsideError::Answer("the ID token is not valid"))?;
        Ok(Account {
            issuer: claims.iss,
            subject: claims.sub,
        })
    }

    /// What the provider says about itself. Whoever comes while somebody asks
    /// waits for that.
    async fn known(&self) -> Result<Arc<Known>, OutsideError> {
        let mut known = self.known.lock().await;
        let is_good = |since: &Instant, known: &Asked| {
            let lasts = known.as_ref().map_or(NONE_LASTS, |_| DOCUMENT_LASTS);
            since.elapsed() < lasts
        };
        if !known
            .as_ref()
            .is_some_and(|(since, known)| is_good(since, known))
        {
            let asked = self.ask().await.map(Arc::new);
            *known = Some((Instant::now(), asked.map_err(|error| error.to_string())));
        }
        match &*known {
            Some((_, Ok(known))) => Ok(known.clone()),
            Some((_, Err(why))) => Err(OutsideError::Provider(why.clone())),
            None => Err(OutsideError::Provider("nobody has asked it".into())),
        }
    }

    async fn ask(&self) -> Result<Known, OutsideError> {
        let wrong =
            |what: &str| OutsideError::Provider(format!("the document of the provider: {what}"));
        let issuer = self.issuer.trim_end_matches('/');
        let address = format!("{issuer}/.well-known/openid-configuration");
        let document: Document = read(self.http.get(address)).await?;
        if document.issuer != self.issuer {
            return Err(wrong("it is of another issuer"));
        }
        let endpoint = |address: &str| {
            let address = Url::parse(address).ok().filter(is_safe);
            address.ok_or_else(|| wrong("an address in it has no https"))
        };
        let names = &document.id_token_signing_alg_values_supported;
        let has = |name: &str| names.iter().any(|of| of == name);
        let algorithm = ALGORITHMS
            .iter()
            .find(|(name, _)| names.is_empty() || has(name));
        let (_, algorithm) = algorithm.ok_or_else(|| wrong("no algorithm that is known here"))?;
        let methods = &document.token_endpoint_auth_methods_supported;
        let takes = |name: &str| methods.iter().any(|of| of == name);
        let keys = JwksCache::new(endpoint(&document.jwks_uri)?.into());
        let client = OidcClient::new(
            self.issuer.clone(),
            self.client_id.clone(),
            None,
            String::new(),
        );
        Ok(Known {
            authorization_endpoint: endpoint(&document.authorization_endpoint)?,
            token_endpoint: endpoint(&document.token_endpoint)?,
            // Without the list it is `client_secret_basic`.
            in_the_form: takes("client_secret_post") && !takes("client_secret_basic"),
            says_iss: document.authorization_response_iss_parameter_supported,
            client: client
                .with_key_set(Arc::new(keys))
                .with_id_token_algorithm(*algorithm),
        })
    }
}

/// A text as a form has it.
fn form_urlencoded(text: &str) -> String {
    serde_urlencoded::to_string([("", text)])
        .unwrap_or_default()
        .trim_start_matches('=')
        .into()
}

/// Sends a request, and reads the JSON of the answer.
async fn read<T: DeserializeOwned>(request: RequestBuilder) -> Result<T, OutsideError> {
    let wrong = |error: reqwest::Error| {
        OutsideError::Provider(format!("the provider: {}", error.without_url()))
    };
    let mut answer = request.send().await.map_err(wrong)?;
    if !answer.status().is_success() {
        let status = answer.status();
        return Err(OutsideError::Provider(format!(
            "the provider answers {status}"
        )));
    }
    let mut body = Vec::new();
    while let Some(part) = answer.chunk().await.map_err(wrong)? {
        if body.len() + part.len() > LONGEST {
            return Err(OutsideError::Provider(
                "the answer of the provider is too long".into(),
            ));
        }
        body.extend_from_slice(&part);
    }
    // The error of serde can have a part of the text.
    let read = serde_json::from_slice(&body);
    read.map_err(|_| {
        OutsideError::Provider("the answer of the provider is not what it has to be".into())
    })
}
