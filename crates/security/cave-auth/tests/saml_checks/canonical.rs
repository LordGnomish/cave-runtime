// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Exclusive XML Canonicalization 1.0, through
//! `canonicalization::exc_c14n` for namespaces and through the signature of
//! a document for the rest.

use cave_auth::saml::SamlError;
use cave_auth::saml::canonicalization::exc_c14n;
use cave_auth::saml::xml_signature::verify_document;

use crate::document::{Signing, signer};

fn canonical(xml: &str) -> String {
    String::from_utf8(exc_c14n(xml.as_bytes()).expect("a canonical form")).expect("text")
}

#[test]
fn a_prefix_is_declared_where_it_is_first_used() {
    assert_eq!(
        canonical(r#"<a xmlns:n="urn:n"><n:b><n:c/></n:b><n:b/></a>"#),
        r#"<a><n:b xmlns:n="urn:n"><n:c></n:c></n:b><n:b xmlns:n="urn:n"></n:b></a>"#
    );
    assert_eq!(
        canonical(r#"<a xmlns:n="urn:n"><b n:x="1"/></a>"#),
        r#"<a><b xmlns:n="urn:n" n:x="1"></b></a>"#
    );
}

#[test]
fn two_namespaces_have_two_canonical_forms() {
    let of = |name: &str| canonical(&format!(r#"<a xmlns:n="{name}"><n:b/></a>"#));
    assert_ne!(of("urn:one"), of("urn:two"));
}

#[test]
fn a_default_namespace_is_taken_away_where_it_ends() {
    assert_eq!(
        canonical(r#"<a xmlns="urn:a"><b xmlns=""><c/></b></a>"#),
        r#"<a xmlns="urn:a"><b xmlns=""><c></c></b></a>"#
    );
    assert_eq!(canonical(r#"<a xmlns=""><b/></a>"#), "<a><b></b></a>");
}

#[test]
fn a_prefix_that_is_not_bound_is_an_error() {
    assert!(exc_c14n(b"<n:a/>").is_err());
    assert!(exc_c14n(br#"<a n:x="1"/>"#).is_err());
}

/// Whether a document `<r ID="i">…</r>` with `content` has the canonical
/// form with `expected` in its place: a signature for that form is valid for
/// the document.
fn has_canonical_form(content: &str, expected: &str) -> bool {
    let document = |start: &str, content: &str, signature: &str| {
        format!("<r {start}>{signature}{content}</r>")
    };
    let signature = Signing::default().element(signer(), "i", &document(r#"ID="i""#, expected, ""));
    let namespaces = r#"xmlns:n="urn:n" xmlns:z="urn:a" xmlns:a="urn:z" ID="i""#;
    let sent = document(namespaces, content, &signature);
    verify_document(sent.as_bytes(), &[signer().trusted()]).is_ok()
}

#[test]
fn the_characters_of_a_document_have_one_form() {
    for (content, expected) in [
        ("&lt;&gt;&amp;&quot;&apos;", "&lt;&gt;&amp;\"'"),
        ("<![CDATA[<&>]]>", "&lt;&amp;&gt;"),
        ("a\r\nb\rc", "a\nb\nc"),
        ("a&#13;b", "a&#xD;b"),
        ("\u{e4}&#xe4;", "\u{e4}\u{e4}"),
        (" <!-- no --> ", "  "),
        ("<b x='\"'/>", "<b x=\"&quot;\"></b>"),
        ("<b x='&lt;&gt;&amp;'/>", "<b x=\"&lt;>&amp;\"></b>"),
        ("<b x='1\n2\t3'/>", "<b x=\"1 2 3\"></b>"),
        ("<b x='&#10;&#9;&#13;'/>", "<b x=\"&#xA;&#x9;&#xD;\"></b>"),
        ("<b  y = '1'\n x = '2' />", "<b x=\"2\" y=\"1\"></b>"),
    ] {
        assert!(has_canonical_form(content, expected), "{content:?}");
    }
    assert!(!has_canonical_form("a", "b"));
}

#[test]
fn attributes_are_ordered_by_namespace_and_name() {
    // The names of the namespaces decide, not the prefixes: z is urn:a, a is
    // urn:z.
    assert!(has_canonical_form(
        r#"<b a:p="1" z:q="2" y="3" x="4"/>"#,
        r#"<b xmlns:a="urn:z" xmlns:z="urn:a" x="4" y="3" z:q="2" a:p="1"></b>"#,
    ));
}

#[test]
fn a_processing_instruction_is_not_supported() {
    assert!(!has_canonical_form("<?p d?>", ""));
    assert!(!has_canonical_form("<?p d?>", "<?p d?>"));
}

/// Whether the parser takes `xml`, which is not signed.
fn is_read(xml: &str) -> bool {
    match verify_document(xml.as_bytes(), &[]) {
        Err(SamlError::InvalidSignature(_)) => true,
        Err(SamlError::Parse(_)) => false,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_document_has_limits() {
    let list =
        |count: usize, item: &dyn Fn(usize) -> String| -> String { (0..count).map(item).collect() };
    let declare = |n: usize| format!(r#" xmlns:n{n}="urn:{n}""#);
    // Declarations in scope of one element, on it or around it.
    assert!(is_read(&format!("<a{}/>", list(64, &declare))));
    assert!(!is_read(&format!("<a{}/>", list(65, &declare))));
    let inside = |count| format!("<a{}><b{}/></a>", list(40, &declare), list(count, &declare));
    assert!(is_read(&inside(24)));
    assert!(!is_read(&inside(25)));
    // Attributes of one element.
    let attribute = |n: usize| format!(r#" x{n}="""#);
    assert!(is_read(&format!("<a{}/>", list(256, &attribute))));
    assert!(!is_read(&format!("<a{}/>", list(257, &attribute))));
    // Elements and attributes of the document.
    let element = |_: usize| "<b x=\"\"/>".to_owned();
    assert!(is_read(&format!("<a>{}</a>", list(24_000, &element))));
    assert!(!is_read(&format!("<a>{}</a>", list(25_000, &element))));
}

#[test]
fn a_canonical_form_has_a_limit() {
    // Each of the elements declares the prefix anew in the canonical form.
    let name = "n".repeat(20_000);
    let content = |count: usize| "<n:b></n:b>".repeat(count);
    let document = |count: usize, signature: &str| {
        format!(
            r#"<r xmlns:n="{name}" ID="i">{signature}{}</r>"#,
            content(count)
        )
    };
    let read = |count: usize| {
        let form = format!(
            r#"<r ID="i">{}</r>"#,
            content(count).replace("<n:b>", &format!(r#"<n:b xmlns:n="{name}">"#))
        );
        let signature = Signing::default().element(signer(), "i", &form);
        let sent = document(count, &signature);
        verify_document(sent.as_bytes(), &[signer().trusted()]).is_ok()
    };
    assert!(read(10));
    assert!(!read(500));
}

#[test]
fn an_element_has_an_attribute_once() {
    // The same name through two prefixes.
    let twice = r#"<b xmlns:m="urn:n" m:x="1" n:x="1"/>"#;
    let form = r#"<b xmlns:m="urn:n" xmlns:n="urn:n" m:x="1" n:x="1"></b>"#;
    assert!(!has_canonical_form(twice, form));
}
