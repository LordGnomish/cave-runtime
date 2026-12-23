// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The checks of RFC 9449, section 4.3.

use cave_auth::dpop::verify::{VerifyConfig, expected_ath};
use cave_auth::dpop::{DpopProof, DpopVerifyError, ReplayGuard, jkt_thumbprint, verify_proof};
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::Generate as _;
use serde_json::{Value, json};

use crate::b64;

const NOW: i64 = 1_800_000_000;
const URI: &str = "https://api.example.com/things";
const TOKEN: &str = "the-access-token";

fn jwk(key: &SigningKey) -> Value {
    let point = key.verifying_key().to_sec1_point(false);
    json!({
        "kty": "EC", "crv": "P-256",
        "x": b64(point.x().expect("x")), "y": b64(point.y().expect("y")),
    })
}

fn payload() -> Value {
    json!({"jti": "id-1", "htm": "GET", "htu": URI, "iat": NOW})
}

fn signed_with(key: &SigningKey, header: &Value, payload: &Value) -> String {
    let input = format!("{}.{}", b64(header.to_string()), b64(payload.to_string()));
    let signature: Signature = key.sign(input.as_bytes());
    format!("{input}.{}", b64(signature.to_bytes()))
}

fn header(key: &SigningKey) -> Value {
    json!({"typ": "dpop+jwt", "alg": "ES256", "jwk": jwk(key)})
}

fn config<'a>() -> VerifyConfig<'a> {
    VerifyConfig {
        http_method: "GET",
        http_uri: URI,
        now_seconds: NOW,
        clock_skew_seconds: 60,
        bound_access_token: None,
        expected_jkt: None,
    }
}

fn check(proof: &str, config: &VerifyConfig<'_>) -> Result<(), String> {
    let proof = DpopProof::parse(proof).map_err(|e| e.to_string())?;
    verify_proof(&proof, config, &ReplayGuard::new(60)).map_err(|e| format!("{e:?}"))
}

#[test]
fn a_proof_is_signed_with_the_key_in_its_header() {
    let (key, other) = (SigningKey::generate(), SigningKey::generate());
    let good = signed_with(&key, &header(&key), &payload());
    assert_eq!(check(&good, &config()), Ok(()));

    let bad = "BadSignature";
    let foreign = signed_with(&other, &header(&key), &payload());
    assert_eq!(check(&foreign, &config()), Err(bad.into()));
    let (input, _) = good.rsplit_once('.').expect("three parts");
    for signature in [vec![0; 64], vec![], vec![1; 63]] {
        let proof = format!("{input}.{}", b64(signature));
        assert_eq!(check(&proof, &config()), Err(bad.into()));
    }
    let mut parts: Vec<_> = good.split('.').map(str::to_owned).collect();
    parts[1] = b64(json!({"jti": "id-2", "htm": "GET", "htu": URI, "iat": NOW}).to_string());
    assert_eq!(check(&parts.join("."), &config()), Err(bad.into()));
}

#[test]
fn an_rsa_proof_is_verified_too() {
    use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
    use rsa::pkcs1::EncodeRsaPrivateKey as _;
    use rsa::traits::PublicKeyParts as _;

    let key = rsa::PrivateKey::new(&mut getrandom::SysRng, 2048).expect("an RSA key");
    let mut header = Header::new(Algorithm::RS256);
    header.typ = Some("dpop+jwt".into());
    let jwk = json!({"kty": "RSA", "n": b64(key.n_bytes()), "e": b64(key.e_bytes())});
    header.jwk = Some(serde_json::from_value(jwk).expect("a JWK"));
    let der = key.to_pkcs1_der().expect("PKCS#1");
    let good = encode(
        &header,
        &payload(),
        &EncodingKey::from_rsa_der(der.as_bytes()),
    )
    .expect("a proof");
    assert_eq!(check(&good, &config()), Ok(()));
    let (input, _) = good.rsplit_once('.').expect("three parts");
    let zeros = format!("{input}.{}", b64([0; 256]));
    assert_eq!(check(&zeros, &config()), Err("BadSignature".into()));
}

#[test]
fn the_header_has_one_public_key_of_the_type_of_alg() {
    let key = SigningKey::generate();
    let refused = |change: fn(&mut Value)| {
        let mut header = header(&key);
        change(&mut header);
        check(&signed_with(&key, &header, &payload()), &config()).is_err()
    };
    assert!(refused(|header| header["jwk"]["d"] = json!("AQAB")));
    assert!(refused(|header| header["jwk"]["crv"] = json!("P-384")));
    assert!(refused(|header| header["alg"] = json!("RS256")));
    assert!(refused(|header| header["alg"] = json!("none")));
    assert!(refused(|header| header["crit"] = json!(["b64"])));
    assert!(refused(|header| header["jwk"]["x"] = json!(b64([1; 32]))));
    assert!(refused(|header| {
        let x = header["jwk"]["x"].as_str().expect("x").to_owned();
        header["jwk"]["x"] = json!(format!("{x}="));
    }));
    assert!(!refused(|_| {}));
}

#[test]
fn the_uri_is_compared_after_normalization() {
    // RFC 9449 section 4.3: RFC 3986 sections 6.2.2 and 6.2.3.
    let key = SigningKey::generate();
    let verdict = |htu: &str| {
        let mut payload = payload();
        payload["htu"] = json!(htu);
        check(&signed_with(&key, &header(&key), &payload), &config()).is_ok()
    };
    assert!(verdict("HTTPS://API.example.com/things"));
    assert!(verdict("https://api.example.com:443/things"));
    assert!(verdict("https://api.example.com/things?page=2#top"));
    assert!(!verdict("http://api.example.com/things"));
    assert!(!verdict("https://api.example.com:8443/things"));
    assert!(!verdict("https://api.example.com/Things"));
    assert!(!verdict("https://api.example.com/things/more"));
    assert!(!verdict("/things"));
    assert!(!verdict(""));
}

#[test]
fn a_proof_is_good_for_one_request_while_its_time_is_accepted() {
    // The time of the proof is ahead by the whole tolerance, so it is
    // accepted for twice as long.
    let key = SigningKey::generate();
    let mut payload = payload();
    payload["iat"] = json!(NOW + 60);
    let proof = signed_with(&key, &header(&key), &payload);
    let proof = DpopProof::parse(&proof).expect("a proof");
    let guard = ReplayGuard::new(60);
    let at = |now_seconds| VerifyConfig {
        now_seconds,
        ..config()
    };
    assert_eq!(verify_proof(&proof, &at(NOW), &guard), Ok(()));
    for later in [1, 60, 61, 119, 120] {
        assert!(
            matches!(
                verify_proof(&proof, &at(NOW + later), &guard),
                Err(DpopVerifyError::ReplayedJti(_))
            ),
            "{later}"
        );
    }
    assert!(matches!(
        verify_proof(&proof, &at(NOW + 121), &guard),
        Err(DpopVerifyError::IatOutOfWindow { .. })
    ));
}

#[test]
fn times_at_the_end_of_the_range_are_out_of_the_window() {
    let key = SigningKey::generate();
    for iat in [i64::MIN, i64::MAX, 0] {
        let mut payload = payload();
        payload["iat"] = json!(iat);
        let proof = signed_with(&key, &header(&key), &payload);
        assert!(check(&proof, &config()).is_err(), "{iat}");
    }
}

#[test]
fn an_access_token_comes_with_the_key_it_is_bound_to() {
    let key = SigningKey::generate();
    let mut payload = payload();
    payload["ath"] = json!(expected_ath(TOKEN));
    let proof = signed_with(&key, &header(&key), &payload);
    let thumbprint = jkt_thumbprint(&DpopProof::parse(&proof).expect("a proof").header.jwk);
    let with = |expected_jkt| VerifyConfig {
        bound_access_token: Some(TOKEN),
        expected_jkt,
        ..config()
    };
    assert_eq!(check(&proof, &with(Some(&thumbprint))), Ok(()));
    let another = b64([7; 32]);
    assert_eq!(
        check(&proof, &with(Some(&another))),
        Err("JktMismatch".into())
    );
    // Without `cnf.jkt` the token is not bound to any key.
    assert_eq!(check(&proof, &with(None)), Err("MissingJkt".into()));
}

#[test]
fn a_refused_proof_does_not_use_up_its_id() {
    let key = SigningKey::generate();
    let good = signed_with(&key, &header(&key), &payload());
    let (input, _) = good.rsplit_once('.').expect("three parts");
    let unsigned = DpopProof::parse(&format!("{input}.{}", b64([0; 64]))).expect("a proof");
    let good = DpopProof::parse(&good).expect("a proof");
    let guard = ReplayGuard::new(60);
    assert!(verify_proof(&unsigned, &config(), &guard).is_err());
    assert_eq!(verify_proof(&good, &config(), &guard), Ok(()));
}
