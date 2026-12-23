// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! XML canonicalization — exclusive c14n (`exc-c14n`, rfc3741)
//! subset for SAML 2.0 messages.
//!
//! Mirrors the canonicalization step of upstream Keycloak's
//! `SAML2Signature.canonicalize` (which delegates to Apache
//! Santuario's `Canonicalizer.canonicalizeSubtree`). cave-auth
//! ships a *pure-Rust* subset sufficient for round-tripping the
//! messages we produce ourselves — see the limitations note
//! below.
//!
//! ## What's covered
//!
//! * No XML declaration in the output (per exc-c14n §2.1).
//! * Comments dropped (we don't sign over them).
//! * Self-closing tags expanded to `<tag></tag>` (the canonical
//!   shape).
//! * Attributes serialised in lexicographic order by qualified
//!   name.
//! * Namespace declarations emitted in lexicographic order by
//!   prefix; only declarations that are *visibly utilized* by
//!   the current element or its attributes are emitted (that is
//!   the "exclusive" in exc-c14n), where the output around the
//!   element does not have them yet. A prefix that is not bound is
//!   a parse error.
//! * Text nodes preserved verbatim (no whitespace normalization
//!   inside `<saml:Issuer>` etc.).
//! * Output is UTF-8.
//!
//! ## Known limitations
//!
//! * No DTD / entity resolution. SAML messages don't carry
//!   either; a document type declaration is refused with a
//!   parse error.
//! * Attribute-value whitespace is not character-by-character
//!   normalized (the spec's §2.3 step 4 is approximated — only
//!   `&` `<` `>` `"` are reserialised). Real IdPs almost never
//!   send messages where this matters.
//! * Inclusive-namespace-prefix lists (`InclusiveNamespaces` of
//!   xml-exc-c14n#WithComments) are not parsed; the simple
//!   visibly-utilised algorithm is used.
//! * CDATA sections are reserialised as plain text.
//!
//! This form is for bytes that this crate both signs and verifies, through
//! [`super::signature::SignedDocument::canonicalize_fn`]. The signatures of
//! other parties are verified by [`super::xml_signature`], with a canonical
//! form without these limitations.

use std::collections::BTreeMap;
use std::io::Cursor;

use quick_xml::events::attributes::Attribute;
use quick_xml::events::{BytesEnd, BytesStart, BytesText, Event};
use quick_xml::reader::Reader;
use quick_xml::writer::Writer;

use super::SamlError;
use super::xml_text::{DOCTYPE_NOT_ALLOWED, TextRun, attr_value, unescape_text};

/// Canonicalize `xml` with the built-in exc-c14n subset. The
/// shape used by [`super::signature::SignedDocument`] —
/// `fn(&[u8]) -> Result<Vec<u8>, SamlError>`.
pub fn exc_c14n(xml: &[u8]) -> Result<Vec<u8>, SamlError> {
    let mut reader = Reader::from_reader(xml);
    let mut text = TextRun::for_reader(reader.config_mut(), false);
    reader.config_mut().expand_empty_elements = true;

    let mut buf_out = Cursor::new(Vec::new());
    let mut w = Writer::new(&mut buf_out);

    let mut ns_stack: Vec<Frame> = Vec::new();
    let mut buf = Vec::new();

    loop {
        let event = reader.read_event_into(&mut buf);
        if event.as_ref().is_ok_and(|ev| text.absorb(ev)) {
            buf.clear();
            continue;
        }
        if let Some(raw) = text.take() {
            let txt =
                unescape_text(&raw).map_err(|e| SamlError::Parse(format!("c14n text: {e}")))?;
            w.write_event(Event::Text(BytesText::new(&txt)))
                .map_err(|e| SamlError::Parse(format!("c14n write: {e}")))?;
        }
        match event.map_err(|e| SamlError::Parse(format!("c14n read: {e}")))? {
            Event::Eof => break,
            Event::Decl(_) | Event::PI(_) => {
                // Drop per exc-c14n.
            }
            Event::DocType(_) => {
                return Err(SamlError::Parse(format!(
                    "c14n read: {DOCTYPE_NOT_ALLOWED}"
                )));
            }
            Event::Comment(_) => {
                // Without-comments profile.
            }
            Event::Start(e) => {
                let frame = build_frame(&e, &ns_stack)?;
                emit_start(&mut w, &e, &frame)?;
                ns_stack.push(Frame {
                    declared: frame.declared,
                    rendered: frame.namespaces,
                });
            }
            Event::End(e) => {
                emit_end(&mut w, &e)?;
                ns_stack.pop();
            }
            Event::Empty(e) => {
                // expand_empty_elements is set, so this should
                // not fire — but if quick-xml ever yields one
                // (eg. inside a CDATA edge case) we expand it
                // manually.
                let frame = build_frame(&e, &ns_stack)?;
                let name_bytes = e.name().as_ref().to_vec();
                let name_str = std::str::from_utf8(&name_bytes)
                    .map_err(|err| SamlError::Parse(format!("c14n empty name: {err}")))?
                    .to_string();
                emit_start(&mut w, &e, &frame)?;
                emit_end(&mut w, &BytesEnd::new(name_str.as_str()))?;
            }
            Event::Text(_) | Event::GeneralRef(_) => {
                // Unreachable: both are absorbed into `text` above
                // and written out as one text node.
            }
            Event::CData(c) => {
                let txt = std::str::from_utf8(&c)
                    .map_err(|e| SamlError::Parse(format!("c14n cdata: {e}")))?
                    .to_string();
                w.write_event(Event::Text(BytesText::new(&txt)))
                    .map_err(|e| SamlError::Parse(format!("c14n write: {e}")))?;
            }
        }
        buf.clear();
    }

    Ok(buf_out.into_inner())
}

/// Per-element data computed from the raw start tag — used by
/// `emit_start` to produce a deterministic output.
struct ElementFrame {
    /// New namespace declarations to emit (lexicographic by
    /// prefix). Default-ns prefix is "".
    namespaces: Vec<(String, String)>,
    /// Attributes (lexicographic by qualified name) — already
    /// stripped of `xmlns:*` and `xmlns`.
    attributes: Vec<(String, String)>,
    /// Newly declared namespaces from this element (for the
    /// stack).
    declared: Vec<NsDeclLocal>,
}

/// An element around the current one.
struct Frame {
    /// The declarations of its start tag.
    declared: Vec<NsDeclLocal>,
    /// The declarations the output has at it.
    rendered: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
struct NsDeclLocal {
    prefix: String,
    uri: String,
}

fn build_frame(e: &BytesStart<'_>, ns_stack: &[Frame]) -> Result<ElementFrame, SamlError> {
    let elem_name = std::str::from_utf8(e.name().as_ref())
        .map_err(|err| SamlError::Parse(format!("c14n elem: {err}")))?
        .to_string();
    let elem_prefix = elem_name.split(':').next().unwrap_or("").to_string();
    let elem_local_prefix = if elem_name.contains(':') {
        elem_prefix
    } else {
        String::new()
    };

    let mut declared: Vec<NsDeclLocal> = Vec::new();
    let mut attrs_sorted: BTreeMap<String, String> = BTreeMap::new();
    let mut used_prefixes = std::collections::BTreeSet::new();
    used_prefixes.insert(elem_local_prefix);

    for a in e.attributes() {
        let a: Attribute = a.map_err(|err| SamlError::Parse(format!("c14n attr: {err}")))?;
        let key = std::str::from_utf8(a.key.as_ref())
            .map_err(|err| SamlError::Parse(format!("c14n key: {err}")))?
            .to_string();
        let val = attr_value(&a)
            .map_err(|err| SamlError::Parse(format!("c14n val: {err}")))?
            .into_owned();
        if key == "xmlns" {
            declared.push(NsDeclLocal {
                prefix: String::new(),
                uri: val,
            });
        } else if let Some(prefix) = key.strip_prefix("xmlns:") {
            declared.push(NsDeclLocal {
                prefix: prefix.to_string(),
                uri: val,
            });
        } else {
            // Track attribute prefix as "used".
            if let Some((p, _)) = key.split_once(':') {
                used_prefixes.insert(p.to_string());
            }
            attrs_sorted.insert(key, val);
        }
    }

    // Exclusive c14n: for every prefix the element or one of its
    // attributes uses, the namespace that is in scope, unless the
    // output has it already at the nearest element that shows the
    // prefix.
    let mut namespaces_out: Vec<(String, String)> = Vec::new();
    for prefix in used_prefixes.iter().filter(|prefix| *prefix != "xml") {
        let in_scope = std::iter::once(&declared)
            .chain(ns_stack.iter().rev().map(|frame| &frame.declared))
            .find_map(|declared| declared.iter().find(|d| d.prefix == *prefix))
            .map(|d| d.uri.as_str());
        let uri = match in_scope {
            Some(uri) => uri,
            // No default namespace.
            None if prefix.is_empty() => "",
            None => {
                return Err(SamlError::Parse(format!(
                    "c14n: the prefix {prefix} is not bound to a namespace"
                )));
            }
        };
        let rendered = ns_stack
            .iter()
            .rev()
            .find_map(|frame| frame.rendered.iter().find(|(p, _)| p == prefix))
            .map_or("", |(_, uri)| uri.as_str());
        if rendered != uri {
            namespaces_out.push((prefix.clone(), uri.to_owned()));
        }
    }
    namespaces_out.sort_by(|a, b| a.0.cmp(&b.0));

    let attributes: Vec<(String, String)> = attrs_sorted.into_iter().collect();

    Ok(ElementFrame {
        namespaces: namespaces_out,
        attributes,
        declared,
    })
}

fn emit_start<W: std::io::Write>(
    w: &mut Writer<W>,
    e: &BytesStart<'_>,
    frame: &ElementFrame,
) -> Result<(), SamlError> {
    let name_bytes = e.name().as_ref().to_vec();
    let name = std::str::from_utf8(&name_bytes)
        .map_err(|err| SamlError::Parse(format!("c14n name: {err}")))?
        .to_string();
    let mut start = BytesStart::new(name.as_str());
    // Emit namespaces (default first if present, then by prefix).
    let mut ns_default: Option<&(String, String)> = None;
    let mut ns_prefixed: Vec<&(String, String)> = Vec::new();
    for n in &frame.namespaces {
        if n.0.is_empty() {
            ns_default = Some(n);
        } else {
            ns_prefixed.push(n);
        }
    }
    if let Some((_, uri)) = ns_default {
        start.push_attribute(("xmlns", uri.as_str()));
    }
    for (p, uri) in &ns_prefixed {
        let key = format!("xmlns:{p}");
        start.push_attribute((key.as_str(), uri.as_str()));
    }
    for (k, v) in &frame.attributes {
        start.push_attribute((k.as_str(), v.as_str()));
    }
    w.write_event(Event::Start(start))
        .map_err(|e| SamlError::Parse(format!("c14n write start: {e}")))?;
    Ok(())
}

fn emit_end<W: std::io::Write>(w: &mut Writer<W>, e: &BytesEnd<'_>) -> Result<(), SamlError> {
    let name_bytes = e.name().as_ref().to_vec();
    let name = std::str::from_utf8(&name_bytes)
        .map_err(|err| SamlError::Parse(format!("c14n end name: {err}")))?
        .to_string();
    w.write_event(Event::End(BytesEnd::new(name.as_str())))
        .map_err(|e| SamlError::Parse(format!("c14n write end: {e}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_xml_declaration() {
        let xml = br#"<?xml version="1.0" encoding="UTF-8"?><a/>"#;
        let out = exc_c14n(xml).unwrap();
        let s = std::str::from_utf8(&out).unwrap();
        assert!(!s.contains("<?xml"), "got: {s}");
    }

    #[test]
    fn expands_self_closing() {
        let out = exc_c14n(b"<a/>").unwrap();
        assert_eq!(out, b"<a></a>");
    }

    #[test]
    fn sorts_attributes_lexicographically() {
        let out = exc_c14n(br#"<a c="3" a="1" b="2"></a>"#).unwrap();
        let s = std::str::from_utf8(&out).unwrap();
        let i_a = s.find("a=").unwrap();
        let i_b = s.find("b=").unwrap();
        let i_c = s.find("c=").unwrap();
        assert!(i_a < i_b && i_b < i_c, "order wrong: {s}");
    }

    #[test]
    fn drops_comments() {
        let out = exc_c14n(b"<a><!-- skip --><b/></a>").unwrap();
        let s = std::str::from_utf8(&out).unwrap();
        assert!(!s.contains("skip"));
        assert!(s.contains("<b></b>"));
    }

    #[test]
    fn preserves_text() {
        let out = exc_c14n(b"<a>hello world</a>").unwrap();
        assert_eq!(out, b"<a>hello world</a>");
    }

    #[test]
    fn idempotent_on_canonical_input() {
        let input = br#"<a xmlns="urn:x" attr="v"><b>text</b></a>"#;
        let once = exc_c14n(input).unwrap();
        let twice = exc_c14n(&once).unwrap();
        assert_eq!(once, twice);
    }

    #[test]
    fn keeps_visibly_utilized_namespaces() {
        // The root declares two namespaces; only `samlp:` is
        // used on the element, so only `samlp:` survives.
        let xml = br#"<samlp:Req xmlns:samlp="urn:p" xmlns:other="urn:o"/>"#;
        let out = exc_c14n(xml).unwrap();
        let s = std::str::from_utf8(&out).unwrap();
        assert!(s.contains("xmlns:samlp"));
        assert!(!s.contains("xmlns:other"), "got: {s}");
    }

    #[test]
    fn child_inherits_parent_namespace() {
        // Parent declares samlp:; child uses samlp: but should
        // not re-emit the xmlns declaration (exclusive rule).
        let xml = br#"<samlp:Root xmlns:samlp="urn:p"><samlp:Child/></samlp:Root>"#;
        let out = exc_c14n(xml).unwrap();
        let s = std::str::from_utf8(&out).unwrap();
        let xmlns_count = s.matches("xmlns:samlp").count();
        assert_eq!(xmlns_count, 1, "got: {s}");
    }

    #[test]
    fn child_redeclaration_with_different_uri_kept() {
        // Parent says samlp = urn:p1, child shadows with urn:p2.
        let xml =
            br#"<samlp:Root xmlns:samlp="urn:p1"><samlp:Child xmlns:samlp="urn:p2"/></samlp:Root>"#;
        let out = exc_c14n(xml).unwrap();
        let s = std::str::from_utf8(&out).unwrap();
        assert!(s.contains("urn:p2"));
    }

    #[test]
    fn nested_round_trip_with_saml_shape() {
        let xml = br#"<samlp:AuthnRequest xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol" xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion" ID="_abc" Version="2.0" IssueInstant="2026-05-13T10:00:00Z"><saml:Issuer>sp</saml:Issuer></samlp:AuthnRequest>"#;
        let out = exc_c14n(xml).unwrap();
        let s = std::str::from_utf8(&out).unwrap();
        // attributes lex-sorted: ID, IssueInstant, Version
        let i_id = s.find("ID=").unwrap();
        let i_iss = s.find("IssueInstant=").unwrap();
        let i_ver = s.find("Version=").unwrap();
        assert!(i_id < i_iss && i_iss < i_ver, "{s}");
        // Inner element keeps content. `saml` is declared where it is
        // first used (Exclusive XML Canonicalization section 3).
        assert!(s.contains(
            r#"<saml:Issuer xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion">sp</saml:Issuer>"#
        ));
    }

    #[test]
    fn sign_and_verify_with_canonicalize_fn_round_trips() {
        use crate::saml::signature::{SignedDocument, sign_rsa_sha256, verify_signature};
        use base64::Engine;
        use base64::engine::general_purpose::STANDARD as B64;

        // Same test key as signature.rs.
        const KEY_B64: &str = "MIIEvwIBADANBgkqhkiG9w0BAQEFAASCBKkwggSlAgEAAoIBAQCPegzMZl+1jHVMT0PW68K/qcIYqbBkkO6ooVUmxuDLFq0NIQmuteQ30RM06txbzpJdtBO/vAxOfcUBQ+jmKwixHC0JUcW6jixFfTOwFKIdeByzIRNoi1i/ZbrhhknLKZ3U2IQz4VwroyKbL2mFg5dPDA1oj1cJG4QODWLqbcjngRmExdM8remq+c6HGiI2TS0aldg3/wGBI5C+IyOeniVjzaFN/Z3GCqq9uC7Ij8spDoGBZPpskH8ehFLb6RsoxvVWJKJmB7LSNkabWXVLD+a+oqVO9ozMlV1R6qZZ4IUV7+lNS4BQp4Vla3RIKajjj2YKzGIl9UUEyH/A3SOlkqrrAgMBAAECggEANzZ8nlv3EOJQcWE/dgGcHC2zp9IFM24iqXoMTrPR5dWAGsFP/I+6l1A51+9ZhWrlIHIf93TiN4Jmwankgk6lNaLmIeP592Sm3MblkSkfib+jK7vawCx/pof7drY6x5foSPRZS625zoEk3BtOvDZ7j8vPjSE8GSEhnFbCbfx5h7yu4RqjBVEAz7feOMade++Qjn/IyfoNJ2Wq7oq/w7lXVYUNVIS7Ulj9cdTXIF6QFf+84B46d+YTsYiZRGMb/eZYk5IyXdv0vDg+qCD2mV+JYs1PD2qZOKemCxLjYs0OMYy1fKxbYVra4g0gOtTcnUYTJFixuyFifnfOyKKNrpbpgQKBgQDKRtc94O2t+Bah/bU4+90RNB4/lVmCRB0ExkMzJ/djT9TLYYFtnjX6DympmQ6ACzO8cqsArB2nEgbsXCV2lcwCldVY5/I9SuplyqtGKfPRdXlU3GopFNjZ/bdi1GF7MgRpD59yWWRHNN55HV94Eef/LumDOvTBtVu28jRWGJXYmwKBgQC1lUsoBAyBCnXkddsVIm5bqoi84CvcNC+nVRTcn8+x+GYb8o35RSSOymMQzlNd/b1YHzhi2b0R3vikSU/r3LtMdrWgdoIV6ElKgAwcbaoqIb/Zovh3qUXimIZvB8krR6a60QqJVw/1lTRnSuU82zV3ZncCSOJo64TZXmEdm47T8QKBgQCO/smG6w3bYHjPh8WnRRYg5VFE7dXbKz/AclBrR6Oxx2vNY17WGXRbFIEFbjg7+K9YV0/gJ8zGoQ3X5cRuMrOIWFf8g+xRvDY8Q6wU6+97caqWfUNnS1+Jq70K1s0bBF7tzqePdPZZCF0GDefBwBbb5VQa+4Cvt//gMxUgkDzOZQKBgQCRrjQ853qssJrC7vcUrqoBawEHH4awxUGSK0Vwd9qm+xXYyDG1Ug6xbJgsLIxf9SnKoEmZrPzucIflLlgrb8zo3Lh9A3b8Yn8igTa2PBlwceE8l25memzyDdKVE5cG3RZb/UhJxYqtScZgNItT1r6/i3phX94dtQ7BYeHiYiIl0QKBgQCCGN21FfQalMH2duGu7UQnZ03To0uDyn3zoaxxVK7M+9xB8bQ5rFq23ZOuGy1qYE7CitzGkCLf9goiJaNCowwUIKVsj+Joufxg1K9usyThr/OpWwQYNu1TOXpzBmKY1AnK+JVpUsRppc0BzpaPiDcnfi1Ch0ds0gVgPLUfflmX/A==";
        const PUB_B64: &str = "MIIBCgKCAQEAj3oMzGZftYx1TE9D1uvCv6nCGKmwZJDuqKFVJsbgyxatDSEJrrXkN9ETNOrcW86SXbQTv7wMTn3FAUPo5isIsRwtCVHFuo4sRX0zsBSiHXgcsyETaItYv2W64YZJyymd1NiEM+FcK6Mimy9phYOXTwwNaI9XCRuEDg1i6m3I54EZhMXTPK3pqvnOhxoiNk0tGpXYN/8BgSOQviMjnp4lY82hTf2dxgqqvbguyI/LKQ6BgWT6bJB/HoRS2+kbKMb1ViSiZgey0jZGm1l1Sw/mvqKlTvaMzJVdUeqmWeCFFe/pTUuAUKeFZWt0SCmo449mCsxiJfVFBMh/wN0jpZKq6wIDAQAB";
        let key = B64.decode(KEY_B64).unwrap();
        let pubk = B64.decode(PUB_B64).unwrap();
        let doc_xml = br#"<saml:Assertion xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion" ID="_a" Version="2.0"><saml:Issuer>i</saml:Issuer></saml:Assertion>"#;
        let doc = SignedDocument {
            xml: doc_xml,
            canonicalize_fn: Some(exc_c14n),
        };
        let sig = sign_rsa_sha256(&doc, &key).unwrap();
        verify_signature(&doc, &sig, &pubk).unwrap();
    }

    #[test]
    fn sign_with_c14n_rejects_unequal_byte_form_of_same_doc() {
        // Two byte-different but c14n-equivalent inputs MUST
        // verify against the same signature.
        use crate::saml::signature::{SignedDocument, sign_rsa_sha256, verify_signature};
        use base64::Engine;
        use base64::engine::general_purpose::STANDARD as B64;
        const KEY_B64: &str = "MIIEvwIBADANBgkqhkiG9w0BAQEFAASCBKkwggSlAgEAAoIBAQCPegzMZl+1jHVMT0PW68K/qcIYqbBkkO6ooVUmxuDLFq0NIQmuteQ30RM06txbzpJdtBO/vAxOfcUBQ+jmKwixHC0JUcW6jixFfTOwFKIdeByzIRNoi1i/ZbrhhknLKZ3U2IQz4VwroyKbL2mFg5dPDA1oj1cJG4QODWLqbcjngRmExdM8remq+c6HGiI2TS0aldg3/wGBI5C+IyOeniVjzaFN/Z3GCqq9uC7Ij8spDoGBZPpskH8ehFLb6RsoxvVWJKJmB7LSNkabWXVLD+a+oqVO9ozMlV1R6qZZ4IUV7+lNS4BQp4Vla3RIKajjj2YKzGIl9UUEyH/A3SOlkqrrAgMBAAECggEANzZ8nlv3EOJQcWE/dgGcHC2zp9IFM24iqXoMTrPR5dWAGsFP/I+6l1A51+9ZhWrlIHIf93TiN4Jmwankgk6lNaLmIeP592Sm3MblkSkfib+jK7vawCx/pof7drY6x5foSPRZS625zoEk3BtOvDZ7j8vPjSE8GSEhnFbCbfx5h7yu4RqjBVEAz7feOMade++Qjn/IyfoNJ2Wq7oq/w7lXVYUNVIS7Ulj9cdTXIF6QFf+84B46d+YTsYiZRGMb/eZYk5IyXdv0vDg+qCD2mV+JYs1PD2qZOKemCxLjYs0OMYy1fKxbYVra4g0gOtTcnUYTJFixuyFifnfOyKKNrpbpgQKBgQDKRtc94O2t+Bah/bU4+90RNB4/lVmCRB0ExkMzJ/djT9TLYYFtnjX6DympmQ6ACzO8cqsArB2nEgbsXCV2lcwCldVY5/I9SuplyqtGKfPRdXlU3GopFNjZ/bdi1GF7MgRpD59yWWRHNN55HV94Eef/LumDOvTBtVu28jRWGJXYmwKBgQC1lUsoBAyBCnXkddsVIm5bqoi84CvcNC+nVRTcn8+x+GYb8o35RSSOymMQzlNd/b1YHzhi2b0R3vikSU/r3LtMdrWgdoIV6ElKgAwcbaoqIb/Zovh3qUXimIZvB8krR6a60QqJVw/1lTRnSuU82zV3ZncCSOJo64TZXmEdm47T8QKBgQCO/smG6w3bYHjPh8WnRRYg5VFE7dXbKz/AclBrR6Oxx2vNY17WGXRbFIEFbjg7+K9YV0/gJ8zGoQ3X5cRuMrOIWFf8g+xRvDY8Q6wU6+97caqWfUNnS1+Jq70K1s0bBF7tzqePdPZZCF0GDefBwBbb5VQa+4Cvt//gMxUgkDzOZQKBgQCRrjQ853qssJrC7vcUrqoBawEHH4awxUGSK0Vwd9qm+xXYyDG1Ug6xbJgsLIxf9SnKoEmZrPzucIflLlgrb8zo3Lh9A3b8Yn8igTa2PBlwceE8l25memzyDdKVE5cG3RZb/UhJxYqtScZgNItT1r6/i3phX94dtQ7BYeHiYiIl0QKBgQCCGN21FfQalMH2duGu7UQnZ03To0uDyn3zoaxxVK7M+9xB8bQ5rFq23ZOuGy1qYE7CitzGkCLf9goiJaNCowwUIKVsj+Joufxg1K9usyThr/OpWwQYNu1TOXpzBmKY1AnK+JVpUsRppc0BzpaPiDcnfi1Ch0ds0gVgPLUfflmX/A==";
        const PUB_B64: &str = "MIIBCgKCAQEAj3oMzGZftYx1TE9D1uvCv6nCGKmwZJDuqKFVJsbgyxatDSEJrrXkN9ETNOrcW86SXbQTv7wMTn3FAUPo5isIsRwtCVHFuo4sRX0zsBSiHXgcsyETaItYv2W64YZJyymd1NiEM+FcK6Mimy9phYOXTwwNaI9XCRuEDg1i6m3I54EZhMXTPK3pqvnOhxoiNk0tGpXYN/8BgSOQviMjnp4lY82hTf2dxgqqvbguyI/LKQ6BgWT6bJB/HoRS2+kbKMb1ViSiZgey0jZGm1l1Sw/mvqKlTvaMzJVdUeqmWeCFFe/pTUuAUKeFZWt0SCmo449mCsxiJfVFBMh/wN0jpZKq6wIDAQAB";
        let key = B64.decode(KEY_B64).unwrap();
        let pubk = B64.decode(PUB_B64).unwrap();

        // Form A: attributes in one order, self-closing inner.
        let xml_a = br#"<saml:R xmlns:saml="urn:s" b="2" a="1"><saml:Inner/></saml:R>"#;
        // Form B: same logical doc, attributes in different
        // order, expanded inner. After c14n both reduce to the
        // same byte sequence.
        let xml_b = br#"<saml:R xmlns:saml="urn:s" a="1" b="2"><saml:Inner></saml:Inner></saml:R>"#;

        let c_a = exc_c14n(xml_a).unwrap();
        let c_b = exc_c14n(xml_b).unwrap();
        assert_eq!(
            c_a,
            c_b,
            "c14n forms diverged: {} vs {}",
            std::str::from_utf8(&c_a).unwrap(),
            std::str::from_utf8(&c_b).unwrap()
        );

        let sig = sign_rsa_sha256(
            &SignedDocument {
                xml: xml_a,
                canonicalize_fn: Some(exc_c14n),
            },
            &key,
        )
        .unwrap();
        verify_signature(
            &SignedDocument {
                xml: xml_b,
                canonicalize_fn: Some(exc_c14n),
            },
            &sig,
            &pubk,
        )
        .unwrap();
    }

    #[test]
    fn rejects_garbage_input() {
        assert!(exc_c14n(b"<not xml>").is_err());
    }

    #[test]
    fn unicode_text_round_trips() {
        let out = exc_c14n("<a>héllo wörld 你好</a>".as_bytes()).unwrap();
        assert_eq!(out, "<a>héllo wörld 你好</a>".as_bytes());
    }
}
