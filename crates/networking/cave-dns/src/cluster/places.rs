// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Counts what is held, in all and by each client.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

#[derive(Debug, Default)]
struct Taken {
    all: usize,
    by_client: HashMap<IpAddr, usize>,
}

#[derive(Debug)]
pub(super) struct Places {
    all: usize,
    of_a_client: usize,
    taken: Mutex<Taken>,
}

/// One place. It is free again when the value goes away.
#[derive(Debug)]
pub(super) struct Place {
    places: Arc<Places>,
    client: IpAddr,
    size: usize,
}

impl Places {
    pub(super) fn new(all: usize, of_a_client: usize) -> Arc<Self> {
        Arc::new(Self {
            all,
            of_a_client,
            taken: Mutex::default(),
        })
    }

    fn taken(&self) -> MutexGuard<'_, Taken> {
        self.taken.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn take(self: &Arc<Self>, client: IpAddr) -> Option<Place> {
        self.take_many(client, 1)
    }

    pub(super) fn take_many(self: &Arc<Self>, client: IpAddr, size: usize) -> Option<Place> {
        let mut taken = self.taken();
        let of_client = taken.by_client.get(&client).copied().unwrap_or(0);
        if taken.all + size > self.all || of_client + size > self.of_a_client {
            return None;
        }
        taken.all += size;
        taken.by_client.insert(client, of_client + size);
        Some(Place {
            places: Arc::clone(self),
            client,
            size,
        })
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut taken = self.places.taken();
        taken.all -= self.size;
        if let Some(count) = taken.by_client.get_mut(&self.client) {
            *count -= self.size;
            if *count == 0 {
                taken.by_client.remove(&self.client);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_can_be_as_big_as_needed() {
        let places = Places::new(100, 60);
        let [a, b] = [1, 2].map(|i| IpAddr::from([192, 0, 2, i]));
        let first = places.take_many(a, 40).unwrap();
        assert!(places.take_many(a, 21).is_none());
        let _second = places.take_many(b, 60).unwrap();
        assert!(places.take_many(a, 1).is_none());
        drop(first);
        assert!(places.take_many(a, 40).is_some());
    }

    #[test]
    fn places_are_counted_in_all_and_for_each_client() {
        let places = Places::new(3, 2);
        let [a, b] = [1, 2].map(|i| IpAddr::from([192, 0, 2, i]));
        let first = places.take(a).unwrap();
        let _second = places.take(a).unwrap();
        assert!(places.take(a).is_none());
        let _third = places.take(b).unwrap();
        assert!(places.take(b).is_none());
        drop(first);
        assert!(places.take(b).is_some());
        assert_eq!(places.taken().by_holder.len(), 2);
        assert_eq!(places.taken().all, 2);
    }

    #[test]
    fn the_addresses_of_a_network_have_a_part_together() {
        let places = Places::new(10, 2);
        let ip = |text: &str| text.parse::<IpAddr>().unwrap();
        let net: Vec<_> = (1..=3).map(|i| ip(&format!("2001:db8::{i}"))).collect();
        let held: Vec<Place> = [0, 0, 1, 1].map(|i| places.take(net[i]).unwrap()).into();
        assert!(places.take(net[2]).is_none());
        assert!(places.take(ip("2001:db8:0:1::1")).is_some());
        assert!(places.take(ip("::ffff:192.0.2.1")).is_some());
        drop(held);
        assert!(places.take(net[2]).is_some());
        assert!(places.taken().by_holder.is_empty());
    }
}
