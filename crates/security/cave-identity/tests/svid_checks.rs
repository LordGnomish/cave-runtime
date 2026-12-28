// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What an SVID has to be before it counts: a JWT-SVID as the SPIFFE document
//! about it says, and an X.509-SVID with a chain of signatures up to an
//! authority of the bundle.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use cave_identity::models::{RegistrationEntry, SpiffeId, TrustDomain, X509Svid};
use cave_identity::server_ca::{RotationParams, ServerCa};
use cave_identity::{bundle, jwt_svid, x509_svid};
use chrono::{Duration, Utc};
use rcgen::{
    BasicConstraints, CertificateParams, CustomExtension, IsCa, Issuer, KeyPair, KeyUsagePurpose,
    PublicKeyData as _, SanType,
};
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
use serde_json::{Value, json};
use x509_parser::prelude::{FromDer, GeneralName, X509Certificate};

const WHO: &str = "spiffe://example.org/svc";
const FOR: &str = "api.example.com";

fn server_with(params: RotationParams) -> ServerCa {
    let ca = ServerCa::new(TrustDomain::new("example.org"), params);
    ca.bootstrap(Utc::now()).unwrap();
    ca
}

fn server() -> ServerCa {
    server_with(RotationParams::default())
}

fn entry() -> RegistrationEntry {
    RegistrationEntry {
        id: "e1".into(),
        spiffe_id: SpiffeId::new(WHO),
        parent_id: SpiffeId::new("spiffe://example.org/spire/agent/k8s_psat/n"),
        ..Default::default()
    }
}

// ── JWT-SVID ─────────────────────────────────────────────────────────────────

/// A token with these parts, signed with the key of `ca`.
fn signed(ca: &ServerCa, header: &Value, claims: &Value) -> String {
    let key = ca.current_jwt_key().unwrap().key.private_key_der.unwrap();
    let random = ring::rand::SystemRandom::new();
    let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &key, &random).unwrap();
    let text = format!(
        "{}.{}",
        B64URL.encode(header.to_string()),
        B64URL.encode(claims.to_string())
    );
    let signature = pair.sign(&random, text.as_bytes()).unwrap();
    format!("{text}.{}", B64URL.encode(signature))
}

/// Whether a token is accepted whose header or claims have `change` in them.
/// `null` takes a member away.
fn is_accepted(ca: &ServerCa, of_header: &Value, of_claims: &Value) -> bool {
    let kid = ca.current_jwt_key().unwrap().key.key_id;
    let now = Utc::now().timestamp();
    let mut header = json!({"alg": "ES256", "typ": "JWT", "kid": kid});
    let mut claims = json!({"sub": WHO, "aud": [FOR], "exp": now + 60, "iat": now});
    for (whole, change) in [(&mut header, of_header), (&mut claims, of_claims)] {
        for (name, value) in change.as_object().unwrap() {
            whole[name] = value.clone();
        }
        whole.as_object_mut().unwrap().retain(|_, v| !v.is_null());
    }
    jwt_svid::verify(&signed(ca, &header, &claims), FOR, &ca.trust_bundle()).is_ok()
}

#[test]
fn a_jwt_svid_has_the_claims_that_it_needs() {
    let ca = server();
    let now = Utc::now().timestamp();
    for (claims, expected) in [
        (json!({}), true),
        (json!({"aud": FOR}), true),
        (json!({"aud": ["other", FOR]}), true),
        (json!({"iat": null}), true),
        (json!({"nbf": now}), true),
        (json!({"nbf": now - 60, "jti": "1"}), true),
        (json!({"exp": now as f64 + 60.5}), true),
        (json!({"aud": "other"}), false),
        (json!({"aud": []}), false),
        (json!({"aud": null}), false),
        (json!({"aud": 1}), false),
        (json!({"exp": now}), false),
        (json!({"exp": now - 60}), false),
        (json!({"exp": null}), false),
        (json!({"exp": "4102444800"}), false),
        (json!({"nbf": now + 60}), false),
        (json!({"nbf": "0"}), false),
        (json!({"sub": null}), false),
        (json!({"sub": ""}), false),
        (json!({"sub": "svc"}), false),
        (json!({"sub": "spiffe://example.com/svc"}), false),
        (json!({"sub": "spiffe://sub.example.org/svc"}), false),
        (json!({"sub": "spiffe://example.org/../svc"}), false),
        (json!({"sub": "https://example.org/svc"}), false),
    ] {
        assert_eq!(is_accepted(&ca, &json!({}), &claims), expected, "{claims}");
    }
}

#[test]
fn a_jwt_svid_has_a_header_that_is_understood() {
    let ca = server();
    for (header, expected) in [
        (json!({"typ": null}), true),
        (json!({"typ": "JOSE"}), true),
        (json!({"typ": "at+jwt"}), false),
        (json!({"typ": 1}), false),
        (json!({"alg": "none"}), false),
        (json!({"alg": "HS256"}), false),
        (json!({"crit": ["exp"], "exp": 1}), false),
        (json!({"crit": []}), false),
        (json!({"kid": "another"}), false),
        (json!({"kid": null}), false),
    ] {
        assert_eq!(is_accepted(&ca, &header, &json!({})), expected, "{header}");
    }
}

#[test]
fn a_key_that_has_ended_is_no_longer_good() {
    let ca = server();
    let token = jwt_svid::issue(&ca, &entry(), vec![FOR.into()]).unwrap();
    let mut bundle = ca.trust_bundle();
    assert!(jwt_svid::verify(&token.token, FOR, &bundle).is_ok());
    bundle.jwt_authorities[0].expires_at = Some(Utc::now());
    assert!(jwt_svid::verify(&token.token, FOR, &bundle).is_err());
}

#[test]
fn an_svid_does_not_outlive_what_it_is_signed_with() {
    let short = Duration::seconds(40);
    let ca = server_with(RotationParams {
        intermediate_ttl: short,
        jwt_key_ttl: short,
        ..Default::default()
    });
    let mut entry = entry();
    entry.jwt_svid_ttl_seconds = 3600;
    entry.x509_svid_ttl_seconds = 3600;
    let token = jwt_svid::issue(&ca, &entry, vec![FOR.into()]).unwrap();
    let key = ca.current_jwt_key().unwrap().key;
    assert!(token.expires_at <= key.not_after);
    let claims = token.token.split('.').nth(1).unwrap();
    let claims: Value = serde_json::from_slice(&B64URL.decode(claims).unwrap()).unwrap();
    assert!(claims["exp"].as_i64().unwrap() <= key.not_after.timestamp());
    let svid = x509_svid::issue(&ca, &entry).unwrap();
    assert!(svid.expires_at <= ca.current_intermediate().unwrap().key.not_after);
    assert!(x509_svid::verify(&svid, &ca.trust_bundle()).is_ok());

    // Nothing is signed with a key that has ended.
    let ca = ServerCa::new(TrustDomain::new("example.org"), RotationParams::default());
    ca.bootstrap(Utc::now() - Duration::days(2)).unwrap();
    assert!(jwt_svid::issue(&ca, &entry, vec![FOR.into()]).is_err());
    assert!(x509_svid::issue(&ca, &entry).is_err());
}

// ── X.509-SVID ───────────────────────────────────────────────────────────────

#[test]
fn a_certificate_says_whose_it_is() {
    let ca = server();
    let svid = x509_svid::issue(&ca, &entry()).unwrap();
    let (rest, leaf) = X509Certificate::from_der(&svid.leaf_der).unwrap();
    assert!(rest.is_empty());
    let names = leaf.subject_alternative_name().unwrap().unwrap();
    assert_eq!(names.value.general_names, [GeneralName::URI(WHO)]);
    assert!(!leaf.is_ca());
    // The private key is the one of the certificate.
    let pair = KeyPair::try_from(svid.private_key_der.as_slice()).unwrap();
    assert_eq!(leaf.public_key().raw, pair.subject_public_key_info());
    assert_eq!(
        leaf.validity().not_after.timestamp(),
        svid.expires_at.timestamp()
    );
}

#[test]
fn a_chain_ends_at_an_authority_of_the_bundle() {
    let (one, two) = (server(), server());
    let svid = x509_svid::issue(&one, &entry()).unwrap();
    assert!(x509_svid::verify(&svid, &one.trust_bundle()).is_ok());
    assert!(x509_svid::verify(&svid, &two.trust_bundle()).is_err());

    // Another certificate on the way does not make it better, and without the
    // one between it does not get there.
    let mut other = svid.clone();
    let foreign = two.current_intermediate().unwrap().cert_der;
    other.intermediates_der.push(foreign.clone());
    assert!(x509_svid::verify(&other, &one.trust_bundle()).is_ok());
    assert!(x509_svid::verify(&other, &two.trust_bundle()).is_err());
    other.intermediates_der = vec![foreign];
    assert!(x509_svid::verify(&other, &one.trust_bundle()).is_err());

    // After the next intermediate has come, and as JSON.
    one.rotate_intermediate(Utc::now()).unwrap();
    let sent = bundle::to_json(&one.trust_bundle()).unwrap();
    let received = bundle::from_json(&TrustDomain::new("example.org"), &sent).unwrap();
    assert!(x509_svid::verify(&svid, &received).is_ok());
    let next = x509_svid::issue(&one, &entry()).unwrap();
    assert!(x509_svid::verify(&next, &received).is_ok());
}

#[test]
fn a_certificate_that_is_changed_is_refused() {
    let ca = server();
    let good = x509_svid::issue(&ca, &entry()).unwrap();
    let bundle = ca.trust_bundle();
    for i in 0..good.leaf_der.len() {
        let mut svid = good.clone();
        svid.leaf_der[i] ^= 1;
        assert!(x509_svid::verify(&svid, &bundle).is_err(), "byte {i}");
    }
    let mut longer = good.clone();
    longer.leaf_der.push(0);
    assert!(x509_svid::verify(&longer, &bundle).is_err());
    let mut renamed = good.clone();
    renamed.spiffe_id = SpiffeId::new("spiffe://example.org/another");
    assert!(x509_svid::verify(&renamed, &bundle).is_err());
    let mut elsewhere = bundle.clone();
    elsewhere.trust_domain = TrustDomain::new("example.com");
    assert!(x509_svid::verify(&good, &elsewhere).is_err());
}

/// A certificate with `params`, signed by the intermediate of `ca`.
fn signed_by(ca: &ServerCa, params: CertificateParams) -> (Vec<u8>, KeyPair) {
    let issuer = ca.current_intermediate().unwrap();
    let issuer_key = KeyPair::try_from(issuer.key.private_key_der.unwrap().as_slice()).unwrap();
    let issuer = Issuer::from_ca_cert_der(&issuer.cert_der.clone().into(), issuer_key).unwrap();
    let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let cert = params.signed_by(&key, &issuer).unwrap();
    (cert.der().to_vec(), key)
}

fn uri(text: &str) -> SanType {
    SanType::URI(text.try_into().unwrap())
}

/// The settings of a good leaf.
fn leaf() -> CertificateParams {
    let mut params = CertificateParams::default();
    params.subject_alt_names = vec![uri(WHO)];
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.not_before = (std::time::SystemTime::now() - std::time::Duration::from_secs(60)).into();
    params.not_after = (std::time::SystemTime::now() + std::time::Duration::from_secs(60)).into();
    params
}

fn svid_of(ca: &ServerCa, leaf_der: Vec<u8>) -> X509Svid {
    X509Svid {
        leaf_der,
        ..x509_svid::issue(ca, &entry()).unwrap()
    }
}

fn is_good(ca: &ServerCa, change: impl Fn(&mut CertificateParams)) -> bool {
    let mut params = leaf();
    change(&mut params);
    let svid = svid_of(ca, signed_by(ca, params).0);
    x509_svid::verify(&svid, &ca.trust_bundle()).is_ok()
}

#[test]
fn a_leaf_is_what_the_spiffe_document_says() {
    let ca = server();
    let hour = std::time::Duration::from_secs(3600);
    assert!(is_good(&ca, |_| {}));
    assert!(!is_good(&ca, |p| p.subject_alt_names.clear()));
    assert!(!is_good(&ca, |p| p
        .subject_alt_names
        .push(uri("spiffe://example.org/another"))));
    assert!(!is_good(&ca, |p| {
        p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    }));
    assert!(!is_good(&ca, |p| {
        p.key_usages.push(KeyUsagePurpose::KeyCertSign);
    }));
    assert!(!is_good(&ca, |p| p.key_usages.clear()));
    assert!(!is_good(&ca, |p| {
        p.not_after = (std::time::SystemTime::now() - std::time::Duration::from_secs(5)).into();
    }));
    assert!(!is_good(&ca, |p| {
        p.not_before = (std::time::SystemTime::now() + hour).into();
        p.not_after = (std::time::SystemTime::now() + 2 * hour).into();
    }));
    // Something critical that nobody here knows.
    assert!(!is_good(&ca, |p| {
        let mut unknown = CustomExtension::from_oid_content(&[1, 3, 6, 1, 4, 1, 1], vec![5, 0]);
        unknown.set_criticality(true);
        p.custom_extensions.push(unknown);
    }));
    // Beside its name one that cannot be read: a URI whose bytes are no text.
    let names = |second: &[u8]| {
        let mut names = Vec::new();
        for name in [WHO.as_bytes(), second] {
            names.extend([0x86, name.len() as u8]);
            names.extend(name);
        }
        let mut content = vec![0x30, names.len() as u8];
        content.append(&mut names);
        CustomExtension::from_oid_content(&[2, 5, 29, 17], content)
    };
    assert!(!is_good(&ca, |p| {
        p.subject_alt_names.clear();
        p.custom_extensions.push(names(&[0xff, 0xfe]));
    }));
}

/// The owner of a leaf is not an authority.
#[test]
fn a_leaf_signs_no_other_certificate() {
    let ca = server();
    let (first, first_key) = signed_by(&ca, leaf());
    let first_issuer = Issuer::new(leaf(), first_key);
    let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let second = leaf().signed_by(&key, &first_issuer).unwrap();
    let mut svid = svid_of(&ca, second.der().to_vec());
    svid.intermediates_der.insert(0, first);
    assert!(x509_svid::verify(&svid, &ca.trust_bundle()).is_err());

    // Nor is an authority of itself one of the bundle.
    let mut own = leaf();
    own.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    own.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    let own_key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let own_cert = own.self_signed(&own_key).unwrap();
    let own = Issuer::new(own, own_key);
    let second = leaf().signed_by(&key, &own).unwrap();
    let mut svid = svid_of(&ca, second.der().to_vec());
    svid.intermediates_der.insert(0, own_cert.der().to_vec());
    assert!(x509_svid::verify(&svid, &ca.trust_bundle()).is_err());
}

#[test]
fn the_certificates_of_a_bundle_have_their_key_beside_them() {
    let ca = server();
    let sent: Value = serde_json::to_value(bundle::marshal(&ca.trust_bundle())).unwrap();
    let keys = sent["keys"].as_array().unwrap();
    let jwk = keys.iter().find(|key| key["use"] == "x509-svid").unwrap();
    assert_eq!([&jwk["kty"], &jwk["crv"]], ["EC", "P-256"]);
    let root = ca.trust_bundle().x509_authorities[0].asn1_der.clone();
    let (_, root) = X509Certificate::from_der(&root).unwrap();
    let x = B64URL.decode(jwk["x"].as_str().unwrap()).unwrap();
    assert!(root.public_key().raw.windows(32).any(|part| part == x));
}
