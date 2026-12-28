// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The two ceremonies of WebAuthn Level 3, sections 7.1 and 7.2, and the
//! packed attestation statement, section 8.2.
//!
//! Every case takes a ceremony that is accepted and changes one thing.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use cave_auth::webauthn::WebAuthnError;
use cave_auth::webauthn::authentication::{
    AssertionOptions, AssertionResponse, AuthenticationManager,
};
use cave_auth::webauthn::authenticator_data;
use cave_auth::webauthn::cose::{self, CoseKey};
use cave_auth::webauthn::credential_store::{
    CredentialStore, InMemoryCredentialStore, StoredCredential,
};
use cave_auth::webauthn::registration::{
    AttestationResponse, AttestationTrust, RegistrationManager, RegistrationOptions,
    ResidentKeyRequirement, UserVerification,
};
use ciborium::value::Value;
use ed25519_dalek::{Signer as _, SigningKey};
use rcgen::{
    BasicConstraints, CertificateParams, CustomExtension, DnType, IsCa, Issuer, KeyPair,
    KeyUsagePurpose,
};
use serde_json::json;
use sha2::{Digest, Sha256};

const RP_ID: &str = "login.example.com";
const ORIGIN: &str = "https://login.example.com";
const CHALLENGE: &[u8] = b"a challenge of 28 characters";
const AAGUID: [u8; 16] = [0x42; 16];
const USER: &[u8] = b"user-1";

const UP: u8 = 0x01;
const UV: u8 = 0x04;
const BE: u8 = 0x08;
const BS: u8 = 0x10;
const AT: u8 = 0x40;
const ED: u8 = 0x80;

fn cbor(value: &Value) -> Vec<u8> {
    let mut octets = Vec::new();
    ciborium::into_writer(value, &mut octets).expect("CBOR");
    octets
}

fn text(text: &str) -> Value {
    Value::Text(text.into())
}

fn client_data(typ: &str) -> serde_json::Value {
    json!({
        "type": typ, "challenge": URL_SAFE_NO_PAD.encode(CHALLENGE), "origin": ORIGIN,
        "crossOrigin": false,
    })
}

/// One registration, before it is put together.
struct Registration {
    key: SigningKey,
    cose: Vec<u8>,
    credential_id: Vec<u8>,
    flags: u8,
    /// What follows the public key in the authenticator data.
    rest: Vec<u8>,
    client_data: serde_json::Value,
    rp_id: String,
    user_verification: UserVerification,
}

impl Registration {
    fn new() -> Self {
        let key = SigningKey::from_bytes(&rand::random());
        let cose = cose::encode(&CoseKey::EdDsa {
            x: key.verifying_key().to_bytes(),
        })
        .expect("CBOR");
        Self {
            key,
            cose,
            credential_id: b"credential-1".to_vec(),
            flags: UP | UV | AT,
            rest: Vec::new(),
            client_data: client_data("webauthn.create"),
            rp_id: RP_ID.into(),
            user_verification: UserVerification::Required,
        }
    }

    fn auth_data(&self) -> Vec<u8> {
        let mut data = authenticator_data::rp_id_hash(RP_ID).to_vec();
        data.push(self.flags);
        data.extend_from_slice(&[0; 4]);
        data.extend_from_slice(&AAGUID);
        data.extend_from_slice(&(self.credential_id.len() as u16).to_be_bytes());
        data.extend_from_slice(&self.credential_id);
        data.extend_from_slice(&self.cose);
        data.extend_from_slice(&self.rest);
        data
    }

    /// What an attestation signs.
    fn signed_data(&self) -> Vec<u8> {
        let hash = Sha256::digest(self.client_data.to_string());
        [self.auth_data(), hash.to_vec()].concat()
    }

    fn finish(
        &self,
        store: InMemoryCredentialStore,
        fmt: &str,
        statement: Value,
        anchors: &[Vec<u8>],
    ) -> Result<StoredCredential, WebAuthnError> {
        let object = Value::Map(vec![
            (text("fmt"), text(fmt)),
            (text("attStmt"), statement),
            (text("authData"), Value::Bytes(self.auth_data())),
        ]);
        RegistrationManager::new(store, RP_ID, ORIGIN).verify_with_trust(
            &RegistrationOptions {
                challenge: CHALLENGE.to_vec(),
                rp_id: self.rp_id.clone(),
                rp_name: "Example".into(),
                user_id: USER.to_vec(),
                user_name: "user".into(),
                user_display_name: "User".into(),
                user_verification: self.user_verification,
                exclude_credentials: vec![],
                resident_key: ResidentKeyRequirement::Preferred,
            },
            &AttestationResponse {
                client_data_json: self.client_data.to_string().into_bytes(),
                attestation_object: cbor(&object),
                transports: vec![],
            },
            &AttestationTrust { anchors },
        )
    }

    fn accepted(&self) -> bool {
        let store = InMemoryCredentialStore::new();
        self.finish(store, "none", Value::Map(vec![]), &[]).is_ok()
    }
}

fn accepted(change: impl FnOnce(&mut Registration)) -> bool {
    let mut registration = Registration::new();
    change(&mut registration);
    registration.accepted()
}

#[test]
fn a_registration_is_checked() {
    assert!(accepted(|_| {}));
    let changed = |name: &'static str, value: serde_json::Value| {
        accepted(move |registration| registration.client_data[name] = value)
    };
    assert!(!changed("type", json!("webauthn.get")));
    assert!(!changed(
        "challenge",
        json!(URL_SAFE_NO_PAD.encode(b"another"))
    ));
    let padded = format!("{}=", URL_SAFE_NO_PAD.encode(CHALLENGE));
    assert!(!changed("challenge", json!(padded)));
    assert!(!changed("origin", json!("https://example.com")));
    assert!(!changed("origin", json!("https://login.example.com:8443")));
    assert!(!changed("crossOrigin", json!(true)));
    assert!(!changed("topOrigin", json!("https://example.org")));

    assert!(!accepted(|registration| registration.flags = UV | AT));
    assert!(!accepted(|registration| registration.flags = UP | AT));
    assert!(accepted(|registration| {
        registration.flags = UP | AT;
        registration.user_verification = UserVerification::Preferred;
    }));
    assert!(!accepted(
        |registration| registration.rp_id = "example.com".into()
    ));
}

#[test]
fn a_credential_that_is_backed_up_can_be() {
    // Section 6.1.3: BS without BE is not a state a credential has.
    assert!(accepted(|registration| registration.flags |= BE));
    assert!(accepted(|registration| registration.flags |= BE | BS));
    assert!(!accepted(|registration| registration.flags |= BS));
}

#[test]
fn a_credential_id_has_up_to_1023_octets() {
    for (length, good) in [(0, false), (1, true), (1023, true), (1024, false)] {
        let accepted = accepted(|registration| registration.credential_id = vec![7; length]);
        assert_eq!(accepted, good, "{length}");
    }
}

#[test]
fn a_credential_id_is_registered_once() {
    // Section 7.1 step 27.
    let registration = Registration::new();
    let store = InMemoryCredentialStore::new();
    store
        .put(StoredCredential {
            credential_id: registration.credential_id.clone(),
            user_handle: b"user-2".to_vec(),
            public_key: CoseKey::EdDsa { x: [9; 32] },
            public_key_raw: vec![],
            sign_count: 0,
            aaguid: AAGUID,
            backup_eligible: false,
            backup_state: false,
            transports: vec![],
        })
        .expect("stored");
    assert!(
        registration
            .finish(store, "none", Value::Map(vec![]), &[])
            .is_err()
    );
}

#[test]
fn authenticator_data_ends_where_its_flags_say() {
    let extensions = cbor(&Value::Map(vec![(text("credProtect"), Value::from(2))]));
    let with = |flags: u8, rest: Vec<u8>| {
        accepted(move |registration| {
            registration.flags |= flags;
            registration.rest = rest;
        })
    };
    assert!(with(ED, extensions.clone()));
    assert!(!with(0, extensions.clone()));
    assert!(!with(ED, vec![]));
    assert!(!with(ED, [extensions, vec![0]].concat()));
    assert!(!with(ED, cbor(&text("no map"))));
}

#[test]
fn the_public_key_is_stored_as_it_was_sent() {
    // The same key with a length in more octets than it takes: the
    // extensions start behind it all the same.
    let mut registration = Registration::new();
    let position = registration
        .cose
        .windows(2)
        .position(|pair| pair == [0x58, 32])
        .expect("the header of x");
    registration
        .cose
        .splice(position..position + 2, [0x59, 0, 32]);
    registration.flags |= ED;
    registration.rest = cbor(&Value::Map(vec![(text("a"), Value::from(1))]));
    let credential = registration
        .finish(
            InMemoryCredentialStore::new(),
            "none",
            Value::Map(vec![]),
            &[],
        )
        .expect("registered");
    assert_eq!(credential.public_key_raw, registration.cose);
}

#[test]
fn a_public_key_that_cannot_verify_is_not_registered() {
    let mut small_order = [0u8; 32];
    small_order[0] = 1;
    for key in [
        CoseKey::EdDsa { x: small_order },
        CoseKey::Es256 {
            x: [1; 32],
            y: [1; 32],
        },
        CoseKey::Rs256 {
            n: vec![0xff; 128],
            e: vec![1, 0, 1],
        },
    ] {
        let cose = cose::encode(&key).expect("CBOR");
        assert!(!accepted(|registration| registration.cose = cose));
    }
}

// ── Attestation ──────────────────────────────────────────────────────────────

/// What an attestation certificate is made from.
struct Attestation {
    country: Option<&'static str>,
    organization: Option<&'static str>,
    unit: Option<&'static str>,
    name: Option<&'static str>,
    aaguid: Option<[u8; 16]>,
    aaguid_critical: bool,
    is_ca: IsCa,
    not_after: i32,
}

impl Default for Attestation {
    fn default() -> Self {
        Self {
            country: Some("DE"),
            organization: Some("Example"),
            unit: Some("Authenticator Attestation"),
            name: Some("Example Authenticator"),
            aaguid: Some(AAGUID),
            aaguid_critical: false,
            is_ca: IsCa::ExplicitNoCa,
            not_after: 2100,
        }
    }
}

fn authority() -> (rcgen::Certificate, KeyPair) {
    let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).expect("a key");
    let mut params = CertificateParams::default();
    params
        .distinguished_name
        .push(DnType::CommonName, "Example Root");
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    let certificate = params.self_signed(&key).expect("a certificate");
    (certificate, key)
}

impl Attestation {
    fn issue(&self, issuer: &rcgen::Certificate, issuer_key: &KeyPair) -> (Vec<u8>, KeyPair) {
        let issuer = Issuer::from_ca_cert_der(issuer.der(), issuer_key).expect("an authority");
        let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).expect("a key");
        let mut params = CertificateParams::default();
        params.distinguished_name = rcgen::DistinguishedName::new();
        for (kind, value) in [
            (DnType::CountryName, self.country),
            (DnType::OrganizationName, self.organization),
            (DnType::OrganizationalUnitName, self.unit),
            (DnType::CommonName, self.name),
        ] {
            if let Some(value) = value {
                params.distinguished_name.push(kind, value);
            }
        }
        params.is_ca = self.is_ca.clone();
        params.not_after = rcgen::date_time_ymd(self.not_after, 1, 1);
        if let Some(aaguid) = self.aaguid {
            // An OCTET STRING of 16 octets.
            let value = [&[0x04, 0x10][..], &aaguid].concat();
            let mut extension =
                CustomExtension::from_oid_content(&[1, 3, 6, 1, 4, 1, 45724, 1, 1, 4], value);
            extension.set_criticality(self.aaguid_critical);
            params.custom_extensions.push(extension);
        }
        let certificate = params.signed_by(&key, &issuer).expect("a certificate");
        (certificate.der().to_vec(), key)
    }
}

/// A signature of `data` with ES256, in DER.
fn es256(key: &KeyPair, data: &[u8]) -> Vec<u8> {
    use p256::ecdsa::signature::Signer as _;
    use p256::pkcs8::DecodePrivateKey as _;
    let key = p256::ecdsa::SigningKey::from_pkcs8_der(&key.serialize_der()).expect("the key");
    let signature: p256::ecdsa::Signature = key.sign(data);
    signature.to_der().as_bytes().to_vec()
}

fn packed(alg: i64, signature: Vec<u8>, chain: Vec<Vec<u8>>) -> Value {
    Value::Map(vec![
        (text("alg"), Value::from(alg)),
        (text("sig"), Value::Bytes(signature)),
        (
            text("x5c"),
            Value::Array(chain.into_iter().map(Value::Bytes).collect()),
        ),
    ])
}

/// Whether a registration with a packed attestation of `attestation` is
/// accepted.
fn attested(attestation: &Attestation) -> bool {
    let (root, root_key) = authority();
    let (certificate, key) = attestation.issue(&root, &root_key);
    let registration = Registration::new();
    let statement = packed(
        -7,
        es256(&key, &registration.signed_data()),
        vec![certificate],
    );
    registration
        .finish(
            InMemoryCredentialStore::new(),
            "packed",
            statement,
            &[root.der().to_vec()],
        )
        .is_ok()
}

#[test]
fn a_packed_attestation_is_signed_with_the_key_of_its_certificate() {
    let (root, root_key) = authority();
    let (certificate, key) = Attestation::default().issue(&root, &root_key);
    let anchors = [root.der().to_vec()];
    let registration = Registration::new();
    let data = registration.signed_data();
    let finish = |statement: Value, anchors: &[Vec<u8>]| {
        registration
            .finish(InMemoryCredentialStore::new(), "packed", statement, anchors)
            .is_ok()
    };
    let good = es256(&key, &data);
    let chain = vec![certificate.clone()];
    assert!(finish(packed(-7, good.clone(), chain.clone()), &anchors));

    // Another key, other data, another algorithm, no signature.
    let other = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).expect("a key");
    assert!(!finish(
        packed(-7, es256(&other, &data), chain.clone()),
        &anchors
    ));
    assert!(!finish(
        packed(-7, es256(&key, b"other"), chain.clone()),
        &anchors
    ));
    assert!(!finish(packed(-257, good.clone(), chain.clone()), &anchors));
    assert!(!finish(packed(-7, vec![], chain.clone()), &anchors));
    // The credential key in place of the one of the certificate.
    let own = registration.key.sign(&data).to_bytes().to_vec();
    assert!(!finish(packed(-8, own, chain.clone()), &anchors));
    // Something else than a certificate; octets behind it; an empty list.
    assert!(!finish(
        packed(-7, good.clone(), vec![vec![0x30, 0]]),
        &anchors
    ));
    let longer = [certificate, vec![0]].concat();
    assert!(!finish(packed(-7, good.clone(), vec![longer]), &anchors));
    assert!(!finish(packed(-7, good.clone(), vec![]), &anchors));

    // The chain does not end at a trust anchor.
    let (another_root, _) = authority();
    let another_root = another_root.der().to_vec();
    assert!(!finish(
        packed(-7, good.clone(), chain.clone()),
        &[another_root]
    ));
    assert!(!finish(packed(-7, good, chain), &[]));
}

#[test]
fn an_attestation_certificate_has_the_fields_of_section_8_2_1() {
    assert!(attested(&Attestation::default()));
    let without = |change: fn(&mut Attestation)| {
        let mut attestation = Attestation::default();
        change(&mut attestation);
        attested(&attestation)
    };
    assert!(!without(|it| it.country = None));
    assert!(!without(|it| it.country = Some("Germany")));
    assert!(!without(|it| it.organization = None));
    assert!(!without(|it| it.unit = None));
    assert!(!without(|it| it.unit = Some("Something Else")));
    assert!(!without(|it| it.name = None));
    assert!(!without(|it| {
        it.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    }));
    assert!(!without(|it| it.not_after = 2001));
    // The AAGUID extension is optional; if it is there, it is the AAGUID of
    // the authenticator data and not critical.
    assert!(without(|it| it.aaguid = None));
    assert!(!without(|it| it.aaguid = Some([0x43; 16])));
    assert!(!without(|it| it.aaguid_critical = true));
}

#[test]
fn a_chain_is_followed_to_the_anchor() {
    let root_key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).expect("a key");
    let intermediate_key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).expect("a key");
    let build = |root_length: u8, is_ca: IsCa, usages: Vec<KeyUsagePurpose>| {
        let mut params = CertificateParams::default();
        params.distinguished_name.push(DnType::CommonName, "Root");
        params.is_ca = IsCa::Ca(BasicConstraints::Constrained(root_length));
        let root = params.self_signed(&root_key).expect("a certificate");
        let root_issuer = Issuer::new(params, &root_key);
        let mut params = CertificateParams::default();
        params
            .distinguished_name
            .push(DnType::CommonName, "Intermediate");
        params.is_ca = is_ca;
        params.key_usages = usages;
        let intermediate = params
            .signed_by(&intermediate_key, &root_issuer)
            .expect("a certificate");
        let (leaf, key) = Attestation::default().issue(&intermediate, &intermediate_key);
        let registration = Registration::new();
        let signature = es256(&key, &registration.signed_data());
        let finish = |chain: Vec<Vec<u8>>| {
            registration
                .finish(
                    InMemoryCredentialStore::new(),
                    "packed",
                    packed(-7, signature.clone(), chain),
                    &[root.der().to_vec()],
                )
                .is_ok()
        };
        let intermediate = intermediate.der().to_vec();
        [
            finish(vec![leaf.clone(), intermediate.clone()]),
            finish(vec![leaf.clone(), intermediate, root.der().to_vec()]),
            finish(vec![leaf]),
        ]
    };
    let ca = || IsCa::Ca(BasicConstraints::Constrained(0));
    let sign = || vec![KeyUsagePurpose::KeyCertSign];
    assert_eq!(build(1, ca(), sign()), [true, true, false]);
    // The intermediate certificate may not issue certificates.
    assert_eq!(build(1, IsCa::ExplicitNoCa, sign()), [false; 3]);
    assert_eq!(build(1, IsCa::NoCa, vec![]), [false; 3]);
    let other_usage = vec![KeyUsagePurpose::DigitalSignature];
    assert_eq!(build(1, ca(), other_usage), [false; 3]);
    // The path is longer than the root allows.
    assert_eq!(build(0, ca(), sign()), [false; 3]);
}

/// Whether a packed attestation is accepted whose certificate a root has
/// issued that `change` made different, after `altered` had the certificate.
fn attested_by(
    change: impl FnOnce(&mut CertificateParams),
    altered: impl FnOnce(Vec<u8>, &KeyPair) -> Vec<u8>,
) -> bool {
    let root_key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).expect("a key");
    let mut params = CertificateParams::default();
    params.distinguished_name.push(DnType::CommonName, "Root");
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    change(&mut params);
    let root = params.self_signed(&root_key).expect("a certificate");
    let (certificate, key) = Attestation::default().issue(&root, &root_key);
    let registration = Registration::new();
    let signature = es256(&key, &registration.signed_data());
    let certificate = altered(certificate, &root_key);
    registration
        .finish(
            InMemoryCredentialStore::new(),
            "packed",
            packed(-7, signature, vec![certificate]),
            &[root.der().to_vec()],
        )
        .is_ok()
}

#[test]
fn an_anchor_is_in_its_validity_period() {
    let same = |certificate, _: &KeyPair| certificate;
    assert!(attested_by(|_| {}, same));
    assert!(!attested_by(
        |root| root.not_after = rcgen::date_time_ymd(2001, 1, 1),
        same
    ));
    assert!(!attested_by(
        |root| root.not_before = rcgen::date_time_ymd(2100, 1, 1),
        same
    ));
}

#[test]
fn name_constraints_are_not_supported() {
    // RFC 5280 section 4.2.1.10 has them critical; one that is not is not
    // evaluated either, and refused.
    let value = [
        &[0x30, 0x0f, 0xa0, 0x0d, 0x30, 0x0b, 0x82, 0x09][..],
        b"localhost",
    ]
    .concat();
    for critical in [false, true] {
        let constrained = |root: &mut CertificateParams| {
            let mut extension = CustomExtension::from_oid_content(&[2, 5, 29, 30], value.clone());
            extension.set_criticality(critical);
            root.custom_extensions.push(extension);
        };
        assert!(!attested_by(constrained, |certificate, _| certificate));
    }
}

/// `content` as a DER element with this tag.
fn der(tag: u8, content: &[u8]) -> Vec<u8> {
    let length = u16::try_from(content.len()).expect("a short element");
    let [high, low] = length.to_be_bytes();
    [&[tag, 0x82, high, low][..], content].concat()
}

#[test]
fn a_certificate_names_one_signature_algorithm() {
    // RFC 5280 section 4.1.1.2. The signature is right in both cases.
    let signed_again = |inner: u8| {
        move |certificate: Vec<u8>, root_key: &KeyPair| {
            const SHA256: [u8; 10] = [0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
            let find = |octets: &[u8]| octets.windows(10).position(|part| part == SHA256);
            // The first element of the certificate is what is signed.
            let length = usize::from(u16::from_be_bytes([certificate[6], certificate[7]]));
            assert_eq!((certificate[1], certificate[5]), (0x82, 0x82));
            let mut content = certificate[4..8 + length].to_vec();
            let position = find(&content).expect("the algorithm");
            content[position + 9] = inner;
            let algorithm = [&[0x30, 0x0a][..], &SHA256].concat();
            let signature = [vec![0], es256(root_key, &content)].concat();
            der(0x30, &[content, algorithm, der(0x03, &signature)].concat())
        }
    };
    // DER has one form of a length, which `der` has for 256 octets or more.
    let short = |octets: Vec<u8>| octets;
    assert!(attested_by(|_| {}, |c, key| short(signed_again(2)(c, key))));
    assert!(!attested_by(
        |_| {},
        |c, key| short(signed_again(3)(c, key))
    ));
}

#[test]
fn self_attestation_is_signed_with_the_credential_key() {
    let registration = Registration::new();
    let statement = |signature: Vec<u8>| {
        Value::Map(vec![
            (text("alg"), Value::from(-8)),
            (text("sig"), Value::Bytes(signature)),
        ])
    };
    let finish = |signature: Vec<u8>| {
        let store = InMemoryCredentialStore::new();
        registration
            .finish(store, "packed", statement(signature), &[])
            .is_ok()
    };
    let good = registration.key.sign(&registration.signed_data());
    assert!(finish(good.to_bytes().to_vec()));
    assert!(!finish(vec![0; 64]));
}

#[test]
fn statements_that_are_not_verified_are_refused() {
    let (root, root_key) = authority();
    let (certificate, key) = Attestation::default().issue(&root, &root_key);
    let anchors = [root.der().to_vec()];
    let registration = Registration::new();
    let signature = es256(&key, &registration.signed_data());
    let mut fields = vec![
        (text("alg"), Value::from(-7)),
        (text("sig"), Value::Bytes(signature)),
        (text("x5c"), Value::Array(vec![Value::Bytes(certificate)])),
    ];
    let finish = |fmt: &str, fields: &[(Value, Value)]| {
        let store = InMemoryCredentialStore::new();
        registration
            .finish(store, fmt, Value::Map(fields.to_vec()), &anchors)
            .is_ok()
    };
    assert!(!finish("android-key", &fields));
    let cert_info = [&[0xff, 0x54, 0x43, 0x47, 0x80, 0x17][..], &[0; 40]].concat();
    fields.push((text("ver"), text("2.0")));
    fields.push((text("certInfo"), Value::Bytes(cert_info)));
    fields.push((text("pubArea"), Value::Bytes(vec![0; 40])));
    assert!(!finish("tpm", &fields));
}

// ── Assertion ────────────────────────────────────────────────────────────────

struct Assertion {
    flags: u8,
    count: u32,
    client_data: serde_json::Value,
    user_handle: Option<Vec<u8>>,
    rp_id: String,
}

impl Default for Assertion {
    fn default() -> Self {
        Self {
            flags: UP | UV,
            count: 6,
            client_data: client_data("webauthn.get"),
            user_handle: Some(USER.to_vec()),
            rp_id: RP_ID.into(),
        }
    }
}

/// A manager with one credential, whose counter is 5.
fn manager(backup_eligible: bool) -> (AuthenticationManager<InMemoryCredentialStore>, SigningKey) {
    let key = SigningKey::from_bytes(&rand::random());
    let store = InMemoryCredentialStore::new();
    store
        .put(StoredCredential {
            credential_id: b"credential-1".to_vec(),
            user_handle: USER.to_vec(),
            public_key: CoseKey::EdDsa {
                x: key.verifying_key().to_bytes(),
            },
            public_key_raw: vec![],
            sign_count: 5,
            aaguid: AAGUID,
            backup_eligible,
            backup_state: false,
            transports: vec![],
        })
        .expect("stored");
    (AuthenticationManager::new(store, RP_ID, ORIGIN), key)
}

impl Assertion {
    fn verify(
        &self,
        (manager, key): &(AuthenticationManager<InMemoryCredentialStore>, SigningKey),
    ) -> bool {
        let mut data = authenticator_data::rp_id_hash(RP_ID).to_vec();
        data.push(self.flags);
        data.extend_from_slice(&self.count.to_be_bytes());
        let client_data = self.client_data.to_string().into_bytes();
        let signed = [data.clone(), Sha256::digest(&client_data).to_vec()].concat();
        manager
            .verify(
                &AssertionOptions {
                    challenge: CHALLENGE.to_vec(),
                    rp_id: self.rp_id.clone(),
                    user_verification: UserVerification::Required,
                    allow_credentials: vec![],
                },
                &AssertionResponse {
                    credential_id: b"credential-1".to_vec(),
                    client_data_json: client_data,
                    authenticator_data: data,
                    signature: key.sign(&signed).to_bytes().to_vec(),
                    user_handle: self.user_handle.clone(),
                },
            )
            .is_ok()
    }
}

fn asserted(change: impl FnOnce(&mut Assertion)) -> bool {
    let mut assertion = Assertion::default();
    change(&mut assertion);
    assertion.verify(&manager(false))
}

#[test]
fn an_assertion_is_checked() {
    assert!(asserted(|_| {}));
    assert!(!asserted(|it| it.flags = UV));
    assert!(!asserted(|it| it.flags = UP));
    assert!(!asserted(
        |it| it.client_data["type"] = json!("webauthn.create")
    ));
    assert!(!asserted(
        |it| it.client_data["topOrigin"] = json!("https://example.org")
    ));
    assert!(!asserted(|it| it.rp_id = "example.com".into()));
}

#[test]
fn the_user_handle_is_the_one_of_the_credential() {
    // Section 7.2 step 6.
    assert!(asserted(|it| it.user_handle = None));
    assert!(!asserted(|it| it.user_handle = Some(b"user-2".to_vec())));
}

#[test]
fn a_credential_stays_eligible_for_backup_or_not() {
    // Section 7.2 step 19.
    let verify = |eligible: bool, flags: u8| {
        let assertion = Assertion {
            flags: UP | UV | flags,
            ..Assertion::default()
        };
        assertion.verify(&manager(eligible))
    };
    assert!(verify(false, 0));
    assert!(verify(true, BE));
    assert!(verify(true, BE | BS));
    assert!(!verify(false, BE));
    assert!(!verify(true, 0));
    assert!(!verify(false, BS));
}

#[test]
fn the_backup_state_is_kept_with_the_credential() {
    // Section 7.2: the credential record has the state last seen.
    let manager = manager(true);
    let seen = |count: u32, flags: u8| {
        let assertion = Assertion {
            flags: UP | UV | flags,
            count,
            ..Assertion::default()
        };
        assert!(assertion.verify(&manager));
        let stored = manager.0.store.get(b"credential-1").expect("the store");
        stored.expect("the credential").backup_state
    };
    assert!(seen(6, BE | BS));
    assert!(seen(7, BE | BS));
    assert!(!seen(8, BE));
}

#[test]
fn the_counter_goes_up_with_every_assertion() {
    let manager = manager(false);
    let at = |count: u32| {
        let assertion = Assertion {
            count,
            ..Assertion::default()
        };
        assertion.verify(&manager)
    };
    assert!(at(6));
    assert!(!at(6));
    assert!(!at(5));
    assert!(!at(0));
    assert!(at(7));
}

#[test]
fn an_assertion_that_is_refused_leaves_the_counter() {
    let manager = manager(false);
    let refused = Assertion {
        flags: UP | UV | BE,
        count: 100,
        ..Assertion::default()
    };
    assert!(!refused.verify(&manager));
    assert!(Assertion::default().verify(&manager));
}

#[test]
fn the_store_takes_a_higher_counter_only() {
    let (manager, _) = manager(false);
    let set = |count| manager.store.update_sign_count(b"credential-1", count);
    assert!(set(5).is_err());
    assert!(set(6).is_ok());
    assert!(set(6).is_err());
}
