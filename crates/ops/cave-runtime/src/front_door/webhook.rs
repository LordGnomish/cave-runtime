// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Webhooks: a program elsewhere signs the body, so the server has to read it
//! before it knows from whom it is. [`Bodies`] says how much of that there is at
//! once.

use axum::body::{Body, Bytes};
use futures::StreamExt;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::timeout;

/// The longest webhook GitHub sends has 25 MB.
const LONGEST: usize = 25 * 1024 * 1024;
const KIB: usize = 1024;

/// The bodies that are in memory, until they are answered.
pub struct Bodies {
    /// One for each body.
    places: Arc<Semaphore>,
    /// One for each KiB.
    room: Arc<Semaphore>,
    longest: usize,
    time: Duration,
}

/// A body, and its share of the room.
pub struct Held {
    pub body: Bytes,
    _place: OwnedSemaphorePermit,
    _room: Option<OwnedSemaphorePermit>,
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
    /// Four of the longest ones, or 64 that are short.
    fn default() -> Self {
        Self::new(64, 4 * LONGEST, LONGEST, Duration::from_secs(60))
    }
}

impl Bodies {
    fn new(places: usize, room: usize, longest: usize, time: Duration) -> Self {
        Self {
            places: Arc::new(Semaphore::new(places)),
            room: Arc::new(Semaphore::new(room / KIB)),
            longest,
            time,
        }
    }

    pub async fn read(&self, body: Body) -> Result<Held, NotRead> {
        let place = self.places.clone().try_acquire_owned();
        let place = place.map_err(|_| NotRead::Full)?;
        let read = timeout(self.time, self.take_in(body)).await;
        let (body, room) = read.map_err(|_| NotRead::TooSlow)??;
        Ok(Held {
            body,
            _place: place,
            _room: room,
        })
    }

    async fn take_in(&self, body: Body) -> Result<(Bytes, Option<OwnedSemaphorePermit>), NotRead> {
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
                let more = u32::try_from(wanted - has / KIB).unwrap_or(u32::MAX);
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
            let held = bodies.read(body(parts)).await.ok().expect("room");
            assert_eq!(held.body, vec![7; parts.iter().sum()]);
        }
        let long = bodies.read(body(&[40 * KIB, 1])).await.err();
        assert_eq!(long, Some(NotRead::TooLong));
        let broken = Body::from_stream(stream::iter([Err::<Bytes, _>(io::Error::other("gone"))]));
        assert_eq!(bodies.read(broken).await.err(), Some(NotRead::Broken));
        assert_eq!(bodies.room.available_permits(), 64);
        assert_eq!(bodies.places.available_permits(), 3);
    }

    #[tokio::test]
    async fn all_together_have_a_limit() {
        let bodies = bodies();
        let first = bodies.read(body(&[40 * KIB])).await.ok().expect("room");
        let second = bodies.read(body(&[20 * KIB])).await.ok().expect("room");
        assert_eq!(
            bodies.read(body(&[8 * KIB])).await.err(),
            Some(NotRead::Full)
        );
        // It goes when the webhook is answered.
        drop(first);
        let third = bodies.read(body(&[8 * KIB])).await.ok().expect("room");
        let fourth = bodies.read(body(&[1])).await.ok().expect("room");
        assert_eq!(bodies.read(body(&[])).await.err(), Some(NotRead::Full));
        drop((second, third, fourth));
        assert_eq!(bodies.room.available_permits(), 64);
    }

    #[tokio::test]
    async fn a_body_that_does_not_come_is_not_waited_for() {
        let bodies = bodies();
        let never = Body::from_stream(stream::pending::<io::Result<Bytes>>());
        assert_eq!(bodies.read(never).await.err(), Some(NotRead::TooSlow));
        assert_eq!(bodies.places.available_permits(), 3);
    }
}
