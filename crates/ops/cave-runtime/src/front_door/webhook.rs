// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Webhooks: a program elsewhere signs the body, so the server has to read it
//! before it knows from whom it is. [`Bodies`] says how much of that there is at
//! once.

use axum::body::{Body, Bytes};
use cave_auth::address::Address;
use futures::StreamExt;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::timeout;

/// The longest webhook GitHub sends has 25 MB.
const LONGEST: usize = 25 * 1024 * 1024;
const KIB: usize = 1024;

/// How many places and how many KiB each address has now.
type Shares = Arc<Mutex<HashMap<Option<IpAddr>, (usize, usize)>>>;

/// The bodies that are in memory, until they are answered.
pub struct Bodies {
    /// One for each body.
    places: Arc<Semaphore>,
    /// One for each KiB.
    room: Arc<Semaphore>,
    shares: Shares,
    /// The most of both that one address has.
    most: (usize, usize),
    longest: usize,
    time: Duration,
}

/// A body, and its share of the room.
pub struct Held {
    pub body: Bytes,
    _place: OwnedSemaphorePermit,
    _room: Option<OwnedSemaphorePermit>,
    _share: Share,
}

/// What one body takes of the share of its address.
struct Share {
    of: Shares,
    from: Option<IpAddr>,
    most: usize,
    room: usize,
}

impl Share {
    /// A place for one more body from an address.
    fn new(bodies: &Bodies, from: Option<IpAddr>) -> Result<Self, NotRead> {
        let (most_places, most) = bodies.most;
        let mut shares = lock(&bodies.shares);
        let (places, _) = shares.entry(from).or_default();
        if *places >= most_places {
            return Err(NotRead::Full);
        }
        *places += 1;
        Ok(Self {
            of: bodies.shares.clone(),
            from,
            most,
            room: 0,
        })
    }

    fn grow(&mut self, more: usize) -> Result<(), NotRead> {
        let mut shares = lock(&self.of);
        let (_, room) = shares.entry(self.from).or_default();
        if *room + more > self.most {
            return Err(NotRead::Full);
        }
        *room += more;
        self.room += more;
        Ok(())
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        let mut shares = lock(&self.of);
        if let Some((places, room)) = shares.get_mut(&self.from) {
            *places -= 1;
            *room -= self.room;
            if *places == 0 {
                shares.remove(&self.from);
            }
        }
    }
}

fn lock(shares: &Shares) -> std::sync::MutexGuard<'_, HashMap<Option<IpAddr>, (usize, usize)>> {
    // Nothing in between can fail.
    shares.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug, PartialEq, Eq)]
pub enum NotRead {
    TooLong,
    /// There are too many at the moment.
    Full,
    TooSlow,
    /// The sender has gone.
    Broken,
}

impl Default for Bodies {
    /// Four of the longest ones, or 64 that are short; two and eight of them
    /// for one address. GitHub and GitLab wait for ten seconds.
    fn default() -> Self {
        let time = Duration::from_secs(10);
        Self {
            most: (8, 2 * LONGEST / KIB),
            ..Self::new(64, 4 * LONGEST, LONGEST, time)
        }
    }
}

impl Bodies {
    fn new(places: usize, room: usize, longest: usize, time: Duration) -> Self {
        Self {
            places: Arc::new(Semaphore::new(places)),
            room: Arc::new(Semaphore::new(room / KIB)),
            shares: Shares::default(),
            most: (places, room / KIB),
            longest,
            time,
        }
    }

    pub async fn read(&self, from: Address, body: Body) -> Result<Held, NotRead> {
        let mut share = Share::new(self, from.network())?;
        let place = self.places.clone().try_acquire_owned();
        let place = place.map_err(|_| NotRead::Full)?;
        let read = timeout(self.time, self.take_in(body, &mut share)).await;
        let (body, room) = read.map_err(|_| NotRead::TooSlow)??;
        Ok(Held {
            body,
            _place: place,
            _room: room,
            _share: share,
        })
    }

    async fn take_in(
        &self,
        body: Body,
        share: &mut Share,
    ) -> Result<(Bytes, Option<OwnedSemaphorePermit>), NotRead> {
        let (mut read, mut room) = (Vec::new(), None::<OwnedSemaphorePermit>);
        let mut parts = body.into_data_stream();
        while let Some(part) = parts.next().await {
            let part = part.map_err(|_| NotRead::Broken)?;
            let length = read.len() + part.len();
            if length > self.longest {
                return Err(NotRead::TooLong);
            }
            // As much as the vector has: it grows to twice its length.
            let has = room.as_ref().map_or(0, OwnedSemaphorePermit::num_permits) * KIB;
            if length > has {
                let wanted = length.max(2 * has).min(self.longest).div_ceil(KIB);
                let more = wanted - has / KIB;
                share.grow(more)?;
                let more = u32::try_from(more).unwrap_or(u32::MAX);
                let more = self.room.clone().try_acquire_many_owned(more);
                let more = more.map_err(|_| NotRead::Full)?;
                match &mut room {
                    Some(room) => room.merge(more),
                    none => *none = Some(more),
                }
                read.reserve_exact(wanted * KIB - read.len());
            }
            read.extend_from_slice(&part);
        }
        Ok((read.into(), room))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::stream;
    use std::io;

    /// Room for 64 KiB, and at most 40 KiB for one.
    fn bodies() -> Bodies {
        Bodies::new(3, 64 * KIB, 40 * KIB, Duration::from_millis(200))
    }

    fn at(address: &str) -> Address {
        Address(Some(address.parse().unwrap()))
    }

    fn body(parts: &[usize]) -> Body {
        let parts: Vec<_> = parts
            .iter()
            .map(|n| Ok::<_, io::Error>(vec![7; *n]))
            .collect();
        Body::from_stream(stream::iter(parts))
    }

    #[tokio::test]
    async fn a_body_is_read_whole() {
        let bodies = bodies();
        for parts in [&[][..], &[1], &[5000, 1, 30_000], &[40 * KIB]] {
            let held = bodies.read(Address(None), body(parts)).await.expect("room");
            assert_eq!(held.body, vec![7; parts.iter().sum()]);
        }
        let long = bodies.read(Address(None), body(&[40 * KIB, 1])).await.err();
        assert_eq!(long, Some(NotRead::TooLong));
        let broken = Body::from_stream(stream::iter([Err::<Bytes, _>(io::Error::other("gone"))]));
        assert_eq!(
            bodies.read(Address(None), broken).await.err(),
            Some(NotRead::Broken)
        );
        assert_eq!(bodies.room.available_permits(), 64);
        assert_eq!(bodies.places.available_permits(), 3);
    }

    #[tokio::test]
    async fn all_together_have_a_limit() {
        let bodies = bodies();
        let first = bodies
            .read(Address(None), body(&[40 * KIB]))
            .await
            .expect("room");
        let second = bodies
            .read(Address(None), body(&[20 * KIB]))
            .await
            .expect("room");
        assert_eq!(
            bodies.read(Address(None), body(&[8 * KIB])).await.err(),
            Some(NotRead::Full)
        );
        // It goes when the webhook is answered.
        drop(first);
        let third = bodies
            .read(Address(None), body(&[8 * KIB]))
            .await
            .expect("room");
        let fourth = bodies.read(Address(None), body(&[1])).await.expect("room");
        assert_eq!(
            bodies.read(Address(None), body(&[])).await.err(),
            Some(NotRead::Full)
        );
        drop((second, third, fourth));
        assert_eq!(bodies.room.available_permits(), 64);
    }

    #[tokio::test]
    async fn a_body_that_does_not_come_is_not_waited_for() {
        let bodies = bodies();
        let never = Body::from_stream(stream::pending::<io::Result<Bytes>>());
        assert_eq!(
            bodies.read(Address(None), never).await.err(),
            Some(NotRead::TooSlow)
        );
        assert_eq!(bodies.places.available_permits(), 3);
    }

    /// Another one has a place and room all the same.
    #[tokio::test]
    async fn one_address_has_a_part_of_it() {
        let bodies = Bodies::default();
        let (one, other) = (at("192.0.2.1"), at("192.0.2.2"));
        let mut held = Vec::new();
        for _ in 0..8 {
            held.push(bodies.read(one, body(&[1])).await.expect("room"));
        }
        assert_eq!(
            bodies.read(one, body(&[1])).await.err(),
            Some(NotRead::Full)
        );
        assert!(bodies.read(other, body(&[1])).await.is_ok());
        held.clear();
        // Two of the longest ones.
        for _ in 0..2 {
            held.push(bodies.read(one, body(&[LONGEST])).await.expect("room"));
        }
        assert_eq!(
            bodies.read(one, body(&[1])).await.err(),
            Some(NotRead::Full)
        );
        for _ in 0..2 {
            held.push(bodies.read(other, body(&[LONGEST])).await.expect("room"));
        }
        held.clear();
        assert!(bodies.read(one, body(&[1])).await.is_ok());
    }

    /// One customer has at least 64 bits of IPv6 (RFC 6177).
    #[tokio::test]
    async fn a_network_of_ipv6_counts_as_one_address() {
        let bodies = Bodies::default();
        let mut held = Vec::new();
        for n in 0..8 {
            let from = at(&format!("2001:db8::{n}"));
            held.push(bodies.read(from, body(&[1])).await.expect("room"));
        }
        let more = bodies.read(at("2001:db8::9"), body(&[1])).await;
        assert_eq!(more.err(), Some(NotRead::Full));
        let next = bodies.read(at("2001:db8:0:1::1"), body(&[1])).await;
        assert!(next.is_ok());
    }

    /// GitHub waits for ten seconds.
    #[tokio::test(start_paused = true)]
    async fn nobody_has_longer_than_whoever_sends_it_waits() {
        let bodies = Bodies::default();
        let never = Body::from_stream(stream::pending::<io::Result<Bytes>>());
        let begun = tokio::time::Instant::now();
        assert_eq!(
            bodies.read(at("192.0.2.1"), never).await.err(),
            Some(NotRead::TooSlow)
        );
        assert_eq!(begun.elapsed().as_secs(), 10);
    }
}
