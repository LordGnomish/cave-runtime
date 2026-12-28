// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What is signed is what is read (XML Signature section 4, SAML 2.0 Core
//! section 5.4).

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use cave_auth::saml::xml_signature::{TrustedKey, verify_document};
use rcgen::KeyPair;

use crate::document::{
    Assertion, Response, Signer, Signing, certificate, check, check_with, element, now, signer,
};

fn good() -> String {
    Response::with(Assertion::default().signed()).xml("")
}

fn refused(xml: &str) -> bool {
    check(xml).is_err()
}

#[test]
fn a_signed_assertion_is_read() {
    let subject = check(&good()).expect("accepted").subject;
    assert_eq!(subject.name_id, "alice");
    assert_eq!(subject.issuer, "https://idp.example.com");
    assert_eq!(subject.session_index.as_deref(), Some("s-1"));
    assert_eq!(subject.attributes["group"], ["staff"]);
}

#[test]
fn a_signed_response_is_read() {
    let assertion = Assertion::default();
    assert!(check(&Response::with(assertion.xml("")).signed()).is_ok());
    assert!(check(&Response::with(assertion.signed()).signed()).is_ok());
    // With both signatures, both have to be valid.
    let broken = assertion.signed().replace("alice", "bob");
    assert!(refused(&Response::with(broken).signed()));
    let outer_broken =
        Response::with(assertion.signed())
            .signed()
            .replacen("_request-1", "_request-2", 1);
    assert!(refused(&outer_broken));
}

#[test]
fn without_a_signature_nothing_is_read() {
    assert!(refused(
        &Response::with(Assertion::default().xml("")).xml("")
    ));
}

#[test]
fn every_part_of_the_signed_element_is_covered() {
    let xml = good();
    for (from, to) in [
        ("alice", "bob"),
        ("staff", "admin"),
        ("s-1", "s-2"),
        (">https://sp.example.com<", ">https://sp.example.com/<"),
        ("alice", "alice "),
        ("<saml:NameID>", r#"<saml:NameID Format="x">"#),
    ] {
        let start = xml.find("<saml:Assertion").expect("the assertion");
        let (head, tail) = xml.split_at(start);
        let changed = format!("{head}{}", tail.replacen(from, to, 1));
        assert_ne!(changed, xml);
        assert!(refused(&changed), "{from} -> {to}");
    }
}

#[test]
fn another_way_to_write_the_same_document_is_accepted() {
    let xml = good();
    for (from, to) in [
        ("<saml:NameID>", "<saml:NameID >"),
        ("</saml:NameID>", "</saml:NameID\n>"),
        ("alice", "&#97;lice"),
        ("alice", "<![CDATA[alice]]>"),
        ("alice", "al<!-- a comment -->ice"),
        (r#"Name="group""#, "Name='group'"),
        (
            "<saml:AuthnContext></saml:AuthnContext>",
            "<saml:AuthnContext/>",
        ),
        // Bound here and used nowhere: not visibly utilized.
        ("<saml:Subject>", r#"<saml:Subject xmlns:x="urn:x">"#),
    ] {
        let same = xml.replacen(from, to, 1);
        assert_ne!(same, xml);
        let subject = check(&same).unwrap_or_else(|e| panic!("{to}: {e}")).subject;
        assert_eq!(subject.name_id, "alice", "{to}");
    }
    let declared = format!("\u{feff}<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n{xml}\n");
    assert!(check(&declared).is_ok());
}

#[test]
fn the_name_is_the_whole_text_around_a_comment() {
    // The signature covers the text without the comment, so the text without
    // the comment is what is read.
    let name = "alice@example.com.example.org";
    let assertion = Assertion {
        subject: Assertion::default().subject.replace("alice", name),
        ..Assertion::default()
    };
    let xml = Response::with(assertion.signed()).xml("");
    let divided = xml.replace(name, "alice@example.com<!-- -->.example.org");
    assert_ne!(divided, xml);
    assert_eq!(check(&divided).expect("accepted").subject.name_id, name);
}

#[test]
fn the_signed_assertion_is_the_only_one() {
    let signed = Assertion::default().signed();
    let other = Assertion {
        id: "_assertion-2".into(),
        subject: Assertion::default().subject.replace("alice", "bob"),
        ..Assertion::default()
    };
    let same_id = Assertion {
        id: "_assertion-1".into(),
        ..other.clone()
    };
    let signature_start = signed.find("<ds:Signature").expect("a signature");
    let signature_end = signed.find("</ds:Signature>").expect("its end") + "</ds:Signature>".len();
    let signature = &signed[signature_start..signature_end];
    let original = Assertion::default().xml("");

    let within = |outer: &Assertion, signature: &str| {
        let object = format!("<ds:Object>{original}</ds:Object></ds:Signature>");
        outer.xml(&signature.replace("</ds:Signature>", &object))
    };
    for content in [
        // Next to each other, in both orders.
        format!("{signed}{}", other.xml("")),
        format!("{}{signed}", other.xml("")),
        format!("{}{signed}", same_id.xml("")),
        // The signature moved to the other one.
        other.xml(signature),
        same_id.xml(signature),
        format!("{}{original}", other.xml(signature)),
        // The signed one inside the other: as its content, in its
        // signature, in an element nobody reads.
        other.xml(&signed),
        within(&other, signature),
        within(&same_id, signature),
        format!("{}<x>{signed}</x>", other.xml("")),
        format!(
            "{}<samlp:Extensions>{signed}</samlp:Extensions>",
            other.xml("")
        ),
        format!("<samlp:Extensions>{signed}</samlp:Extensions>"),
    ] {
        assert!(
            refused(&Response::with(content.clone()).xml("")),
            "{content}"
        );
    }
}

#[test]
fn a_response_is_the_root_and_the_only_document() {
    let xml = good();
    assert!(refused(&format!("<x>{xml}</x>")));
    assert!(refused(&format!("{xml}{xml}")));
    assert!(refused(&format!("{xml}text")));
    assert!(refused(&xml[..xml.len() - 1]));
    assert!(refused(&xml.replace("</samlp:Response>", "")));
    assert!(refused(""));
    assert!(refused(&Assertion::default().signed()));
}

#[test]
fn the_names_are_the_ones_of_saml() {
    let xml = good();
    let protocol = "urn:oasis:names:tc:SAML:2.0:protocol";
    assert!(refused(&xml.replacen(protocol, "urn:example:protocol", 1)));
    // Another prefix for the same namespace, outside of what is signed.
    let renamed = xml
        .replace("samlp:", "p:")
        .replace("xmlns:samlp", "xmlns:p");
    assert!(check(&renamed).is_ok());
}

#[test]
fn a_reference_names_the_element_the_signature_is_in() {
    let signed = |signing: Signing| {
        Response::with(Assertion::default().signed_with(signer(), &signing)).xml("")
    };
    assert!(check(&signed(Signing::default())).is_ok());
    for reference in ["", "#", "#_response-1", "_assertion-1", "#xpointer(/)"] {
        let signing = Signing {
            reference: Some(reference.into()),
            ..Signing::default()
        };
        assert!(refused(&signed(signing)), "{reference:?}");
    }
}

#[test]
fn an_id_is_there_once() {
    let xml = good();
    for name in ["ID", "Id", "id", "xml:id"] {
        let second = format!(r#"<samlp:Extensions><x {name}="_assertion-1"/></samlp:Extensions>"#);
        let twice = xml.replacen("<samlp:Status>", &format!("{second}<samlp:Status>"), 1);
        assert!(refused(&twice), "{name}");
    }
}

#[test]
fn the_methods_are_the_ones_that_are_supported() {
    let exclusive = "http://www.w3.org/2001/10/xml-exc-c14n#";
    let enveloped = "http://www.w3.org/2000/09/xmldsig#enveloped-signature";
    let refused = |change: &dyn Fn(&mut Signing)| {
        let mut signing = Signing::default();
        change(&mut signing);
        let assertion = Assertion::default().signed_with(signer(), &signing);
        check(&Response::with(assertion).xml("")).is_err()
    };
    assert!(!refused(&|_| {}));
    for canonicalization in [
        "http://www.w3.org/TR/2001/REC-xml-c14n-20010315",
        "http://www.w3.org/2001/10/xml-exc-c14n#WithComments",
        "",
    ] {
        assert!(refused(&|it| it.canonicalization = canonicalization.into()));
        assert!(refused(
            &|it| it.transforms = vec![enveloped.into(), canonicalization.into()]
        ));
    }
    for transforms in [
        vec![],
        vec![exclusive],
        vec![enveloped],
        vec![exclusive, enveloped],
        vec![enveloped, exclusive, exclusive],
        vec![enveloped, "http://www.w3.org/TR/1999/REC-xslt-19991116"],
        vec![enveloped, "http://www.w3.org/TR/1999/REC-xpath-19991116"],
    ] {
        assert!(
            refused(&|it| it.transforms = transforms.iter().map(|&t| t.into()).collect()),
            "{transforms:?}"
        );
    }
    let sha1 = "http://www.w3.org/2000/09/xmldsig#sha1";
    assert!(refused(&|it| it.digest_method = sha1.into()));
    for method in [
        "http://www.w3.org/2000/09/xmldsig#hmac-sha1",
        "http://www.w3.org/2001/04/xmldsig-more#hmac-sha256",
        "http://www.w3.org/2000/09/xmldsig#rsa-sha1",
        "http://www.w3.org/2001/04/xmldsig-more#rsa-sha256",
        "http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha512",
        "",
    ] {
        assert!(
            refused(&|it| it.signature_method = Some(method.into())),
            "{method}"
        );
    }
    // An Object can hold anything and is not covered.
    assert!(refused(&|it| it.behind = "<ds:Object></ds:Object>".into()));
}

#[test]
fn a_signature_has_each_of_its_parts_once() {
    let xml = good();
    let between = |open: &str, close: &str| {
        let start = xml.find(open).expect("the start");
        let end = xml[start..].find(close).expect("the end") + start + close.len();
        xml[start..end].to_owned()
    };
    for part in [
        between("<ds:SignatureValue>", "</ds:SignatureValue>"),
        between("<ds:SignedInfo>", "</ds:SignedInfo>"),
        between("<ds:Reference ", "</ds:Reference>"),
        between("<ds:DigestValue>", "</ds:DigestValue>"),
        between("<ds:Signature ", "</ds:Signature>"),
    ] {
        assert!(refused(&xml.replacen(&part, &format!("{part}{part}"), 1)));
        assert!(refused(&xml.replacen(&part, "", 1)));
    }
}

#[test]
fn the_key_is_one_of_the_provider_and_not_the_one_in_the_document() {
    // KeyInfo is a hint (XML Signature section 4.5), and no more than that.
    let other = Signer::ecdsa();
    let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).expect("a key");
    let info = format!(
        "<ds:KeyInfo><ds:X509Data><ds:X509Certificate>{}</ds:X509Certificate></ds:X509Data></ds:KeyInfo>",
        STANDARD.encode(certificate(&key, 2100))
    );
    let signing = Signing {
        behind: info,
        ..Signing::default()
    };
    let by = |signer: &Signer| {
        Response::with(Assertion::default().signed_with(signer, &signing)).xml("")
    };
    assert!(check(&by(signer())).is_ok());
    assert!(refused(&by(&other)));
    // During a change of keys there are two.
    let both = [other.trusted(), signer().trusted()];
    assert!(check_with(&by(signer()), &both, Some("_request-1")).is_ok());
    assert!(check_with(&by(&other), &both, Some("_request-1")).is_ok());
    assert!(check_with(&by(signer()), &[], Some("_request-1")).is_err());
}

#[test]
fn an_rsa_key_verifies_rsa_signatures() {
    let rsa = Signer::rsa(2048);
    let xml = Response::with(Assertion::default().signed_with(&rsa, &Signing::default())).xml("");
    let request = Some("_request-1");
    assert!(check_with(&xml, &[rsa.trusted()], request).is_ok());
    assert!(check_with(&xml, &[signer().trusted()], request).is_err());
}

#[test]
fn a_certificate_is_valid_now_and_has_a_supported_key() {
    let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).expect("a key");
    assert!(TrustedKey::from_certificate(&certificate(&key, 2100), now()).is_ok());
    assert!(TrustedKey::from_certificate(&certificate(&key, 2020), now()).is_err());
    let longer = [certificate(&key, 2100), vec![0]].concat();
    assert!(TrustedKey::from_certificate(&longer, now()).is_err());
    let ed25519 = KeyPair::generate_for(&rcgen::PKCS_ED25519).expect("a key");
    assert!(TrustedKey::from_certificate(&certificate(&ed25519, 2100), now()).is_err());

    // As it stands in metadata: base64 with line breaks.
    let text = STANDARD.encode(certificate(&key, 2100));
    let lines = format!("\n  {}\n  {}\n", &text[..64], &text[64..]);
    assert!(TrustedKey::from_certificate_base64(&lines, now()).is_ok());
}

#[test]
fn a_document_has_no_type_declaration_and_no_unknown_entity() {
    let xml = good();
    for prefix in [
        "<!DOCTYPE x>",
        r#"<!DOCTYPE x [<!ENTITY e "alice">]>"#,
        r#"<!DOCTYPE x SYSTEM "file:///etc/hostname">"#,
        r#"<?xml version="1.0" encoding="UTF-16"?>"#,
        r#"<?xml version="1.0" encoding="ISO-8859-1"?>"#,
    ] {
        assert!(refused(&format!("{prefix}{xml}")), "{prefix}");
    }
    assert!(refused(&xml.replacen("staff", "&e;", 1)));
    let bad_character = Assertion {
        issuer: element("Issuer", "https://idp.example.com&#1;"),
        ..Assertion::default()
    };
    assert!(refused(&Response::with(bad_character.signed()).xml("")));
}

#[test]
fn a_document_has_a_limited_size_and_depth() {
    let deep = |levels: usize| {
        let nested = format!("{}{}", "<x>".repeat(levels), "</x>".repeat(levels));
        let xml = good();
        let extended = format!("<samlp:Extensions>{nested}</samlp:Extensions><samlp:Status>");
        xml.replacen("<samlp:Status>", &extended, 1)
    };
    assert!(check(&deep(10)).is_ok());
    assert!(refused(&deep(100_000)));
    let padding = " ".repeat(3 * 1024 * 1024);
    assert!(refused(&format!("{}{padding}", good())));
}

#[test]
fn a_document_is_returned_as_it_was_signed() {
    let keys = [signer().trusted()];
    let assertion = Assertion::default();
    let divided = assertion.signed().replacen("alice", "al<!-- -->ice", 1);
    let read = verify_document(divided.as_bytes(), &keys).expect("a signed document");
    assert_eq!(String::from_utf8(read).expect("text"), assertion.xml(""));
    assert!(verify_document(assertion.xml("").as_bytes(), &keys).is_err());
    let other = assertion.signed().replacen("alice", "bob", 1);
    assert!(verify_document(other.as_bytes(), &keys).is_err());
}
