// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Element-by-element walk of a document, with namespaces, for the
//! quick-xml event parsers in `saml`.
//!
//! A reader that takes a value from "the element `Issuer`" has to know
//! two more things about an element of that name: which namespace the
//! name is in, and where in the document the element is. [`ElementWalk`]
//! hands a document out as the start tags and the ends of its elements.
//! A start tag comes as an [`Element`]: the namespace name of the
//! element, its local name and its attributes. The reader keeps the
//! path of the elements it is in and decides at every start tag what
//! the element is at that place:
//!
//! * an element whose child elements it reads: it goes on with
//!   [`ElementWalk::step`], which returns the children and then
//!   [`Step::Close`];
//! * an element with one text value: [`ElementWalk::text`], which is
//!   [`ElementText::read`];
//! * anything else: [`ElementWalk::skip`], which passes over the element
//!   and everything in it.
//!
//! ## Names
//!
//! A namespace declaration (`xmlns="…"`, `xmlns:p="…"`) is in scope from
//! the start tag that carries it to the end of that element, and a
//! declaration on an inner element replaces one of an outer element for
//! the same prefix, as Namespaces in XML 1.0 has it. The namespace name is
//! the value of the declaration with its references resolved, like any
//! attribute value the readers use and like the canonical form writes
//! it. An empty namespace name takes the binding away.
//!
//! * An element without a prefix is in the default namespace, or in no
//!   namespace if none is declared.
//! * A prefix has to be bound: an element or an attribute with a prefix
//!   that no declaration in scope binds is a parse error, and so is an
//!   empty prefix (`<:a>`).
//! * `xml` is bound to its namespace without a declaration. A
//!   declaration that binds `xml` to another name, binds `xmlns`, or has
//!   nothing behind `xmlns:` is a parse error.
//! * [`Element::attribute`] finds the attributes without a prefix. A
//!   namespace declaration is not an attribute, and an attribute with a
//!   prefix is in the namespace of that prefix: neither is ever the
//!   attribute `ID`, `Value`, … of an element.
//!
//! ## What is read and what is not
//!
//! Everything the walk passes has to be readable, whether a reader uses
//! it or not: on every start tag of the document an attribute that
//! cannot be read or decoded is a parse error, and so are a malformed
//! reference in text, text or a CDATA section that is not UTF-8, a
//! document type declaration and an error of the tokenizer. That holds
//! between the elements and inside an element that is skipped.
//!
//! Names are resolved on the start tags the walk hands out. Inside an
//! element that is skipped the walk follows the tags to find its end
//! and does not interpret them: prefixes and namespace declarations
//! there are not checked.
//!
//! A document that ends inside an element ends the walk there, like
//! [`ElementText::read`] ends a value.

use std::collections::HashMap;

use quick_xml::events::{BytesStart, Event};
use quick_xml::name::{Prefix, PrefixDeclaration, QName};
use quick_xml::reader::Reader;

use super::xml_text::{
    DOCTYPE_NOT_ALLOWED, ElementText, TextRun, attr_value, decode, tag_attributes, unescape_text,
};

/// The namespace name the prefix `xml` stands for in every document.
const XML_NAMESPACE: &str = "http://www.w3.org/XML/1998/namespace";

/// The start tag of an element, or an empty-element tag.
pub(crate) struct Element {
    namespace: Option<String>,
    local_name: Vec<u8>,
    /// The attributes without a prefix, decoded, in document order.
    attributes: Vec<(Vec<u8>, String)>,
}

impl Element {
    /// The namespace name and the local name of the element. The
    /// namespace name is `None` for an element in no namespace.
    pub(crate) fn name(&self) -> (Option<&str>, &[u8]) {
        (self.namespace.as_deref(), &self.local_name)
    }

    /// The value of the attribute `name`, which has no prefix: decoded,
    /// with its references resolved and its whitespace as written.
    pub(crate) fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(key, _)| key == name.as_bytes())
            .map(|(_, value)| value.as_str())
    }
}

/// What [`ElementWalk::step`] found next.
pub(crate) enum Step {
    /// The start tag of an element, or an empty-element tag.
    Open(Element),
    /// The end of the innermost element that was opened and neither
    /// read as text nor skipped. An empty-element tag ends right behind
    /// its [`Step::Open`].
    Close,
    /// The end of the document.
    End,
}

/// A document, handed out element by element.
pub(crate) struct ElementWalk<'a> {
    reader: Reader<&'a [u8]>,
    /// The text between two tags. It is not a value of any reader.
    text: TextRun,
    element_text: ElementText,
    buf: Vec<u8>,
    namespaces: Namespaces,
    /// The element of the last [`Step::Open`], until the caller goes on,
    /// reads it as text or skips it: whether it has content, that is,
    /// was written with a start tag and not as an empty-element tag.
    opened: Option<bool>,
}

impl<'a> ElementWalk<'a> {
    /// Starts in front of the root element of `document`.
    pub(crate) fn new(document: &'a [u8]) -> Self {
        let mut reader = Reader::from_reader(document);
        let text = TextRun::for_reader(reader.config_mut(), true);
        let element_text = ElementText::for_reader(reader.config_mut());
        Self {
            reader,
            text,
            element_text,
            buf: Vec::new(),
            namespaces: Namespaces::default(),
            opened: None,
        }
    }

    /// Goes on to the next start tag, to the end of the element the
    /// walk is in, or to the end of the document. After a
    /// [`Step::Open`] this enters that element: its child elements come
    /// next, then its [`Step::Close`].
    ///
    /// The error is the text for the parse error of the calling parser,
    /// here and in [`Self::text`] and [`Self::skip`].
    pub(crate) fn step(&mut self) -> Result<Step, String> {
        match self.opened.take() {
            // An empty-element tag: the element ends where it starts.
            Some(false) => {
                self.namespaces.close();
                Ok(Step::Close)
            }
            Some(true) | None => self.advance(0),
        }
    }

    /// Reads the element of the last [`Step::Open`] as one text value,
    /// see [`ElementText::read`], and leaves it. An empty-element tag has
    /// no value.
    pub(crate) fn text(&mut self) -> Result<Option<String>, String> {
        let Some(has_content) = self.opened.take() else {
            return Ok(None);
        };
        let value = if has_content {
            self.element_text.read(&mut self.reader)?
        } else {
            None
        };
        self.namespaces.close();
        Ok(value)
    }

    /// Passes over the element of the last [`Step::Open`] and everything
    /// in it.
    pub(crate) fn skip(&mut self) -> Result<(), String> {
        match self.opened.take() {
            // Up to the end tag of the element, or the end of the
            // document.
            Some(true) => self.advance(1).map(|_| ()),
            Some(false) => {
                self.namespaces.close();
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// Reads on to the next tag the walk hands out. `skipping` counts
    /// the open elements that are passed over on the way: the one being
    /// skipped and the ones in it.
    fn advance(&mut self, mut skipping: usize) -> Result<Step, String> {
        loop {
            self.buf.clear();
            let event = self.reader.read_event_into(&mut self.buf);
            if event.as_ref().is_ok_and(|event| self.text.absorb(event)) {
                continue;
            }
            // Text between tags is not used, but a malformed reference
            // in it is an error.
            if let Some(raw) = self.text.take() {
                unescape_text(&raw).map_err(|err| err.to_string())?;
            }
            match event {
                Err(err) => return Err(format!("xml: {err}")),
                Ok(Event::DocType(_)) => return Err(format!("xml: {DOCTYPE_NOT_ALLOWED}")),
                Ok(Event::Eof) => return Ok(Step::End),
                Ok(Event::Start(start)) if skipping > 0 => {
                    readable_attributes(&start)?;
                    skipping += 1;
                }
                Ok(Event::Empty(start)) if skipping > 0 => readable_attributes(&start)?,
                Ok(Event::End(_)) if skipping > 1 => skipping -= 1,
                Ok(Event::Start(start)) => {
                    let element = self.namespaces.open(&start)?;
                    self.opened = Some(true);
                    return Ok(Step::Open(element));
                }
                Ok(Event::Empty(start)) => {
                    let element = self.namespaces.open(&start)?;
                    self.opened = Some(false);
                    return Ok(Step::Open(element));
                }
                Ok(Event::End(_)) => {
                    self.namespaces.close();
                    return Ok(Step::Close);
                }
                Ok(Event::CData(content)) => {
                    // Not used either, and decoded like text.
                    decode(&content).map_err(|err| err.to_string())?;
                }
                Ok(_) => {
                    // Comments and processing instructions.
                }
            }
        }
    }
}

/// Reads the attributes of a start tag inside an element that is
/// skipped. They are not used; one that cannot be read or decoded is an
/// error like on every other start tag.
fn readable_attributes(start: &BytesStart<'_>) -> Result<(), String> {
    for attribute in tag_attributes(start) {
        attr_value(&attribute?).map_err(|err| err.to_string())?;
    }
    Ok(())
}

/// The namespace declarations in scope.
#[derive(Default)]
struct Namespaces {
    /// For every prefix declared on an open element, the namespace names
    /// of its declarations, outermost first. The default namespace has
    /// the empty prefix.
    bound: HashMap<Vec<u8>, Vec<String>>,
    /// The prefix of every declaration on an open element, outermost
    /// first.
    declared: Vec<Vec<u8>>,
    /// For every open element, the length of `declared` in front of its
    /// start tag.
    marks: Vec<usize>,
}

impl Namespaces {
    /// Opens the scope of the element with the start tag `start` and
    /// resolves the names on that tag.
    fn open(&mut self, start: &BytesStart<'_>) -> Result<Element, String> {
        self.marks.push(self.declared.len());
        let mut attributes = Vec::new();
        let mut with_prefix = Vec::new();
        for attribute in tag_attributes(start) {
            let attribute = attribute?;
            let value = attr_value(&attribute)
                .map_err(|err| err.to_string())?
                .into_owned();
            let key = attribute.key;
            match key.as_namespace_binding() {
                Some(PrefixDeclaration::Default) => self.bind(Vec::new(), value),
                Some(PrefixDeclaration::Named(prefix)) => self.declare(prefix, value)?,
                None if key.prefix().is_some() => with_prefix.push(key),
                None => attributes.push((key.as_ref().to_vec(), value)),
            }
        }
        // The declarations of a start tag are in scope for every name
        // on it, also for one in front of them.
        for key in with_prefix {
            self.namespace_of_prefix(key, "attribute")?;
        }
        let name = start.name();
        let namespace = match name.prefix() {
            Some(_) => Some(self.namespace_of_prefix(name, "element")?),
            None => self.lookup(b""),
        };
        Ok(Element {
            namespace: namespace.map(str::to_owned),
            local_name: name.local_name().as_ref().to_vec(),
            attributes,
        })
    }

    /// Closes the scope of the innermost open element.
    fn close(&mut self) {
        if let Some(len) = self.marks.pop() {
            for prefix in self.declared.drain(len..) {
                if let Some(names) = self.bound.get_mut(&prefix) {
                    names.pop();
                    if names.is_empty() {
                        self.bound.remove(&prefix);
                    }
                }
            }
        }
    }

    /// Puts a declaration in scope.
    fn bind(&mut self, prefix: Vec<u8>, name: String) {
        self.bound.entry(prefix.clone()).or_default().push(name);
        self.declared.push(prefix);
    }

    /// Adds the declaration `xmlns:prefix="name"`.
    fn declare(&mut self, prefix: &[u8], name: String) -> Result<(), String> {
        let allowed = match prefix {
            b"" | b"xmlns" => false,
            b"xml" => name == XML_NAMESPACE,
            _ => true,
        };
        if !allowed {
            return Err(format!(
                "xml: the namespace declaration xmlns:{} is not allowed",
                String::from_utf8_lossy(prefix)
            ));
        }
        self.bind(prefix.to_vec(), name);
        Ok(())
    }

    /// The namespace name `prefix` is bound to; for the empty prefix,
    /// the default namespace.
    fn lookup(&self, prefix: &[u8]) -> Option<&str> {
        match self.bound.get(prefix).and_then(|names| names.last()) {
            // An empty namespace name takes the binding away.
            Some(name) => (!name.is_empty()).then_some(name.as_str()),
            None => (prefix == b"xml").then_some(XML_NAMESPACE),
        }
    }

    /// The namespace name the prefix of `name` is bound to. `kind` says
    /// what `name` is the name of, for the error text.
    fn namespace_of_prefix(&self, name: QName<'_>, kind: &str) -> Result<&str, String> {
        name.prefix()
            .map(Prefix::into_inner)
            // The empty prefix is no prefix: `lookup` would return the
            // default namespace for it.
            .filter(|prefix| !prefix.is_empty())
            .and_then(|prefix| self.lookup(prefix))
            .ok_or_else(|| {
                format!(
                    "xml: the prefix of {kind} {} is not bound to a namespace",
                    String::from_utf8_lossy(name.as_ref())
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Walks `xml`, entering every element, and writes each step down:
    /// `{namespace}local` for a start tag, `/` for an end.
    fn steps(xml: &str) -> Result<Vec<String>, String> {
        let mut walk = ElementWalk::new(xml.as_bytes());
        let mut steps = Vec::new();
        loop {
            match walk.step()? {
                Step::Open(element) => steps.push(written(&element)),
                Step::Close => steps.push("/".to_string()),
                Step::End => return Ok(steps),
            }
        }
    }

    fn written(element: &Element) -> String {
        let (namespace, local_name) = element.name();
        format!(
            "{{{}}}{}",
            namespace.unwrap_or(""),
            String::from_utf8_lossy(local_name)
        )
    }

    /// The first element of `xml`.
    fn first(xml: &str) -> Result<Element, String> {
        match ElementWalk::new(xml.as_bytes()).step()? {
            Step::Open(element) => Ok(element),
            _ => panic!("no element in {xml}"),
        }
    }

    /// Walks `xml`, entering the root and skipping its children.
    fn skipping_children(xml: &[u8]) -> Result<(), String> {
        let mut walk = ElementWalk::new(xml);
        let mut in_root = false;
        loop {
            match walk.step()? {
                Step::Open(_) if !in_root => in_root = true,
                Step::Open(_) => walk.skip()?,
                Step::Close => in_root = false,
                Step::End => return Ok(()),
            }
        }
    }

    #[test]
    fn an_element_is_a_start_and_an_end_also_as_an_empty_element_tag() {
        assert_eq!(
            steps("<a><b/><c></c><d>text</d></a>").unwrap(),
            ["{}a", "{}b", "/", "{}c", "/", "{}d", "/", "/"]
        );
        // The end of the document is found again and again.
        let mut walk = ElementWalk::new(b"<a/>");
        assert!(matches!(walk.step(), Ok(Step::Open(_))));
        assert!(matches!(walk.step(), Ok(Step::Close)));
        assert!(matches!(walk.step(), Ok(Step::End)));
        assert!(matches!(walk.step(), Ok(Step::End)));
    }

    #[test]
    fn a_name_is_resolved_with_the_declarations_in_scope() {
        let xml = concat!(
            r#"<a xmlns="urn:d" xmlns:p="urn:p">"#,
            "<b/>",
            "<p:c>",
            r#"<d xmlns="urn:e"><e/></d>"#,
            r#"<p:f xmlns:p="urn:q"><p:g/></p:f>"#,
            r#"<h xmlns=""><i/></h>"#,
            "<j/>",
            "</p:c>",
            "<p:k/>",
            "</a>",
        );
        assert_eq!(
            steps(xml).unwrap(),
            [
                "{urn:d}a", "{urn:d}b", "/", "{urn:p}c", "{urn:e}d", "{urn:e}e", "/", "/",
                "{urn:q}f", "{urn:q}g", "/", "/", "{}h", "{}i", "/", "/", "{urn:d}j", "/", "/",
                "{urn:p}k", "/", "/",
            ]
        );
    }

    #[test]
    fn a_declaration_applies_to_the_tag_that_carries_it() {
        // Also to names in front of it on the same tag.
        assert_eq!(
            steps(r#"<p:a p:x="1" xmlns:p="urn:p"/>"#).unwrap(),
            ["{urn:p}a", "/"]
        );
        // A namespace name is the decoded value of the declaration.
        assert_eq!(
            steps(r#"<p:a xmlns:p="urn:&#112;&amp;"/>"#).unwrap(),
            ["{urn:p&}a", "/"]
        );
    }

    #[test]
    fn a_prefix_has_to_be_bound() {
        for xml in [
            "<p:a/>",
            r#"<a p:x="1"/>"#,
            // Declared on an element that has ended, and on a child.
            r#"<a><b xmlns:p="urn:p"/><p:c/></a>"#,
            r#"<p:a><b xmlns:p="urn:p"/></p:a>"#,
            // Taken away again.
            r#"<a xmlns:p="urn:p"><b xmlns:p=""><p:c/></b></a>"#,
            // The empty prefix is not the default namespace.
            r#"<:a xmlns="urn:d"/>"#,
            r#"<a :x="1" xmlns="urn:d"/>"#,
            // `xmlns` is not a prefix for names.
            "<xmlns:a/>",
        ] {
            let error = steps(xml).expect_err(xml);
            assert!(
                error.starts_with("xml: the prefix of ")
                    && error.ends_with(" is not bound to a namespace"),
                "{xml}: {error}"
            );
        }
        assert_eq!(
            steps("<p:a/>").unwrap_err(),
            "xml: the prefix of element p:a is not bound to a namespace"
        );
        assert_eq!(
            steps(r#"<a p:x="1"/>"#).unwrap_err(),
            "xml: the prefix of attribute p:x is not bound to a namespace"
        );
    }

    #[test]
    fn the_reserved_prefixes_cannot_be_declared() {
        assert_eq!(
            steps(r#"<xml:a xml:lang="en"/>"#).unwrap(),
            ["{http://www.w3.org/XML/1998/namespace}a", "/"]
        );
        assert_eq!(
            steps(r#"<xml:a xmlns:xml="http://www.w3.org/XML/1998/namespace"/>"#).unwrap(),
            ["{http://www.w3.org/XML/1998/namespace}a", "/"]
        );
        for (xml, declaration) in [
            (r#"<a xmlns:xml="urn:p"/>"#, "xmlns:xml"),
            (r#"<a xmlns:xml=""/>"#, "xmlns:xml"),
            (r#"<a xmlns:xmlns="urn:p"/>"#, "xmlns:xmlns"),
            (
                r#"<a xmlns:xmlns="http://www.w3.org/2000/xmlns/"/>"#,
                "xmlns:xmlns",
            ),
            (r#"<a xmlns:="urn:p"/>"#, "xmlns:"),
        ] {
            assert_eq!(
                steps(xml).expect_err(xml),
                format!("xml: the namespace declaration {declaration} is not allowed")
            );
        }
    }

    #[test]
    fn attributes_are_the_ones_without_a_prefix() {
        let element = first(concat!(
            r#"<p:a xmlns:p="urn:p" xmlns="urn:d" xmlns:ID="urn:i""#,
            " ID=\"x&amp;y&#x20;\tz\n\" p:ID=\"other\" Value='v'/>",
        ))
        .unwrap();
        assert_eq!(element.attribute("ID"), Some("x&y \tz\n"));
        assert_eq!(element.attribute("Value"), Some("v"));
        for name in ["xmlns", "xmlns:p", "xmlns:ID", "p:ID", "p", "id"] {
            assert_eq!(element.attribute(name), None, "{name}");
        }
    }

    #[test]
    fn an_attribute_that_cannot_be_read_is_an_error_on_every_start_tag() {
        /// The error for `xml` as the root, and for `xml` inside an
        /// element that is skipped, written with and without content.
        fn errors(xml: &str) -> [String; 3] {
            assert!(xml.ends_with("/>"), "{xml}");
            let with_content = format!("{}></a>", xml.trim_end_matches("/>"));
            [
                steps(xml).expect_err(xml),
                skipping_children(format!("<r><s>{xml}</s></r>").as_bytes()).expect_err(xml),
                skipping_children(format!("<r><s>{with_content}</s></r>").as_bytes())
                    .expect_err(xml),
            ]
        }

        for xml in [
            r#"<a x="1" x="2"/>"#,
            r#"<a x="1" y/>"#,
            "<a x=1/>",
            r#"<a xmlns:p="urn:p" xmlns:p="urn:q"/>"#,
        ] {
            for error in errors(xml) {
                assert!(error.starts_with("xml: "), "{xml}: {error}");
            }
        }
        // A malformed reference, also in a declaration and in an
        // attribute with a prefix.
        for xml in [
            r#"<a x="a & b"/>"#,
            r#"<a x="&bogus;"/>"#,
            r#"<a xmlns:p="a & b"/>"#,
            r#"<a xmlns:p="urn:p" p:x="a & b"/>"#,
        ] {
            for error in errors(xml) {
                assert!(!error.starts_with("xml: "), "{xml}: {error}");
            }
        }
        // A value that is not UTF-8.
        for xml in [
            &b"<a x=\"\xff\"/>"[..],
            b"<r><s><a x=\"\xff\"/></s></r>",
            b"<r><s><a x=\"\xff\"></a></s></r>",
        ] {
            assert!(skipping_children(xml).is_err(), "{xml:?}");
        }
    }

    #[test]
    fn text_reads_the_value_of_an_element_and_leaves_it() {
        let mut walk = ElementWalk::new(
            br#"<a><b xmlns:p="urn:p"> x<!-- c --><![CDATA[&]]>y </b><c/><p:d/></a>"#,
        );
        assert!(matches!(walk.step(), Ok(Step::Open(_))));
        assert!(matches!(walk.step(), Ok(Step::Open(_))));
        assert_eq!(walk.text(), Ok(Some("x&y".to_string())));
        // An empty-element tag has no value, and no end to wait for.
        assert!(matches!(walk.step(), Ok(Step::Open(_))));
        assert_eq!(walk.text(), Ok(None));
        // The declaration on `b` ended with `b`.
        assert_eq!(
            walk.step().map(|_| ()).unwrap_err(),
            "xml: the prefix of element p:d is not bound to a namespace"
        );

        let mut walk = ElementWalk::new(b"<a>one<b/>two</a>");
        assert!(matches!(walk.step(), Ok(Step::Open(_))));
        assert_eq!(
            walk.text(),
            Err("xml: a child element is not allowed in a text value".to_string())
        );
    }

    #[test]
    fn skip_passes_over_an_element_and_everything_in_it() {
        // The names and the declarations inside `b` are not interpreted.
        let xml = concat!(
            "<a>",
            r#"<b xmlns:p="urn:p"><b><q:c xmlns:xmlns="urn:q" :x="1"/><q:d/></b>"#,
            "text<![CDATA[<e>]]></b>",
            r#"<f xmlns:p="urn:p"/>"#,
            "<g/>",
            "</a>",
        );
        let mut walk = ElementWalk::new(xml.as_bytes());
        let mut seen = Vec::new();
        loop {
            match walk.step().unwrap() {
                Step::Open(element) => {
                    seen.push(written(&element));
                    if element.name().1 != b"a" {
                        walk.skip().unwrap();
                    }
                }
                Step::Close => seen.push("/".to_string()),
                Step::End => break,
            }
        }
        assert_eq!(seen, ["{}a", "{}b", "{}f", "{}g", "/"]);

        // The declarations of a skipped element end with it.
        for xml in [
            r#"<a><b xmlns:p="urn:p"><c/></b><p:d/></a>"#,
            r#"<a><b xmlns:p="urn:p"/><p:d/></a>"#,
        ] {
            let mut walk = ElementWalk::new(xml.as_bytes());
            assert!(matches!(walk.step(), Ok(Step::Open(_))));
            assert!(matches!(walk.step(), Ok(Step::Open(_))));
            walk.skip().unwrap();
            assert_eq!(
                walk.step().map(|_| ()).unwrap_err(),
                "xml: the prefix of element p:d is not bound to a namespace",
                "{xml}"
            );
        }
    }

    #[test]
    fn errors_between_elements_and_inside_a_skipped_element() {
        assert_eq!(
            skipping_children(b"<a>x<b>y<c/>z<![CDATA[<d>]]></b>w<![CDATA[&]]></a>v"),
            Ok(())
        );
        for xml in [
            "<a><!DOCTYPE a></a>",
            "<a><b><!DOCTYPE a></b></a>",
            "<a><b><c><!DOCTYPE a></c></b></a>",
            "<a/><!DOCTYPE a>",
        ] {
            assert_eq!(
                skipping_children(xml.as_bytes()),
                Err(format!("xml: {DOCTYPE_NOT_ALLOWED}")),
                "{xml}"
            );
        }
        // A malformed reference in text that is not a value.
        for xml in [
            "<a>x &bogus; y</a>",
            "<a><b>x & y</b></a>",
            "<a><b><c/>&bogus;</b></a>",
            "<a/>x & y",
        ] {
            let error = skipping_children(xml.as_bytes()).expect_err(xml);
            assert!(!error.starts_with("xml: "), "{xml}: {error}");
        }
        // Text and a CDATA section that are not UTF-8.
        for xml in [
            &b"<a>\xff</a>"[..],
            b"<a><b>\xff</b></a>",
            b"<a><![CDATA[\xff]]></a>",
            b"<a><b><![CDATA[\xff]]></b></a>",
            b"<a/><![CDATA[\xff]]>",
        ] {
            let error = skipping_children(xml).expect_err("not UTF-8");
            assert!(!error.starts_with("xml: "), "{xml:?}: {error}");
        }
        // Errors of the tokenizer.
        for xml in ["<a></b>", "<a><b></c></b></a>", "<a><b><c></b></c></a>"] {
            let error = skipping_children(xml.as_bytes()).expect_err(xml);
            assert!(error.starts_with("xml: "), "{xml}: {error}");
        }
    }

    #[test]
    fn a_document_that_ends_inside_an_element_ends_the_walk() {
        assert_eq!(steps("<a><b>").unwrap(), ["{}a", "{}b"]);

        let mut walk = ElementWalk::new(b"<a><b><c>");
        assert!(matches!(walk.step(), Ok(Step::Open(_))));
        assert!(matches!(walk.step(), Ok(Step::Open(_))));
        assert_eq!(walk.skip(), Ok(()));
        assert!(matches!(walk.step(), Ok(Step::End)));

        let mut walk = ElementWalk::new(b"<a>one");
        assert!(matches!(walk.step(), Ok(Step::Open(_))));
        assert_eq!(walk.text(), Ok(Some("one".to_string())));
        assert!(matches!(walk.step(), Ok(Step::End)));
    }
}
