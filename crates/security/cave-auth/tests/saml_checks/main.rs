// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A SAML response from the wire to the subject that is signed in.
//!
//! * `document`: builds and signs responses. The texts are written in their
//!   canonical form, so a digest here does not depend on the code under test.
//! * `signature`: XML Signature, and which element is read.
//! * `profile`: the rules of the Web Browser SSO profile (SAML 2.0 Profiles,
//!   section 4.1.4) and of the conditions (SAML 2.0 Core, section 2.5.1).
//! * `canonical`: Exclusive XML Canonicalization 1.0.
//! * `exchange`: a response as the subject token of RFC 8693.
//! * `broker`: requests that are waited for, and the identity provider side.

mod broker;
mod canonical;
mod document;
mod exchange;
mod profile;
mod signature;
