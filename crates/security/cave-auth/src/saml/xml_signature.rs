// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Verification of XML signatures in SAML messages (XML Signature 1.1, in
//! the form SAML 2.0 Core section 5.4 has).
//!
//! The signature is a child of the element it signs. It has one reference,
//! to the ID of that element; the transforms are the enveloped signature and
//! then Exclusive XML Canonicalization; that is the method for `SignedInfo`
//! too. Digests are SHA-256, SHA-384 and SHA-512, signature methods the ones
//! of [`Algorithm`]. Everything else is refused: other transforms and
//! canonicalizations, the forms with comments, SHA-1, HMAC, `Object`, a
//! reference to the whole document, an ID that is there twice.
//!
//! The key is one the caller trusts. `KeyInfo` is not looked at.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256, Sha384, Sha512};
use x509_parser::oid_registry as oid;

use super::signature::{ALG_EXC_C14N, ALG_SHA256, Algorithm, SignedDocument, VerifyingMaterial};
use super::signing_ecdsa::EcdsaVerifyingKey;
use super::xml_tree::{ElementId, MAX_SCOPE, Tree};
use super::{SamlError, ns, signature};
use crate::checks::ct_eq;
use crate::x509;

const ENVELOPED: &str = "http://www.w3.org/2000/09/xmldsig#enveloped-signature";
const ALG_SHA384: &str = "http://www.w3.org/2001/04/xmldsig-more#sha384";
const ALG_SHA512: &str = "http://www.w3.org/2001/04/xmlenc#sha512";

/// A public key of an identity provider.
pub struct TrustedKey(Key);

enum Key {
    /// `RSAPublicKey` of PKCS#1, in DER.
    Rsa(Vec<u8>),
    Ecdsa(EcdsaVerifyingKey),
}

impl TrustedKey {
    /// The key of a certificate in DER that is valid at `now`: RSA with 2048
    /// bits or more, or a key on P-256, P-384 or P-521.
    ///
    /// The certificate is trusted because it comes from the metadata of the
    /// provider; who has issued it is not checked.
    pub fn from_certificate(der: &[u8], now: DateTime<Utc>) -> Result<Self, SamlError> {
        let refused = |reason: String| SamlError::InvalidSignature(reason);
        let certificate = x509::parse(der).map_err(refused)?;
        x509::check_time(&certificate, now).map_err(refused)?;
        let info = certificate.public_key();
        let key: &[u8] = &info.subject_public_key.data;
        if info.algorithm.algorithm == oid::OID_PKCS1_RSAENCRYPTION {
            let long_enough = matches!(
                info.parsed(),
                Ok(x509_parser::public_key::PublicKey::RSA(key))
                    if crate::jwks::bits(key.modulus) >= crate::jwks::RSA_MIN_MODULUS_BITS
            );
            if !long_enough {
                return Err(refused("the RSA key is shorter than 2048 bits".into()));
            }
            return Ok(Self(Key::Rsa(key.to_vec())));
        }
        let curve = x509::curve(info);
        let point = || refused("the key is not a point of its curve".into());
        let key = match curve {
            Some(curve) if curve == oid::OID_EC_P256 => {
                p256::ecdsa::VerifyingKey::from_sec1_bytes(key)
                    .map(EcdsaVerifyingKey::P256)
                    .map_err(|_| point())?
            }
            Some(curve) if curve == oid::OID_NIST_EC_P384 => {
                p384::ecdsa::VerifyingKey::from_sec1_bytes(key)
                    .map(EcdsaVerifyingKey::P384)
                    .map_err(|_| point())?
            }
            Some(curve) if curve == oid::OID_NIST_EC_P521 => {
                p521::ecdsa::VerifyingKey::from_sec1_bytes(key)
                    .map(EcdsaVerifyingKey::P521)
                    .map_err(|_| point())?
            }
            _ => return Err(refused("the type of the key is not supported".into())),
        };
        Ok(Self(Key::Ecdsa(key)))
    }

    /// [`Self::from_certificate`] for the text of `ds:X509Certificate`, as
    /// [`EntityDescriptor`](super::metadata::EntityDescriptor) has it.
    pub fn from_certificate_base64(text: &str, now: DateTime<Utc>) -> Result<Self, SamlError> {
        Self::from_certificate(&decode(text)?, now)
    }

    fn material(&self) -> VerifyingMaterial<'_> {
        match &self.0 {
            Key::Rsa(rsa_pub_der) => VerifyingMaterial::Rsa { rsa_pub_der },
            Key::Ecdsa(key) => VerifyingMaterial::Ecdsa { key },
        }
    }
}

/// Verifies the signature of the root element of `document` with one of
/// `keys`, and returns the root element in its canonical form without the
/// signature. That is what is signed; it is to be read in place of
/// `document`.
pub fn verify_document(document: &[u8], keys: &[TrustedKey]) -> Result<Vec<u8>, SamlError> {
    let tree = Tree::parse(document)?;
    let root = tree.root();
    match verify_element(&tree, root, keys)? {
        Some(signature) => tree.canonical(root, Some(signature), &[]),
        None => Err(refused("the document is not signed")),
    }
}

fn refused(reason: &str) -> SamlError {
    SamlError::InvalidSignature(reason.to_owned())
}

/// Decodes base64 with whitespace in it.
fn decode(text: &str) -> Result<Vec<u8>, SamlError> {
    let text: String = text
        .chars()
        .filter(|c| !matches!(c, ' ' | '\t' | '\r' | '\n'))
        .collect();
    STANDARD
        .decode(text)
        .map_err(|e| SamlError::InvalidSignature(format!("base64: {e}")))
}

/// The child elements of `parent`, which are the ones of `names` in this
/// order, all in the namespace of XML Signature.
fn exactly<const N: usize>(
    tree: &Tree,
    parent: ElementId,
    names: [&str; N],
) -> Result<[ElementId; N], SamlError> {
    let children: Vec<_> = tree.children(parent).collect();
    let as_named = children
        .iter()
        .zip(names)
        .all(|(child, name)| tree.name(*child) == (ns::XML_DSIG, name));
    match children.try_into() {
        Ok(children) if as_named => Ok(children),
        _ => Err(SamlError::InvalidSignature(format!(
            "{} does not have the parts {}",
            tree.name(parent).1,
            names.join(", ")
        ))),
    }
}

/// The attribute `Algorithm` of a method that has no parameters.
fn method(tree: &Tree, element: ElementId) -> Result<&str, SamlError> {
    if tree.children(element).next().is_some() {
        return Err(refused("a method with parameters"));
    }
    tree.attribute(element, "Algorithm")
        .ok_or_else(|| refused("a method without an algorithm"))
}

/// The prefixes a canonicalization has in `InclusiveNamespaces`.
fn exclusive(tree: &Tree, element: ElementId) -> Result<Vec<&str>, SamlError> {
    if tree.attribute(element, "Algorithm") != Some(ALG_EXC_C14N) {
        return Err(refused("the canonicalization is not supported"));
    }
    let children: Vec<_> = tree.children(element).collect();
    match children.as_slice() {
        [] => Ok(Vec::new()),
        [list] if tree.name(*list) == (ALG_EXC_C14N, "InclusiveNamespaces") => {
            let prefixes = tree.attribute(*list, "PrefixList").unwrap_or_default();
            let prefixes: Vec<_> = prefixes
                .split_ascii_whitespace()
                .take(MAX_SCOPE + 1)
                .collect();
            // There are no more in scope anywhere.
            if prefixes.len() > MAX_SCOPE {
                return Err(refused("a PrefixList that is too long"));
            }
            Ok(prefixes)
        }
        _ => Err(refused("a canonicalization with other parameters")),
    }
}

/// Verifies the signature of `element`. `None` if it has none; an element
/// with one that is not valid is an error.
pub(crate) fn verify_element(
    tree: &Tree,
    element: ElementId,
    keys: &[TrustedKey],
) -> Result<Option<ElementId>, SamlError> {
    let signature = match tree.named(element, (ns::XML_DSIG, "Signature")).as_slice() {
        [] => return Ok(None),
        [signature] => *signature,
        _ => return Err(refused("more than one signature")),
    };
    // KeyInfo is optional, and the only optional part.
    let parts = tree.children(signature).count();
    let (signed_info, value) = if parts == 3 {
        let [signed_info, value, _] =
            exactly(tree, signature, ["SignedInfo", "SignatureValue", "KeyInfo"])?;
        (signed_info, value)
    } else {
        let [signed_info, value] = exactly(tree, signature, ["SignedInfo", "SignatureValue"])?;
        (signed_info, value)
    };
    let [canonicalization, signature_method, reference] = exactly(
        tree,
        signed_info,
        ["CanonicalizationMethod", "SignatureMethod", "Reference"],
    )?;
    let [transforms, digest_method, digest_value] = exactly(
        tree,
        reference,
        ["Transforms", "DigestMethod", "DigestValue"],
    )?;

    // The reference is to this element, and to no other one.
    let id = tree
        .attribute(element, "ID")
        .filter(|id| !id.is_empty())
        .ok_or_else(|| refused("the signed element has no ID"))?;
    let uri = tree.attribute(reference, "URI").unwrap_or_default();
    if uri.strip_prefix('#') != Some(id) {
        return Err(refused("the reference is not to the signed element"));
    }
    let same = tree
        .all()
        .flat_map(|other| tree.identifiers(other))
        .filter(|other| *other == id);
    if same.count() != 1 {
        return Err(refused("the ID of the signed element is there twice"));
    }

    let [enveloped, exclusive_transform] = exactly(tree, transforms, ["Transform", "Transform"])?;
    if method(tree, enveloped)? != ENVELOPED {
        return Err(refused(
            "the first transform is not the enveloped signature",
        ));
    }
    let prefixes = exclusive(tree, exclusive_transform)?;
    let canonical = tree.canonical(element, Some(signature), &prefixes)?;
    let digest = match method(tree, digest_method)? {
        ALG_SHA256 => Sha256::digest(&canonical).to_vec(),
        ALG_SHA384 => Sha384::digest(&canonical).to_vec(),
        ALG_SHA512 => Sha512::digest(&canonical).to_vec(),
        _ => return Err(refused("the digest method is not supported")),
    };
    if !ct_eq(&digest, &decode(tree.text(digest_value)?)?) {
        return Err(refused("the digest is not the one of the signed element"));
    }

    let prefixes = exclusive(tree, canonicalization)?;
    let signed_info = tree.canonical(signed_info, None, &prefixes)?;
    let algorithm = Algorithm::from_xmldsig_alg(method(tree, signature_method)?)
        .ok_or_else(|| refused("the signature method is not supported"))?;
    let value = STANDARD.encode(decode(tree.text(value)?)?);
    let document = SignedDocument::new(&signed_info);
    let valid =
        |key: &TrustedKey| signature::verify(&document, algorithm, &value, &key.material()).is_ok();
    if keys.iter().any(valid) {
        Ok(Some(signature))
    } else {
        Err(refused("no trusted key verifies the signature"))
    }
}
