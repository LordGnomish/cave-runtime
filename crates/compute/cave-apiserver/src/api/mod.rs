// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The API of Kubernetes, as a client sees it.
//!
//! An object is JSON here, checked against [`schema`]. A request goes through
//! these steps, in the order they have in Kubernetes: [`decode`], [`defaults`],
//! the patch if it is one ([`patch`], [`strategic`]), who manages which field
//! ([`managed_fields`]), what the server fills in ([`prepare`]), and
//! [`validate`]. [`serve`] puts them together behind the paths of [`kinds`].

mod base64;
pub mod body;
pub mod decode;
pub mod defaults;
pub mod discovery;
pub mod events;
pub mod field_set;
pub mod json;
pub mod kinds;
pub mod managed_fields;
pub mod names;
pub mod network;
pub mod patch;
pub mod prepare;
pub mod protobuf;
pub mod quantity;
pub(crate) mod queue;
pub mod refusal;
pub mod schema;
pub mod serve;
pub mod strategic;
pub mod table;
pub mod validate;
pub(crate) mod wire;
