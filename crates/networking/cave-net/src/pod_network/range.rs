// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The addresses of one pod range, counted from its start.

use super::error::{NetworkError, Result};
use ipnet::IpNet;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// The pod range of a node. The first address after the network address is the
/// gateway, which is the node itself on the bridge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Range {
    net: IpNet,
}

/// The place of the first address for a pod.
const FIRST: u32 = 2;

impl Range {
    pub(crate) fn new(net: IpNet) -> Result<Self> {
        if net.max_prefix_len() - net.prefix_len() < 2 {
            return Err(NetworkError::Settings(format!(
                "the pod range {net} has no room for pods"
            )));
        }
        let first = net.network();
        if first.is_multicast() || first.is_loopback() || first.is_unspecified() {
            return Err(NetworkError::Settings(format!(
                "{net} is not a range for pods"
            )));
        }
        Ok(Self { net: net.trunc() })
    }

    pub(crate) fn net(&self) -> IpNet {
        self.net
    }

    pub(crate) fn is_ipv4(&self) -> bool {
        self.net.addr().is_ipv4()
    }

    pub(crate) fn gateway(&self) -> IpAddr {
        self.at(1)
    }

    /// An address of this range with its prefix length.
    pub(crate) fn with_prefix(&self, address: IpAddr) -> IpNet {
        IpNet::new_assert(address, self.net.prefix_len())
    }

    /// The place of the last address for a pod. IPv4 keeps the broadcast
    /// address out; of a large IPv6 range the first 2^32 addresses are used.
    fn last(&self) -> u32 {
        let host_bits = u32::from(self.net.max_prefix_len() - self.net.prefix_len());
        let all = u32::try_from((1u128 << host_bits.min(127)) - 1).unwrap_or(u32::MAX);
        if self.is_ipv4() {
            all - 1
        } else {
            all
        }
    }

    pub(crate) fn capacity(&self) -> u64 {
        u64::from(self.last() - FIRST) + 1
    }

    fn at(&self, place: u32) -> IpAddr {
        match self.net.network() {
            IpAddr::V4(first) => Ipv4Addr::from(u32::from(first) + place).into(),
            IpAddr::V6(first) => Ipv6Addr::from(u128::from(first) + u128::from(place)).into(),
        }
    }

    fn place_of(&self, address: IpAddr) -> Option<u32> {
        if !self.net.contains(&address) {
            return None;
        }
        let place = match (address, self.net.network()) {
            (IpAddr::V4(a), IpAddr::V4(first)) => u128::from(u32::from(a) - u32::from(first)),
            (IpAddr::V6(a), IpAddr::V6(first)) => u128::from(a) - u128::from(first),
            _ => return None,
        };
        u32::try_from(place).ok()
    }

    /// The next free address after `last_given`, going round at the end. So an
    /// address that was just freed is mostly not the next one to be used again.
    pub(crate) fn next_free(
        &self,
        last_given: Option<IpAddr>,
        is_taken: impl Fn(IpAddr) -> bool,
    ) -> Result<IpAddr> {
        let start = match last_given.and_then(|a| self.place_of(a)) {
            Some(place) if (FIRST..self.last()).contains(&place) => place + 1,
            _ => FIRST,
        };
        (start..=self.last())
            .chain(FIRST..start)
            .map(|place| self.at(place))
            .find(|address| !is_taken(*address))
            .ok_or_else(|| NetworkError::RangeUsedUp {
                range: self.net.to_string(),
                capacity: self.capacity(),
            })
    }
}

impl fmt::Display for Range {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.net.fmt(f)
    }
}
