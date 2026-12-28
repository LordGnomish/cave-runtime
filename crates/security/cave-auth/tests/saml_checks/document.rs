// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Responses for the tests of this directory.

use std::sync::OnceLock;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use cave_auth::saml::SamlError;
use cave_auth::saml::web_sso::{ResponseCheck, VerifiedResponse, verify_response};
use cave_auth::saml::xml_signature::TrustedKey;
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use rcgen::{CertificateParams, KeyPair};
use sha2::{Digest, Sha256};

pub const IDP: &str = "https://idp.example.com";
pub const SP: &str = "https://sp.example.com";
pub const ACS: &str = "https://sp.example.com/acs";
pub const REQUEST: &str = "_request-1";

const EXC_C14N: &str = "http://www.w3.org/2001/10/xml-exc-c14n#";
const ENVELOPED: &str = "http://www.w3.org/2000/09/xmldsig#enveloped-signature";
const DS: &str = r#" xmlns:ds="http://www.w3.org/2000/09/xmldsig#""#;
pub const SUCCESS: &str = "urn:oasis:names:tc:SAML:2.0:status:Success";

/// The moment the tests take place.
pub fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000, 0).expect("a time")
}

pub fn at(seconds: i64) -> String {
    (now() + Duration::seconds(seconds)).to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// A key of the identity provider, with a certificate for it.
pub struct Signer {
    key: Key,
    certificate: Vec<u8>,
}

enum Key {
    Ecdsa(KeyPair),
    Rsa(rsa::PrivateKey),
}

impl Signer {
    pub fn ecdsa() -> Self {
        let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).expect("a key");
        Self {
            certificate: certificate(&key, 2100),
            key: Key::Ecdsa(key),
        }
    }

    pub fn rsa(bits: usize) -> Self {
        use rsa::pkcs8::EncodePrivateKey as _;
        let key = rsa::PrivateKey::new(&mut getrandom::SysRng, bits).expect("an RSA key");
        let der = key.to_pkcs8_der().expect("PKCS#8");
        let pair = KeyPair::try_from(der.as_bytes()).expect("a key pair");
        Self {
            certificate: certificate(&pair, 2100),
            key: Key::Rsa(key),
        }
    }

    pub fn trusted(&self) -> TrustedKey {
        TrustedKey::from_certificate(&self.certificate, now()).expect("a key to trust")
    }

    pub fn algorithm(&self) -> &'static str {
        match self.key {
            Key::Ecdsa(_) => "http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha256",
            Key::Rsa(_) => "http://www.w3.org/2001/04/xmldsig-more#rsa-sha256",
        }
    }

    pub fn sign(&self, message: &[u8]) -> String {
        match &self.key {
            Key::Ecdsa(key) => {
                use p256::ecdsa::signature::Signer as _;
                use p256::pkcs8::DecodePrivateKey as _;
                let key = p256::ecdsa::SigningKey::from_pkcs8_der(&key.serialize_der());
                let signature: p256::ecdsa::Signature = key.expect("the key").sign(message);
                STANDARD.encode(signature.to_bytes())
            }
            Key::Rsa(key) => {
                use rsa::signature::{SignatureEncoding as _, Signer as _};
                let key = rsa::pkcs1v15::SigningKey::<rsa::sha2::Sha256>::new(key.clone());
                STANDARD.encode(key.sign(message).to_bytes())
            }
        }
    }
}

pub fn certificate(key: &KeyPair, not_after: i32) -> Vec<u8> {
    let mut params = CertificateParams::default();
    params.not_after = rcgen::date_time_ymd(not_after, 1, 1);
    params
        .self_signed(key)
        .expect("a certificate")
        .der()
        .to_vec()
}

pub fn signer() -> &'static Signer {
    static SIGNER: OnceLock<Signer> = OnceLock::new();
    SIGNER.get_or_init(Signer::ecdsa)
}

/// The parts of an Assertion that a test changes. Every part is XML text.
#[derive(Clone)]
pub struct Assertion {
    pub id: String,
    pub attributes: String,
    pub issuer: String,
    pub subject: String,
    pub conditions: String,
    pub statements: String,
}

impl Default for Assertion {
    fn default() -> Self {
        Self {
            id: "_assertion-1".into(),
            attributes: format!(r#" IssueInstant="{}" Version="2.0""#, at(0)),
            issuer: element("Issuer", IDP),
            subject: subject("alice", &confirmation(&data(REQUEST, ACS, 300))),
            conditions: conditions(&at(-10), &at(300), &audience(&[SP])),
            statements: format!(
                concat!(
                    r#"<saml:AuthnStatement AuthnInstant="{}" SessionIndex="s-1">"#,
                    "<saml:AuthnContext></saml:AuthnContext></saml:AuthnStatement>",
                    r#"<saml:AttributeStatement><saml:Attribute Name="group">"#,
                    "<saml:AttributeValue>staff</saml:AttributeValue>",
                    "</saml:Attribute></saml:AttributeStatement>",
                ),
                at(0)
            ),
        }
    }
}

pub fn element(name: &str, content: &str) -> String {
    format!("<saml:{name}>{content}</saml:{name}>")
}

pub fn subject(name: &str, confirmations: &str) -> String {
    element(
        "Subject",
        &format!("{}{confirmations}", element("NameID", name)),
    )
}

pub fn confirmation(data: &str) -> String {
    format!(
        r#"<saml:SubjectConfirmation Method="urn:oasis:names:tc:SAML:2.0:cm:bearer">{data}</saml:SubjectConfirmation>"#
    )
}

pub fn data(in_response_to: &str, recipient: &str, seconds: i64) -> String {
    let end = at(seconds);
    format!(
        r#"<saml:SubjectConfirmationData InResponseTo="{in_response_to}" NotOnOrAfter="{end}" Recipient="{recipient}"></saml:SubjectConfirmationData>"#
    )
}

pub fn audience(names: &[&str]) -> String {
    let names: String = names.iter().map(|name| element("Audience", name)).collect();
    element("AudienceRestriction", &names)
}

pub fn conditions(not_before: &str, not_on_or_after: &str, content: &str) -> String {
    format!(
        r#"<saml:Conditions NotBefore="{not_before}" NotOnOrAfter="{not_on_or_after}">{content}</saml:Conditions>"#
    )
}

/// What a test changes in a signature.
#[derive(Clone)]
pub struct Signing {
    pub reference: Option<String>,
    pub canonicalization: String,
    pub transforms: Vec<String>,
    pub digest_method: String,
    pub signature_method: Option<String>,
    /// Behind `SignatureValue`.
    pub behind: String,
}

impl Default for Signing {
    fn default() -> Self {
        Self {
            reference: None,
            canonicalization: EXC_C14N.into(),
            transforms: vec![ENVELOPED.into(), EXC_C14N.into()],
            digest_method: "http://www.w3.org/2001/04/xmlenc#sha256".into(),
            signature_method: None,
            behind: String::new(),
        }
    }
}

impl Signing {
    /// The signature element for an element with this ID, whose canonical
    /// form without the signature is `canonical`.
    pub fn element(&self, signer: &Signer, id: &str, canonical: &str) -> String {
        let reference = self.reference.clone().unwrap_or(format!("#{id}"));
        let transforms: String = self
            .transforms
            .iter()
            .map(|name| format!(r#"<ds:Transform Algorithm="{name}"></ds:Transform>"#))
            .collect();
        let content = format!(
            concat!(
                r#"<ds:CanonicalizationMethod Algorithm="{}"></ds:CanonicalizationMethod>"#,
                r#"<ds:SignatureMethod Algorithm="{}"></ds:SignatureMethod>"#,
                r#"<ds:Reference URI="{}"><ds:Transforms>{}</ds:Transforms>"#,
                r#"<ds:DigestMethod Algorithm="{}"></ds:DigestMethod>"#,
                "<ds:DigestValue>{}</ds:DigestValue></ds:Reference>",
            ),
            self.canonicalization,
            self.signature_method
                .as_deref()
                .unwrap_or(signer.algorithm()),
            reference,
            transforms,
            self.digest_method,
            STANDARD.encode(Sha256::digest(canonical)),
        );
        // On its own, SignedInfo declares the prefix it uses.
        let value = signer.sign(format!("<ds:SignedInfo{DS}>{content}</ds:SignedInfo>").as_bytes());
        format!(
            "<ds:Signature{DS}><ds:SignedInfo>{content}</ds:SignedInfo><ds:SignatureValue>{value}</ds:SignatureValue>{}</ds:Signature>",
            self.behind
        )
    }
}

impl Assertion {
    /// The canonical form, with `signature` behind the Issuer.
    pub fn xml(&self, signature: &str) -> String {
        format!(
            r#"<saml:Assertion xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion" ID="{}"{}>{}{signature}{}{}{}</saml:Assertion>"#,
            self.id, self.attributes, self.issuer, self.subject, self.conditions, self.statements
        )
    }

    pub fn signed(&self) -> String {
        self.signed_with(signer(), &Signing::default())
    }

    pub fn signed_with(&self, signer: &Signer, signing: &Signing) -> String {
        self.xml(&signing.element(signer, &self.id, &self.xml("")))
    }
}

/// The parts of a Response.
#[derive(Clone)]
pub struct Response {
    /// The attributes behind `Destination`, which come before it in the
    /// alphabet or not: a signed Response needs them in order.
    pub destination: Option<String>,
    pub in_response_to: Option<String>,
    pub version: String,
    pub issuer: String,
    pub status: String,
    pub content: String,
}

impl Response {
    pub fn with(content: impl Into<String>) -> Self {
        Self {
            destination: Some(ACS.into()),
            in_response_to: Some(REQUEST.into()),
            version: "2.0".into(),
            issuer: format!(
                r#"<saml:Issuer xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion">{IDP}</saml:Issuer>"#
            ),
            status: status(SUCCESS),
            content: content.into(),
        }
    }

    /// The canonical form, with `signature` behind the Issuer.
    pub fn xml(&self, signature: &str) -> String {
        let attribute = |name: &str, value: &Option<String>| match value {
            Some(value) => format!(r#" {name}="{value}""#),
            None => String::new(),
        };
        format!(
            r#"<samlp:Response xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol"{} ID="_response-1"{} IssueInstant="{}" Version="{}">{}{signature}{}{}</samlp:Response>"#,
            attribute("Destination", &self.destination),
            attribute("InResponseTo", &self.in_response_to),
            at(0),
            self.version,
            self.issuer,
            self.status,
            self.content,
        )
    }

    pub fn signed(&self) -> String {
        let signature = Signing::default().element(signer(), "_response-1", &self.xml(""));
        self.xml(&signature)
    }
}

pub fn status(code: &str) -> String {
    format!(r#"<samlp:Status><samlp:StatusCode Value="{code}"></samlp:StatusCode></samlp:Status>"#)
}

/// Checks `xml` as the answer to [`REQUEST`], with the key of [`signer`].
pub fn check(xml: &str) -> Result<VerifiedResponse, SamlError> {
    check_with(xml, &[signer().trusted()], Some(REQUEST))
}

pub fn check_with(
    xml: &str,
    keys: &[TrustedKey],
    in_response_to: Option<&str>,
) -> Result<VerifiedResponse, SamlError> {
    verify_response(
        xml.as_bytes(),
        &ResponseCheck {
            idp_entity_id: IDP,
            idp_keys: keys,
            sp_entity_id: SP,
            acs_url: ACS,
            in_response_to,
            now: now(),
        },
    )
}

/// The name that is signed in with `assertion`, signed, in a Response.
pub fn accepted(assertion: &Assertion) -> bool {
    check(&Response::with(assertion.signed()).xml("")).is_ok()
}
