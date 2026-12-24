// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! From where a request is.

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use std::convert::Infallible;
use std::net::{IpAddr, Ipv6Addr};

/// The address of whoever asks, if it is known. What is in front of the
/// handlers puts it into the request.
#[derive(Debug, Clone, Copy)]
pub struct Address(pub Option<IpAddr>);

impl<S: Send + Sync> FromRequestParts<S> for Address {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Infallible> {
        let address = parts.extensions.get::<Self>();
        Ok(address.copied().unwrap_or(Self(None)))
    }
}

/// The first `bits` of an address.
pub(crate) fn first(bits: u32, address: Ipv6Addr) -> Ipv6Addr {
    let rest = 128 - bits;
    Ipv6Addr::from(u128::from(address) >> rest << rest)
}

impl Address {
    /// What counts as one address where each has a share. With IPv6 that is a
    /// network of 64 bits, which is what one customer has at least (RFC 6177).
    pub fn network(self) -> Option<IpAddr> {
        self.0.map(|ip| match ip.to_canonical() {
            IpAddr::V6(address) => first(64, address).into(),
            address => address,
        })
    }

    /// Empty if it is not known.
    pub fn text(self) -> String {
        self.0.map(|ip| ip.to_string()).unwrap_or_default()
    }
}
