// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A document as a tree, and the canonical form of a part of it.
//!
//! The verification of a signature and the reading of what is signed work
//! on the same tree, so there is no second parser that could understand the
//! document in another way.
//!
//! [`Tree::parse`] is strict: UTF-8, one root element, every element closed,
//! every prefix bound, no attribute twice, characters XML 1.0 allows. Line
//! ends and the whitespace in attribute values are normalized as XML 1.0 has
//! it (sections 2.11 and 3.3.3). Comments are left out, and the text around
//! one is one text, as in the canonical form. Refused: a document type
//! declaration, and with it every entity but the five predefined ones;
//! processing instructions; more than [`MAX_DOCUMENT`] octets, or
//! [`MAX_DEPTH`] elements inside each other.

use std::collections::BTreeMap;
use std::sync::Arc;

use quick_xml::events::{BytesStart, Event};
use quick_xml::reader::Reader;

use super::SamlError;
use super::xml_text::{DOCTYPE_NOT_ALLOWED, TextRun, tag_attributes, unescape_text};

pub(crate) const MAX_DOCUMENT: usize = 2 * 1024 * 1024;
const MAX_DEPTH: usize = 100;

const XML_NAMESPACE: &str = "http://www.w3.org/XML/1998/namespace";

/// The namespaces in scope of an element, by prefix; the default namespace
/// has the empty prefix.
type Scope = Arc<BTreeMap<String, String>>;

/// The position of an element in its [`Tree`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ElementId(usize);

pub(crate) struct Tree {
    /// In document order; the root is the first one.
    elements: Vec<Element>,
}

struct Element {
    prefix: String,
    local: String,
    /// Empty for no namespace.
    namespace: String,
    attributes: Vec<Attribute>,
    scope: Scope,
    children: Vec<Child>,
}

struct Attribute {
    prefix: String,
    local: String,
    namespace: String,
    value: String,
}

enum Child {
    Element(ElementId),
    Text(String),
}

fn parse_error(text: impl std::fmt::Display) -> SamlError {
    SamlError::Parse(format!("xml: {text}"))
}

/// Decodes text and resolves the references in it.
fn characters(raw: &[u8]) -> Result<String, SamlError> {
    let text = unescape_text(raw).map_err(parse_error)?.into_owned();
    // XML 1.0 section 2.2. Rust text has no surrogates.
    let allowed = |c: char| matches!(c, '\t' | '\n' | '\r' | '\u{20}'..='\u{fffd}' | '\u{10000}'..);
    if text.chars().all(allowed) {
        Ok(text)
    } else {
        Err(parse_error("a character that is not allowed"))
    }
}

/// Divides a name into prefix and local name, both without characters that
/// have a meaning in a tag.
fn split_name(raw: &[u8]) -> Result<(String, String), SamlError> {
    let bad = || parse_error("a name that is not allowed");
    let name = std::str::from_utf8(raw).map_err(|_| bad())?;
    let part = |text: &str| {
        let mut characters = text.chars();
        let start = characters.next().ok_or_else(bad)?;
        let letter = |c: char| c.is_alphabetic() || c == '_';
        let further =
            |c: char| letter(c) || c.is_alphanumeric() || matches!(c, '-' | '.' | '\u{b7}');
        if letter(start) && characters.all(further) {
            Ok(text.to_owned())
        } else {
            Err(bad())
        }
    };
    match name.split_once(':') {
        Some((prefix, local)) => Ok((part(prefix)?, part(local)?)),
        None => Ok((String::new(), part(name)?)),
    }
}

impl Tree {
    pub(crate) fn parse(document: &[u8]) -> Result<Self, SamlError> {
        if document.len() > MAX_DOCUMENT {
            return Err(parse_error(format!("more than {MAX_DOCUMENT} octets")));
        }
        let document = std::str::from_utf8(document).map_err(parse_error)?;
        // Line ends, section 2.11. A reference to a carriage return is not
        // one yet.
        let document = document
            .strip_prefix('\u{feff}')
            .unwrap_or(document)
            .replace("\r\n", "\n")
            .replace('\r', "\n");

        let mut reader = Reader::from_str(&document);
        let mut text = TextRun::for_reader(reader.config_mut(), false);
        let mut tree = Self {
            elements: Vec::new(),
        };
        // The elements the reader is in, from the root down.
        let mut path: Vec<ElementId> = Vec::new();
        let mut first = true;
        loop {
            let event = reader.read_event().map_err(parse_error)?;
            if text.absorb(&event) {
                first = false;
                continue;
            }
            if let Some(raw) = text.take() {
                tree.add_text(&path, &characters(&raw)?)?;
            }
            match event {
                Event::Eof => break,
                Event::Decl(declaration) if first => {
                    let encoding = declaration.encoding().transpose().map_err(parse_error)?;
                    if encoding.is_some_and(|name| !name.eq_ignore_ascii_case(b"UTF-8")) {
                        return Err(parse_error("an encoding other than UTF-8"));
                    }
                }
                Event::Start(tag) => {
                    let element = tree.open(&path, &tag)?;
                    if path.len() == MAX_DEPTH {
                        return Err(parse_error("too many elements inside each other"));
                    }
                    path.push(element);
                }
                Event::Empty(tag) => {
                    tree.open(&path, &tag)?;
                }
                // The reader has compared the names.
                Event::End(_) => {
                    path.pop();
                }
                Event::CData(content) => {
                    if path.is_empty() {
                        return Err(parse_error("text outside of the root element"));
                    }
                    let content = std::str::from_utf8(&content).map_err(parse_error)?;
                    // Its characters stand for themselves.
                    let content = quick_xml::escape::escape(content);
                    tree.add_text(&path, &characters(content.as_bytes())?)?;
                }
                Event::Comment(_) => {}
                Event::DocType(_) => return Err(parse_error(DOCTYPE_NOT_ALLOWED)),
                Event::Decl(_) | Event::PI(_) => {
                    return Err(parse_error("a processing instruction is not supported"));
                }
                Event::Text(_) | Event::GeneralRef(_) => {}
            }
            first = false;
        }
        if tree.elements.is_empty() || !path.is_empty() {
            return Err(parse_error("the document ends too early"));
        }
        Ok(tree)
    }

    fn add_text(&mut self, path: &[ElementId], text: &str) -> Result<(), SamlError> {
        let Some(parent) = path.last() else {
            return if text.chars().all(|c| matches!(c, ' ' | '\t' | '\r' | '\n')) {
                Ok(())
            } else {
                Err(parse_error("text outside of the root element"))
            };
        };
        let children = &mut self.elements[parent.0].children;
        match children.last_mut() {
            Some(Child::Text(before)) => before.push_str(text),
            _ => children.push(Child::Text(text.to_owned())),
        }
        Ok(())
    }

    /// Adds the element of a start tag to the last one of `path`.
    fn open(&mut self, path: &[ElementId], tag: &BytesStart<'_>) -> Result<ElementId, SamlError> {
        let parent = path.last().copied();
        if parent.is_none() && !self.elements.is_empty() {
            return Err(parse_error("an element behind the root element"));
        }
        let mut scope = match parent {
            Some(parent) => self.elements[parent.0].scope.clone(),
            None => Scope::default(),
        };
        let mut attributes = Vec::new();
        for attribute in tag_attributes(tag) {
            let attribute = attribute.map_err(SamlError::Parse)?;
            if attribute.value.contains(&b'<') {
                return Err(parse_error("< in an attribute value"));
            }
            // Section 3.3.3: whitespace that is written as such.
            let raw: Vec<u8> = attribute
                .value
                .iter()
                .map(|&octet| match octet {
                    b'\t' | b'\n' => b' ',
                    octet => octet,
                })
                .collect();
            let value = characters(&raw)?;
            let (prefix, local) = split_name(attribute.key.as_ref())?;
            if prefix.is_empty() && local == "xmlns" {
                Arc::make_mut(&mut scope).insert(String::new(), value);
            } else if prefix == "xmlns" {
                let allowed = match local.as_str() {
                    "xmlns" => false,
                    "xml" => value == XML_NAMESPACE,
                    // A prefix cannot be taken away (Namespaces 1.0).
                    _ => !value.is_empty(),
                };
                if !allowed {
                    return Err(parse_error("a namespace declaration that is not allowed"));
                }
                Arc::make_mut(&mut scope).insert(local, value);
            } else {
                attributes.push(Attribute {
                    prefix,
                    local,
                    namespace: String::new(),
                    value,
                });
            }
        }
        let lookup = |prefix: &str| match scope.get(prefix) {
            Some(name) => Ok(name.clone()),
            None if prefix == "xml" => Ok(XML_NAMESPACE.to_owned()),
            None if prefix.is_empty() => Ok(String::new()),
            None => Err(parse_error(format!("the prefix {prefix} is not bound"))),
        };
        for attribute in &mut attributes {
            // Without a prefix an attribute is in no namespace.
            if !attribute.prefix.is_empty() {
                attribute.namespace = lookup(&attribute.prefix)?;
            }
        }
        attributes.sort_by(|a, b| (&a.namespace, &a.local).cmp(&(&b.namespace, &b.local)));
        let same = |pair: &[Attribute]| {
            (&pair[0].namespace, &pair[0].local) == (&pair[1].namespace, &pair[1].local)
        };
        if attributes.windows(2).any(same) {
            return Err(parse_error("an attribute twice"));
        }
        let (prefix, local) = split_name(tag.name().as_ref())?;
        let namespace = lookup(&prefix)?;
        let id = ElementId(self.elements.len());
        self.elements.push(Element {
            prefix,
            local,
            namespace,
            attributes,
            scope,
            children: Vec::new(),
        });
        if let Some(parent) = parent {
            self.elements[parent.0].children.push(Child::Element(id));
        }
        Ok(id)
    }

    pub(crate) fn root(&self) -> ElementId {
        ElementId(0)
    }

    pub(crate) fn all(&self) -> impl Iterator<Item = ElementId> {
        (0..self.elements.len()).map(ElementId)
    }

    /// Namespace name and local name.
    pub(crate) fn name(&self, element: ElementId) -> (&str, &str) {
        let element = &self.elements[element.0];
        (&element.namespace, &element.local)
    }

    /// The value of the attribute `name`, which is in no namespace.
    pub(crate) fn attribute(&self, element: ElementId, name: &str) -> Option<&str> {
        self.elements[element.0]
            .attributes
            .iter()
            .find(|attribute| attribute.namespace.is_empty() && attribute.local == name)
            .map(|attribute| attribute.value.as_str())
    }

    /// The values of all attributes that are used as identifiers: `ID` of
    /// SAML, `Id` of XML Signature and XML Encryption, `id`, `xml:id`.
    pub(crate) fn identifiers(&self, element: ElementId) -> impl Iterator<Item = &str> {
        self.elements[element.0]
            .attributes
            .iter()
            .filter(|attribute| attribute.local.eq_ignore_ascii_case("id"))
            .map(|attribute| attribute.value.as_str())
    }

    pub(crate) fn children(&self, element: ElementId) -> impl Iterator<Item = ElementId> {
        self.elements[element.0]
            .children
            .iter()
            .filter_map(|child| match child {
                Child::Element(id) => Some(*id),
                Child::Text(_) => None,
            })
    }

    /// The child elements with this name.
    pub(crate) fn named(&self, parent: ElementId, name: (&str, &str)) -> Vec<ElementId> {
        self.children(parent)
            .filter(|child| self.name(*child) == name)
            .collect()
    }

    /// The text of an element without child elements, without the whitespace
    /// around it.
    pub(crate) fn text(&self, element: ElementId) -> Result<&str, SamlError> {
        match self.elements[element.0].children.as_slice() {
            [] => Ok(""),
            [Child::Text(text)] => Ok(text.trim_matches([' ', '\t', '\r', '\n'])),
            _ => Err(parse_error("an element where text is expected")),
        }
    }

    /// The canonical form of `element` (Exclusive XML Canonicalization 1.0,
    /// without comments), without the element `omitted` in it. The prefixes
    /// in `inclusive` are treated like in Canonical XML 1.0; `#default`
    /// stands for the default namespace (section 4).
    pub(crate) fn canonical(
        &self,
        element: ElementId,
        omitted: Option<ElementId>,
        inclusive: &[&str],
    ) -> Vec<u8> {
        let mut out = String::new();
        self.write(element, omitted, inclusive, &BTreeMap::new(), &mut out);
        out.into_bytes()
    }

    fn write(
        &self,
        id: ElementId,
        omitted: Option<ElementId>,
        inclusive: &[&str],
        rendered: &BTreeMap<&str, &str>,
        out: &mut String,
    ) {
        if Some(id) == omitted {
            return;
        }
        let element = &self.elements[id.0];
        let mut rendered = rendered.clone();
        // The prefixes that are visibly utilized, and the inclusive ones that
        // are in scope; in the order they are written in.
        let mut prefixes: Vec<&str> = std::iter::once(element.prefix.as_str())
            .chain(element.attributes.iter().map(|a| a.prefix.as_str()))
            .enumerate()
            // An attribute without a prefix does not use the default
            // namespace.
            .filter(|(index, prefix)| *index == 0 || !prefix.is_empty())
            .map(|(_, prefix)| prefix)
            .collect();
        for prefix in inclusive {
            let prefix = if *prefix == "#default" { "" } else { *prefix };
            if prefix.is_empty() || element.scope.contains_key(prefix) {
                prefixes.push(prefix);
            }
        }
        prefixes.sort_unstable();
        prefixes.dedup();

        let name = |prefix: &str, local: &str| match prefix {
            "" => local.to_owned(),
            _ => format!("{prefix}:{local}"),
        };
        let tag = name(&element.prefix, &element.local);
        out.push('<');
        out.push_str(&tag);
        for prefix in prefixes.into_iter().filter(|prefix| *prefix != "xml") {
            let uri = element.scope.get(prefix).map_or("", String::as_str);
            // `xmlns=""` is written only where it takes something away.
            if rendered.get(prefix).copied().unwrap_or_default() == uri {
                continue;
            }
            rendered.insert(prefix, uri);
            out.push(' ');
            match prefix {
                "" => out.push_str("xmlns"),
                _ => out.push_str(&name("xmlns", prefix)),
            }
            push_value(out, uri);
        }
        for attribute in &element.attributes {
            out.push(' ');
            out.push_str(&name(&attribute.prefix, &attribute.local));
            push_value(out, &attribute.value);
        }
        out.push('>');
        for child in &element.children {
            match child {
                Child::Element(child) => self.write(*child, omitted, inclusive, &rendered, out),
                Child::Text(text) => {
                    for character in text.chars() {
                        match character {
                            '&' => out.push_str("&amp;"),
                            '<' => out.push_str("&lt;"),
                            '>' => out.push_str("&gt;"),
                            '\r' => out.push_str("&#xD;"),
                            other => out.push(other),
                        }
                    }
                }
            }
        }
        out.push_str("</");
        out.push_str(&tag);
        out.push('>');
    }
}

/// Writes `="value"`.
fn push_value(out: &mut String, value: &str) {
    out.push_str("=\"");
    for character in value.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '"' => out.push_str("&quot;"),
            '\t' => out.push_str("&#x9;"),
            '\n' => out.push_str("&#xA;"),
            '\r' => out.push_str("&#xD;"),
            other => out.push(other),
        }
    }
    out.push('"');
}
