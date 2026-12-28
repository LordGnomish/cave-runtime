// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! From which address somebody asks.
//!
//! That is where the connection is from, unless it is from a proxy that
//! `CAVE_TRUSTED_PROXIES` names. Such a one adds the address it was asked from
//! to the end of `X-Forwarded-For`. So the last address there that is no proxy
//! of ours is the one that counts, and what is before it can be anything.

use anyhow::Context;
use axum::http::HeaderMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

const HEADER: &str = "x-forwarded-for";

/// The proxies in front of the server: networks, by their address and the
/// number of bits that count.
#[derive(Debug, Default)]
pub struct Proxies {
    networks: Vec<(IpAddr, u8)>,
    /// Whether the log has one that is not named.
    is_said: AtomicBool,
}

impl Proxies {
    /// Addresses or networks with commas between them, `192.0.2.1, 10.0.0.0/8`.
    pub fn read(text: &str) -> anyhow::Result<Self> {
        let entries = text.split(',').map(str::trim);
        let networks = entries.filter(|entry| !entry.is_empty()).map(|entry| {
            network(entry).with_context(|| {
                let name = super::TRUSTED_PROXIES;
                format!("{name}: {entry:?} is not an address like 192.0.2.1 or 192.0.2.0/24")
            })
        });
        Ok(Self {
            networks: networks.collect::<Result<_, _>>()?,
            is_said: AtomicBool::new(false),
        })
    }

    fn has(&self, address: IpAddr) -> bool {
        let of_network = |(network, bits): &(IpAddr, u8)| {
            let (one, of_one) = number(*network);
            let (other, of_other) = number(address);
            let rest = u32::from(of_one - bits);
            of_one == of_other && one.checked_shr(rest) == other.checked_shr(rest)
        };
        self.networks.iter().any(of_network)
    }

    /// Says once that all who come over `proxy` count as one. A client can send
    /// the header without a proxy, too, so once is enough.
    fn say(&self, proxy: IpAddr) {
        if !self.is_said.swap(true, Relaxed) {
            tracing::warn!(
                from = %proxy,
                "a request has X-Forwarded-For, and {} does not name the proxy it is from: \
                 all who come over it count as one address, and wait together after wrong \
                 passwords",
                super::TRUSTED_PROXIES
            );
        }
    }

    /// Who asks over a connection from `peer`.
    pub fn who_asks(&self, peer: IpAddr, headers: &HeaderMap) -> IpAddr {
        let mut address = peer.to_canonical();
        if headers.contains_key(HEADER) && !self.has(address) {
            self.say(address);
        }
        let lines = headers.get_all(HEADER).iter();
        let lines: Vec<_> = lines.map(|line| line.to_str().unwrap_or("?")).collect();
        let mut before = lines.iter().rev().flat_map(|line| line.rsplit(','));
        while self.has(address) {
            // Without an address the proxy itself is all there is to know.
            match before.next().and_then(|entry| written(entry.trim())) {
                Some(entry) => address = entry,
                None => break,
            }
        }
        address
    }
}

/// The address in an entry. Some proxies add the port.
fn written(entry: &str) -> Option<IpAddr> {
    let with_port = || entry.parse::<SocketAddr>().map(|address| address.ip());
    let address = entry.parse().or_else(|_| with_port()).ok()?;
    Some(IpAddr::to_canonical(&address))
}

fn network(entry: &str) -> Option<(IpAddr, u8)> {
    let (address, bits) = match entry.split_once('/') {
        Some((address, bits)) => (address, Some(bits.parse::<u8>().ok()?)),
        None => (entry, None),
    };
    let address = address.parse::<IpAddr>().ok()?;
    let (_, all) = number(address);
    let bits = bits.unwrap_or(all);
    (bits <= all).then_some((address, bits))
}

/// The address as a number, and how many bits it has.
fn number(address: IpAddr) -> (u128, u8) {
    match address {
        IpAddr::V4(address) => (u32::from(address).into(), 32),
        IpAddr::V6(address) => (address.into(), 128),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn who(proxies: &str, peer: &str, lines: &[&str]) -> String {
        let mut headers = HeaderMap::new();
        for line in lines {
            headers.append("x-forwarded-for", line.parse().unwrap());
        }
        let proxies = Proxies::read(proxies).unwrap();
        proxies
            .who_asks(peer.parse().unwrap(), &headers)
            .to_string()
    }

    #[test]
    fn the_last_address_that_is_no_proxy_counts() {
        let ours = "192.0.2.1, 10.0.0.0/8, 2001:db8::/32";
        for (peer, lines, expected) in [
            ("198.51.100.1", &["203.0.113.1"][..], "198.51.100.1"),
            ("192.0.2.1", &["203.0.113.1"], "203.0.113.1"),
            ("192.0.2.1", &["203.0.113.9, 203.0.113.1"], "203.0.113.1"),
            ("192.0.2.1", &["203.0.113.1, 10.1.2.3"], "203.0.113.1"),
            ("192.0.2.1", &["203.0.113.1", "10.1.2.3"], "203.0.113.1"),
            ("192.0.2.1", &["203.0.113.1:4711"], "203.0.113.1"),
            ("192.0.2.1", &["[2001:db9::1]:4711"], "2001:db9::1"),
            ("::ffff:192.0.2.1", &["203.0.113.1"], "203.0.113.1"),
            ("2001:db8::1", &["203.0.113.1"], "203.0.113.1"),
            ("192.0.2.1", &[], "192.0.2.1"),
            ("192.0.2.1", &["203.0.113.1, unknown"], "192.0.2.1"),
            ("192.0.2.1", &["10.1.2.3"], "10.1.2.3"),
            ("192.0.2.2", &["203.0.113.1"], "192.0.2.2"),
        ] {
            assert_eq!(who(ours, peer, lines), expected, "{peer} {lines:?}");
        }
        assert_eq!(who("", "192.0.2.1", &["203.0.113.1"]), "192.0.2.1");
        assert_eq!(
            who("0.0.0.0/0", "192.0.2.1", &["203.0.113.1"]),
            "203.0.113.1"
        );
    }
}
