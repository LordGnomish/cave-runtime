// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The PEM forms of the ECDSA keys of `saml::signing_ecdsa`: the
//! `SubjectPublicKeyInfo` of `EcdsaVerifyingKey` and the `PrivateKeyInfo`
//! of `EcdsaSigningKey`, for the keys of RFC 6979 Appendix A.2 on P-256,
//! P-384 and P-521.

use cave_auth::saml::SamlError;
use cave_auth::saml::signing_ecdsa::{EcdsaCurve, EcdsaSigningKey, EcdsaVerifyingKey};

use crate::encode::{
    BIT_STRING, CONTEXT_0, CONTEXT_0_PRIMITIVE, CONTEXT_1_PRIMITIVE, EC_PUBLIC_KEY, INTEGER, NULL,
    OBJECT_IDENTIFIER, OCTET_STRING, PRIVATE, PUBLIC, SEQUENCE, SET, algorithm, attributes_field,
    changed, compressed, der, ec_private_key, integer, minus, named_curve, outer_public_key_field,
    parameters_field, pem, pem_with_width, plus_one, private_der, private_key_info, public_der,
    public_key_field, spki, uncompressed,
};
use crate::vectors::{CURVES, Curve};
use crate::{ACCEPTED, Case, assert_cases, bytes, verdict};

/// `rsaEncryption` (RFC 8017 Appendix C).
const RSA: &str = "2a864886f70d010101";

/// The name a curve has in the messages of the crate.
fn name(curve: &Curve) -> &'static str {
    match curve.curve {
        EcdsaCurve::P256 => "p256",
        EcdsaCurve::P384 => "p384",
        EcdsaCurve::P521 => "p521",
    }
}

/// The object identifier of a curve as text (RFC 5480 section 2.1.1.1).
fn curve_oid(curve: &Curve) -> &'static str {
    match curve.curve {
        EcdsaCurve::P256 => "1.2.840.10045.3.1.7",
        EcdsaCurve::P384 => "1.3.132.0.34",
        EcdsaCurve::P521 => "1.3.132.0.35",
    }
}

/// The verdict of a public key that is refused for `reason`.
fn public_refused(curve: &Curve, reason: &str) -> String {
    let message = format!("{} spki parse: {reason}", name(curve));
    format!("{:?}", SamlError::InvalidSignature(message))
}

/// The verdict of a private key that is refused for `reason`.
fn private_refused(curve: &Curve, reason: &str) -> String {
    let message = format!("{} from_pkcs8_pem: {reason}", name(curve));
    format!("{:?}", SamlError::InvalidSignature(message))
}

fn read_public(curve: &Curve, text: &str) -> String {
    verdict(EcdsaVerifyingKey::from_public_key_pem(text, curve.curve))
}

fn read_private(curve: &Curve, text: &str) -> String {
    verdict(EcdsaSigningKey::from_pkcs8_pem(text, curve.curve))
}

/// The curve after this one, the first one after the last.
fn next(curve: &Curve) -> &'static Curve {
    let at = CURVES
        .iter()
        .position(|other| other.curve == curve.curve)
        .expect("one of the curves");
    CURVES[(at + 1) % CURVES.len()]
}

/// The key of the RFC as a point in the uncompressed form.
fn point(curve: &Curve) -> Vec<u8> {
    uncompressed(&bytes(curve.x), &bytes(curve.y))
}

/// `SpecifiedECDomain` (SEC 1 section C.2) in the place of the name of the
/// curve: version, field, coefficients, generator, order. The generator is
/// the key of the RFC here; the structure is refused for being one.
fn explicit_parameters(curve: &Curve) -> Vec<u8> {
    let length = curve.curve.scalar_len();
    let prime = bytes(curve.prime);
    let three = [vec![0; length - 1], vec![3]].concat();
    let one = plus_one(&vec![0; length]);
    let field = [
        der(OBJECT_IDENTIFIER, &bytes("2a8648ce3d0101")),
        integer(&prime),
    ]
    .concat();
    let coefficients = [
        der(OCTET_STRING, &minus(&prime, &three)),
        der(OCTET_STRING, &one),
    ]
    .concat();
    let generator = compressed(&bytes(curve.x), &bytes(curve.y));
    let fields = [
        integer(&[1]),
        der(SEQUENCE, &field),
        der(SEQUENCE, &coefficients),
        der(OCTET_STRING, &generator),
        integer(&bytes(curve.order)),
    ]
    .concat();
    der(SEQUENCE, &fields)
}

#[test]
fn a_public_key_is_written_as_it_was_read() {
    for curve in CURVES {
        let text = pem(PUBLIC, &public_der(curve));
        let key = EcdsaVerifyingKey::from_public_key_pem(&text, curve.curve).expect("a key");
        assert_eq!(key.curve(), curve.curve);
        assert_eq!(key.to_public_key_pem().expect("a PEM text"), text);
    }
}

#[test]
fn a_private_key_is_written_as_it_was_read() {
    // Version 0, the public key inside, no parameters in the ECPrivateKey.
    for curve in CURVES {
        let text = pem(PRIVATE, &private_der(curve));
        let key = EcdsaSigningKey::from_pkcs8_pem(&text, curve.curve).expect("a key");
        assert_eq!(key.curve(), curve.curve);
        assert_eq!(key.to_pkcs8_pem().expect("a PEM text"), text);
    }
}

#[test]
fn other_texts_of_the_same_public_key_are_read_too() {
    for curve in CURVES {
        let written = pem(PUBLIC, &public_der(curve));
        let in_compressed_form = spki(
            &named_curve(curve.oid),
            &compressed(&bytes(curve.x), &bytes(curve.y)),
        );
        for (tried, text) in [
            ("compressed form", pem(PUBLIC, &in_compressed_form)),
            ("lines ended by CR LF", written.replace('\n', "\r\n")),
            ("no line ending at the end", written.trim_end().to_string()),
            (
                "text in front",
                format!("Public-Key of the example\n{written}"),
            ),
            ("an empty line in front", format!("\n{written}")),
        ] {
            let key = EcdsaVerifyingKey::from_public_key_pem(&text, curve.curve);
            assert_eq!(verdict(key.as_ref()), ACCEPTED, "{tried}");
            let key = key.unwrap_or_else(|_| unreachable!("accepted"));
            assert_eq!(
                key.to_public_key_pem().expect("a PEM text"),
                written,
                "{tried}"
            );
        }
    }
}

#[test]
fn another_text_around_a_public_key_is_refused() {
    let mut cases = Vec::new();
    for curve in CURVES {
        let public = public_der(curve);
        let written = pem(PUBLIC, &public);
        let first_line = "-----BEGIN PUBLIC KEY-----\n";
        let body = &written[first_line.len()..];
        for (tried, text, reason) in [
            (
                "nothing",
                String::new(),
                "ASN.1 error: PEM error: PEM preamble contains invalid data (NUL byte)",
            ),
            (
                "text behind",
                format!("{written}behind\n"),
                "ASN.1 error: PEM error: PEM error in pre-encapsulation boundary",
            ),
            (
                "an empty line behind",
                format!("{written}\n"),
                "ASN.1 error: PEM error: PEM error in pre-encapsulation boundary",
            ),
            (
                "no first line",
                body.to_string(),
                "ASN.1 error: PEM error: PEM preamble contains invalid data (NUL byte)",
            ),
            (
                "no last line",
                written[..written.len() - 25].to_string(),
                "ASN.1 error: PEM error: PEM error in pre-encapsulation boundary",
            ),
            (
                "label CERTIFICATE",
                pem("CERTIFICATE", &public),
                "ASN.1 error: PEM error: unexpected PEM type label: expecting \"BEGIN PUBLIC KEY\"",
            ),
            (
                "label EC PUBLIC KEY",
                pem("EC PUBLIC KEY", &public),
                "ASN.1 error: PEM error: unexpected PEM type label: expecting \"BEGIN PUBLIC KEY\"",
            ),
            (
                "label PRIVATE KEY",
                pem(PRIVATE, &public),
                "ASN.1 error: PEM error: unexpected PEM type label: expecting \"BEGIN PUBLIC KEY\"",
            ),
            (
                "label in small letters",
                pem("public key", &public),
                "ASN.1 error: PEM error: unexpected PEM type label: expecting \"BEGIN PUBLIC KEY\"",
            ),
            (
                "another label in the last line",
                written.replace("END PUBLIC", "END OTHER"),
                "ASN.1 error: PEM error: PEM error in post-encapsulation boundary",
            ),
            (
                "lines of 76",
                pem_with_width(PUBLIC, &public, 76),
                "ASN.1 error: PEM error: PEM Base64 error: invalid Base64 encoding",
            ),
            (
                "lines of 48",
                pem_with_width(PUBLIC, &public, 48),
                "ASN.1 error: PEM error: PEM Base64 error: invalid Base64 encoding",
            ),
            (
                "a header",
                format!("{first_line}Name: value\n\n{body}"),
                "ASN.1 error: PEM error: PEM headers disallowed by RFC7468",
            ),
            (
                "a space at the end of the first line of the body",
                format!("{first_line}{} \n{}", &body[..64], &body[65..]),
                "ASN.1 error: PEM error: PEM Base64 error: invalid Base64 encoding",
            ),
        ] {
            cases.push(Case::new(
                format!("{:?}: {tried}", curve.curve),
                read_public(curve, &text),
                public_refused(curve, reason),
            ));
        }
    }
    assert_cases(&cases);
}

#[test]
fn another_structure_than_the_one_of_a_public_key_is_refused() {
    let trailing = |decoded: usize, remaining: usize| {
        format!(
            "ASN.1 error: trailing data at end of DER message: decoded {decoded} bytes, \
             {remaining} bytes remaining at DER byte {decoded}"
        )
    };
    let incomplete = |expected: usize, at: usize| {
        format!(
            "ASN.1 error: ASN.1 DER message is incomplete: expected {expected}, \
             actual {} at DER byte {at}",
            expected - 1
        )
    };
    let unknown = |oid: &str| format!("unknown/unsupported algorithm OID: {oid}");
    let mut cases = Vec::new();
    for curve in CURVES {
        let point = point(curve);
        let public = public_der(curve);
        let named = named_curve(curve.oid);
        let key = der(BIT_STRING, &[&[0], &point[..]].concat());
        let other = next(curve);
        let refused: Vec<(&str, Vec<u8>, String)> = vec![
            (
                "no octets",
                Vec::new(),
                "ASN.1 error: PEM error: PEM error in post-encapsulation boundary".into(),
            ),
            (
                "one octet behind",
                [&public[..], &[0]].concat(),
                trailing(public.len(), 1),
            ),
            (
                "without the last octet",
                public[..public.len() - 1].to_vec(),
                incomplete(public.len(), 0),
            ),
            (
                "a third field",
                der(SEQUENCE, &[&named[..], &key, &der(NULL, &[])].concat()),
                trailing(public.len(), 2),
            ),
            (
                "no key",
                der(SEQUENCE, &named),
                incomplete(named.len() + 3, named.len() + 2),
            ),
            (
                "a SET",
                der(SET, &[&named[..], &key].concat()),
                "ASN.1 error: unexpected ASN.1 DER tag: expected SEQUENCE, got SET".into(),
            ),
            (
                "the key as OCTET STRING",
                der(SEQUENCE, &[&named[..], &der(OCTET_STRING, &point)].concat()),
                "ASN.1 error: unexpected ASN.1 DER tag: expected BIT STRING, got OCTET STRING"
                    .into(),
            ),
            (
                "a BIT STRING with one bit unused",
                der(
                    SEQUENCE,
                    &[
                        &named[..],
                        &der(
                            BIT_STRING,
                            &[&[1], &point[..point.len() - 1], &[0]].concat(),
                        ),
                    ]
                    .concat(),
                ),
                "ASN.1 error: malformed ASN.1 DER value for BIT STRING".into(),
            ),
            (
                "the name and the key of another curve",
                public_der(other),
                unknown(curve_oid(other)),
            ),
            (
                "the name of another curve",
                spki(&named_curve(other.oid), &point),
                unknown(curve_oid(other)),
            ),
            (
                "the algorithm of an RSA key",
                spki(&algorithm(RSA, &der(NULL, &[])), &point),
                unknown("1.2.840.113549.1.1.1"),
            ),
            (
                "no parameters",
                spki(&algorithm(EC_PUBLIC_KEY, &[]), &point),
                "AlgorithmIdentifier parameters missing".into(),
            ),
            (
                "NULL as parameters",
                spki(&algorithm(EC_PUBLIC_KEY, &der(NULL, &[])), &point),
                "ASN.1 error: unexpected ASN.1 DER tag: expected OBJECT IDENTIFIER, got NULL"
                    .into(),
            ),
            (
                "explicit parameters",
                spki(
                    &algorithm(EC_PUBLIC_KEY, &explicit_parameters(curve)),
                    &point,
                ),
                "ASN.1 error: unexpected ASN.1 DER tag: expected OBJECT IDENTIFIER, got SEQUENCE"
                    .into(),
            ),
        ];
        for (tried, der, reason) in refused {
            cases.push(Case::new(
                format!("{:?}: {tried}", curve.curve),
                read_public(curve, &pem(PUBLIC, &der)),
                public_refused(curve, &reason),
            ));
        }
    }
    assert_cases(&cases);
}

#[test]
fn a_public_key_that_is_not_a_point_is_refused() {
    let not_a_point = "ASN.1 error: malformed ASN.1 DER value for BIT STRING";
    let mut cases = Vec::new();
    for curve in CURVES {
        let (x, y) = (bytes(curve.x), bytes(curve.y));
        let length = curve.curve.scalar_len();
        let last = length - 1;
        let zero = vec![0; length];
        let one = plus_one(&zero);
        let prime = bytes(curve.prime);
        let y_at_x_0 = bytes(curve.y_at_x_0);
        let x_at_y_1 = bytes(curve.x_at_y_1);
        let other = next(curve);
        let read = |key: &[u8]| {
            let der = spki(&named_curve(curve.oid), key);
            read_public(curve, &pem(PUBLIC, &der))
        };
        // The two points next to the edge, in both forms.
        for (tried, key) in [
            ("the point with x = 0", uncompressed(&zero, &y_at_x_0)),
            (
                "the point with x = 0, compressed",
                compressed(&zero, &y_at_x_0),
            ),
            ("the point with y = 1", uncompressed(&x_at_y_1, &one)),
            (
                "the point with y = 1, compressed",
                compressed(&x_at_y_1, &one),
            ),
        ] {
            cases.push(Case::new(
                format!("{:?}: {tried}", curve.curve),
                read(&key),
                ACCEPTED,
            ));
        }
        for (tried, key) in [
            ("x = p for x = 0", uncompressed(&prime, &y_at_x_0)),
            ("x = p for x = 0, compressed", compressed(&prime, &y_at_x_0)),
            (
                "y = p + 1 for y = 1",
                uncompressed(&x_at_y_1, &plus_one(&prime)),
            ),
            ("every bit of x set", uncompressed(&vec![0xff; length], &y)),
            ("every bit of y set", uncompressed(&x, &vec![0xff; length])),
            (
                "every bit of x set, compressed",
                compressed(&vec![0xff; length], &y),
            ),
            (
                "lowest bit of x changed",
                uncompressed(&changed(&x, last), &y),
            ),
            (
                "lowest bit of y changed",
                uncompressed(&x, &changed(&y, last)),
            ),
            ("x = 0 and y = 0", uncompressed(&zero, &zero)),
            (
                "the x-coordinate of no point, compressed",
                compressed(&bytes(curve.x_of_no_point), &y),
            ),
            ("the hybrid form 06", [&[0x06], &x[..], &y].concat()),
            ("the hybrid form 07", [&[0x07], &x[..], &y].concat()),
            ("the point at infinity, one zero octet", vec![0]),
            (
                "zero octets in the length of a point",
                vec![0; 2 * length + 1],
            ),
            ("no octets", Vec::new()),
            (
                "the coordinates without the first octet",
                [&x[..], &y].concat(),
            ),
            ("one octet short", uncompressed(&x, &y[..last])),
            ("one octet long", [&uncompressed(&x, &y)[..], &[0]].concat()),
            ("the first octet 04 and x alone", [&[0x04], &x[..]].concat()),
            (
                "the first octet 02 and both",
                [&[0x02], &x[..], &y].concat(),
            ),
            ("a point of another curve", point(other)),
        ] {
            cases.push(Case::new(
                format!("{:?}: {tried}", curve.curve),
                read(&key),
                public_refused(curve, not_a_point),
            ));
        }
    }
    assert_cases(&cases);
}

#[test]
fn other_texts_of_the_same_private_key_are_read_too() {
    for curve in CURVES {
        let private = bytes(curve.private);
        let named = named_curve(curve.oid);
        let whole = private_der(curve);
        let written = pem(PRIVATE, &whole);
        let public = public_key_field(&point(curve));
        let parameters = parameters_field(curve.oid);
        let with = |fields: &[u8]| {
            let key = ec_private_key(1, &private, fields);
            pem(PRIVATE, &private_key_info(0, &named, &key, &[]))
        };
        for (tried, text) in [
            ("without the public key", with(&[])),
            ("with the name of the curve", with(&parameters)),
            (
                "with the name of the curve and the public key",
                with(&[&parameters[..], &public].concat()),
            ),
            (
                "with attributes behind the key",
                pem(
                    PRIVATE,
                    &private_key_info(
                        0,
                        &named,
                        &ec_private_key(1, &private, &public),
                        &attributes_field(),
                    ),
                ),
            ),
            (
                "version 1 with the public key behind the key",
                pem(
                    PRIVATE,
                    &private_key_info(
                        1,
                        &named,
                        &ec_private_key(1, &private, &[]),
                        &outer_public_key_field(&point(curve)),
                    ),
                ),
            ),
            (
                "version 1 with attributes and the public key behind the key",
                pem(
                    PRIVATE,
                    &private_key_info(
                        1,
                        &named,
                        &ec_private_key(1, &private, &public),
                        &[attributes_field(), outer_public_key_field(&point(curve))].concat(),
                    ),
                ),
            ),
            ("lines ended by CR LF", written.replace('\n', "\r\n")),
            ("no line ending at the end", written.trim_end().to_string()),
            (
                "text in front",
                format!("The key of the example\n{written}"),
            ),
        ] {
            let key = EcdsaSigningKey::from_pkcs8_pem(&text, curve.curve);
            assert_eq!(verdict(key.as_ref()), ACCEPTED, "{tried}");
            let key = key.unwrap_or_else(|_| unreachable!("accepted"));
            assert_eq!(key.to_pkcs8_pem().expect("a PEM text"), written, "{tried}");
        }
    }
}

/// `OneAsymmetricKey` (RFC 5958 section 2) can be extended: further fields may
/// follow the key, its attributes and the public key. They are skipped,
/// whatever their tag is and whatever the type of the element in them.
#[test]
fn a_further_field_behind_the_private_key_is_skipped() {
    // The tag, the length and one element. A tag number above 30 takes a
    // second octet (X.690 section 8.1.2.4).
    let fields: [(&str, &[u8]); 5] = [
        ("[2] with NULL", &[0xa2, 0x02, 0x05, 0x00]),
        ("[31] with NULL", &[0xbf, 0x1f, 0x02, 0x05, 0x00]),
        ("[2] with a RELATIVE-OID", &[0xa2, 0x03, 0x0d, 0x01, 0x41]),
        ("[2] with a GeneralString", &[0xa2, 0x03, 0x1b, 0x01, 0x41]),
        (
            "[2] with an element of tag number 31",
            &[0xa2, 0x04, 0x9f, 0x1f, 0x01, 0x41],
        ),
    ];
    for curve in CURVES {
        let named = named_curve(curve.oid);
        let public = public_key_field(&point(curve));
        let key = ec_private_key(1, &bytes(curve.private), &public);
        let outer_public = outer_public_key_field(&point(curve));
        let written = pem(PRIVATE, &private_der(curve));
        for (tried, field) in fields {
            for (version, behind) in [
                (0, field.to_vec()),
                (1, [&outer_public[..], field].concat()),
            ] {
                let tried = format!("{:?}, version {version}: {tried}", curve.curve);
                let text = pem(PRIVATE, &private_key_info(version, &named, &key, &behind));
                let key = EcdsaSigningKey::from_pkcs8_pem(&text, curve.curve);
                assert_eq!(verdict(key.as_ref()), ACCEPTED, "{tried}");
                let key = key.unwrap_or_else(|_| unreachable!("accepted"));
                assert_eq!(key.to_pkcs8_pem().expect("a PEM text"), written, "{tried}");
            }
        }
    }
}

#[test]
fn another_text_around_a_private_key_is_refused() {
    let mut cases = Vec::new();
    for curve in CURVES {
        let private = private_der(curve);
        let written = pem(PRIVATE, &private);
        for (tried, text, reason) in [
            (
                "nothing",
                String::new(),
                "PKCS#8 ASN.1 error: PEM error: PEM preamble contains invalid data (NUL byte)",
            ),
            (
                "text behind",
                format!("{written}behind\n"),
                "PKCS#8 ASN.1 error: PEM error: PEM error in pre-encapsulation boundary",
            ),
            (
                "label EC PRIVATE KEY",
                pem("EC PRIVATE KEY", &private),
                "PKCS#8 ASN.1 error: PEM error: unexpected PEM type label: expecting \"BEGIN PRIVATE KEY\"",
            ),
            (
                "label ENCRYPTED PRIVATE KEY",
                pem("ENCRYPTED PRIVATE KEY", &private),
                "PKCS#8 ASN.1 error: PEM error: unexpected PEM type label: expecting \"BEGIN PRIVATE KEY\"",
            ),
            (
                "label PUBLIC KEY",
                pem(PUBLIC, &private),
                "PKCS#8 ASN.1 error: PEM error: unexpected PEM type label: expecting \"BEGIN PRIVATE KEY\"",
            ),
            (
                "another label in the last line",
                written.replace("END PRIVATE", "END OTHER"),
                "PKCS#8 ASN.1 error: PEM error: PEM error in post-encapsulation boundary",
            ),
            (
                "lines of 76",
                pem_with_width(PRIVATE, &private, 76),
                "PKCS#8 ASN.1 error: PEM error: PEM Base64 error: invalid Base64 encoding",
            ),
        ] {
            cases.push(Case::new(
                format!("{:?}: {tried}", curve.curve),
                read_private(curve, &text),
                private_refused(curve, reason),
            ));
        }
    }
    assert_cases(&cases);
}

#[test]
fn another_structure_than_the_one_of_a_private_key_is_refused() {
    let trailing = |decoded: usize| {
        format!(
            "PKCS#8 ASN.1 error: trailing data at end of DER message: \
             decoded {decoded} bytes, 1 bytes remaining at DER byte {decoded}"
        )
    };
    let not_a_version = |at: usize| {
        format!("PKCS#8 ASN.1 error: malformed ASN.1 DER value for INTEGER at DER byte {at}")
    };
    let unknown = |oid: &str| format!("public key error: unknown/unsupported algorithm OID: {oid}");
    let mut cases = Vec::new();
    for curve in CURVES {
        let private = bytes(curve.private);
        let named = named_curve(curve.oid);
        let whole = private_der(curve);
        let public = public_key_field(&point(curve));
        let key = ec_private_key(1, &private, &public);
        let other = next(curve);
        // Tag, length and version: the length has one octet on P-256 and two
        // on the other curves.
        let inner_version = if key.len() < 0x82 { 5 } else { 6 };
        let point = point(curve);
        let public_key_behind = private_key_info(0, &named, &key, &outer_public_key_field(&point));
        let unused_bit = [&[1], &point[..point.len() - 1], &[0]].concat();
        let refused: Vec<(&str, Vec<u8>, String)> = vec![
            ("no octets", Vec::new(), "PKCS#8 ASN.1 error: PEM error: PEM error in post-encapsulation boundary".into()),
            ("one octet behind", [&whole[..], &[0]].concat(), trailing(whole.len())),
            (
                "without the last octet",
                whole[..whole.len() - 1].to_vec(),
                format!(
                    "PKCS#8 ASN.1 error: ASN.1 DER message is incomplete: \
                     expected {}, actual {} at DER byte 0",
                    whole.len(),
                    whole.len() - 1
                ),
            ),
            (
                "the ECPrivateKey alone",
                ec_private_key(1, &private, &[&parameters_field(curve.oid)[..], &public].concat()),
                "PKCS#8 ASN.1 error: unexpected ASN.1 DER tag: expected SEQUENCE, got OCTET STRING".into(),
            ),
            (
                "version 2",
                private_key_info(2, &named, &key, &[]),
                not_a_version(6),
            ),
            (
                "version 1 without a public key",
                private_key_info(1, &named, &key, &[]),
                format!(
                    "PKCS#8 ASN.1 error: malformed ASN.1 DER value for \
                     CONTEXT-SPECIFIC [1] (constructed) at DER byte {}",
                    whole.len()
                ),
            ),
            (
                "version 0 with a public key behind the key",
                public_key_behind.clone(),
                format!(
                    "PKCS#8 ASN.1 error: malformed ASN.1 DER value for \
                     CONTEXT-SPECIFIC [1] (constructed) at DER byte {}",
                    public_key_behind.len()
                ),
            ),
            (
                "version 1 with a public key behind the key that has an unused bit",
                private_key_info(1, &named, &key, &der(CONTEXT_1_PRIMITIVE, &unused_bit)),
                "PKCS#8 ASN.1 error: malformed ASN.1 DER value for BIT STRING".into(),
            ),
            (
                "one octet behind the ECPrivateKey",
                private_key_info(0, &named, &[&key[..], &[0]].concat(), &[]),
                trailing(key.len()),
            ),
            (
                "ECPrivateKey of version 0",
                private_key_info(0, &named, &ec_private_key(0, &private, &public), &[]),
                not_a_version(inner_version),
            ),
            (
                "ECPrivateKey of version 2",
                private_key_info(0, &named, &ec_private_key(2, &private, &public), &[]),
                not_a_version(inner_version),
            ),
            (
                "the private key as INTEGER",
                private_key_info(
                    0,
                    &named,
                    &der(
                        SEQUENCE,
                        &[der(INTEGER, &[1]), integer(&private)].concat(),
                    ),
                    &[],
                ),
                "PKCS#8 ASN.1 error: unexpected ASN.1 DER tag: expected OCTET STRING, got INTEGER".into(),
            ),
            ("the key of another curve", private_der(other), unknown(curve_oid(other))),
            (
                "the algorithm of an RSA key",
                private_key_info(0, &algorithm(RSA, &der(NULL, &[])), &key, &[]),
                unknown("1.2.840.113549.1.1.1"),
            ),
            (
                "no parameters",
                private_key_info(0, &algorithm(EC_PUBLIC_KEY, &[]), &key, &[]),
                "public key error: AlgorithmIdentifier parameters missing".into(),
            ),
            (
                "explicit parameters",
                private_key_info(
                    0,
                    &algorithm(EC_PUBLIC_KEY, &explicit_parameters(curve)),
                    &key,
                    &[],
                ),
                "public key error: ASN.1 error: unexpected ASN.1 DER tag: expected OBJECT IDENTIFIER, got SEQUENCE".into(),
            ),
            (
                "explicit parameters in the ECPrivateKey",
                private_key_info(
                    0,
                    &named,
                    &ec_private_key(
                        1,
                        &private,
                        &der(CONTEXT_0, &explicit_parameters(curve)),
                    ),
                    &[],
                ),
                "PKCS#8 ASN.1 error: unexpected ASN.1 DER tag: expected OBJECT IDENTIFIER, got SEQUENCE".into(),
            ),
        ];
        for (tried, der, reason) in refused {
            cases.push(Case::new(
                format!("{:?}: {tried}", curve.curve),
                read_private(curve, &pem(PRIVATE, &der)),
                private_refused(curve, &reason),
            ));
        }
    }
    assert_cases(&cases);
}

/// The name of the curve stands in the `PrivateKeyInfo`. It may stand in the
/// `ECPrivateKey` again, once, and then it is the same name. The attributes
/// behind the key are a constructed field. A second one is a further field
/// like any other: it stands behind the public key, if there is one, and
/// holds one element.
#[test]
fn a_private_key_whose_fields_contradict_each_other_is_refused() {
    let mut cases = Vec::new();
    for curve in CURVES {
        let private = bytes(curve.private);
        let public = public_key_field(&point(curve));
        let same = parameters_field(curve.oid);
        let other = parameters_field(next(curve).oid);
        let attributes = attributes_field();
        let mut primitive = attributes.clone();
        primitive[0] = CONTEXT_0_PRIMITIVE;
        // The one attribute of the field, twice.
        let two = der(CONTEXT_0, &[&attributes[2..], &attributes[2..]].concat());
        // An OCTET STRING in the constructed form, which DER does not have
        // (X.690 section 10.2).
        let unknown = der(CONTEXT_0, &[0x24, 0x01, 0x00]);
        let read_version = |version: u8, fields: &[u8], behind: &[u8]| {
            let key = ec_private_key(1, &private, fields);
            let info = private_key_info(version, &named_curve(curve.oid), &key, behind);
            read_private(curve, &pem(PRIVATE, &info))
        };
        let read = |fields: &[u8], behind: &[u8]| read_version(0, fields, behind);
        let public_behind = outer_public_key_field(&point(curve));
        let another_curve = "PKCS#8 ASN.1 error: malformed ASN.1 DER value for OBJECT IDENTIFIER";
        for (tried, ended) in [
            ("the name of another curve", read(&other, &[])),
            (
                "the name of another curve and the public key",
                read(&[&other[..], &public].concat(), &[]),
            ),
        ] {
            cases.push(Case::new(
                format!("{:?}: {tried}", curve.curve),
                ended,
                private_refused(curve, another_curve),
            ));
        }
        // These reasons end with a position in the structure; it is left out
        // here.
        for (tried, ended, reason) in [
            (
                "the name of the curve twice",
                read(&[&same[..], &same].concat(), &[]),
                "PKCS#8 ASN.1 error: trailing data at end of DER message: ",
            ),
            (
                "attributes, and a second such field with two elements",
                read(&public, &[&attributes[..], &two].concat()),
                "PKCS#8 ASN.1 error: trailing data at end of DER message: ",
            ),
            (
                "attributes, and a second such field with an element DER does not have",
                read(&public, &[&attributes[..], &unknown].concat()),
                "PKCS#8 ASN.1 error: unknown/unsupported ASN.1 DER tag: 0x24 at DER byte ",
            ),
            (
                "attributes twice in front of the public key",
                read_version(
                    1,
                    &public,
                    &[&attributes[..], &attributes, &public_behind].concat(),
                ),
                "PKCS#8 ASN.1 error: malformed ASN.1 DER value for \
                 CONTEXT-SPECIFIC [1] (constructed) at DER byte ",
            ),
            (
                "attributes that are not constructed",
                read(&public, &primitive),
                "PKCS#8 ASN.1 error: ASN.1 CONTEXT-SPECIFIC [0] (primitive) not canonically \
                 encoded as DER at DER byte ",
            ),
        ] {
            let start = private_refused(curve, reason);
            let start = start.trim_end_matches("\")");
            let ended = if ended.starts_with(start) {
                start.to_string()
            } else {
                ended
            };
            cases.push(Case::new(
                format!("{:?}: {tried}", curve.curve),
                ended,
                start,
            ));
        }
    }
    assert_cases(&cases);
}

#[test]
fn a_private_key_is_a_number_from_1_to_the_order_minus_1() {
    let not_a_key = "PKCS#8 ASN.1 error: malformed ASN.1 DER value for OCTET STRING";
    let not_its_public_key = "PKCS#8 ASN.1 error: malformed ASN.1 DER value for BIT STRING";
    let mut cases = Vec::new();
    for curve in CURVES {
        let named = named_curve(curve.oid);
        let length = curve.curve.scalar_len();
        let order = bytes(curve.order);
        let zero = vec![0; length];
        let one = plus_one(&zero);
        let read = |private: &[u8], fields: &[u8]| {
            let key = ec_private_key(1, private, fields);
            read_private(
                curve,
                &pem(PRIVATE, &private_key_info(0, &named, &key, &[])),
            )
        };
        for (tried, private, expected) in [
            ("1", one.clone(), ACCEPTED.to_string()),
            ("n - 1", minus(&order, &one), ACCEPTED.to_string()),
            ("0", zero, private_refused(curve, not_a_key)),
            ("n", order.clone(), private_refused(curve, not_a_key)),
            ("n + 1", plus_one(&order), private_refused(curve, not_a_key)),
            (
                "every bit set",
                vec![0xff; length],
                private_refused(curve, not_a_key),
            ),
            (
                "a zero octet in front",
                [&[0], &bytes(curve.private)[..]].concat(),
                private_refused(curve, not_a_key),
            ),
            ("no octets", Vec::new(), private_refused(curve, not_a_key)),
        ] {
            cases.push(Case::new(
                format!("{:?}: {tried}", curve.curve),
                read(&private, &[]),
                expected,
            ));
        }
        // A public key inside has to be the one of the private key.
        let private = bytes(curve.private);
        let (x, y) = (bytes(curve.x), bytes(curve.y));
        let negative = minus(&bytes(curve.prime), &y);
        for (tried, public) in [
            ("the public key (x, p - y)", uncompressed(&x, &negative)),
            (
                "a public key that is not a point",
                uncompressed(&x, &changed(&y, length - 1)),
            ),
            ("the public key of another curve", point(next(curve))),
        ] {
            cases.push(Case::new(
                format!("{:?}: {tried}", curve.curve),
                read(&private, &public_key_field(&public)),
                private_refused(curve, not_its_public_key),
            ));
        }
    }
    assert_cases(&cases);
}

/// `publicKey` of `OneAsymmetricKey` (RFC 5958 section 2) is "the public key
/// associated with the private key", as the one inside `ECPrivateKey` is.
#[test]
fn a_public_key_behind_the_private_key_is_the_one_of_it() {
    for curve in CURVES {
        let (x, y) = (bytes(curve.x), bytes(curve.y));
        let negative = minus(&bytes(curve.prime), &y);
        let read = |public: &[u8]| {
            let key = ec_private_key(1, &bytes(curve.private), &[]);
            let behind = outer_public_key_field(public);
            let info = private_key_info(1, &named_curve(curve.oid), &key, &behind);
            read_private(curve, &pem(PRIVATE, &info))
        };
        assert_eq!(read(&uncompressed(&x, &y)), ACCEPTED);
        assert_eq!(read(&compressed(&x, &y)), ACCEPTED);
        for public in [
            uncompressed(&x, &negative),
            compressed(&x, &negative),
            point(next(curve)),
            vec![],
            [&[0x02], &x[..], &y].concat(),
        ] {
            assert_ne!(read(&public), ACCEPTED, "{:?}", curve.curve);
        }
    }
}

/// RFC 5915 section 3: the private key is an octet string of the length of
/// the order, so a number with a zero octet in front is written with it.
#[test]
fn a_private_key_has_the_length_of_the_order() {
    for curve in CURVES {
        let length = curve.curve.scalar_len();
        let mut small = vec![0; length];
        small[length - 1] = 5;
        let read = |private: &[u8]| {
            let key = ec_private_key(1, private, &[]);
            let info = private_key_info(0, &named_curve(curve.oid), &key, &[]);
            read_private(curve, &pem(PRIVATE, &info))
        };
        assert_eq!(read(&small), ACCEPTED);
        for shorter in [1, 2, length - 24, length - 1] {
            assert_ne!(read(&small[length - shorter..]), ACCEPTED, "{shorter}");
        }
    }
}
