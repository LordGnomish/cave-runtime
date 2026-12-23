// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! How fast somebody can try passwords.
//!
//! Every wrong try makes the next ones from the same address wait longer, up to
//! [`LONGEST`]. A great many wrong tries from everywhere together make everybody
//! wait a little. Nobody is ever locked out, and no name is counted: whoever
//! knows the name of somebody could keep them out with it.
//!
//! Whoever waits takes no place from anybody at another address: what counts
//! for all together is only how many passwords are looked at. So the right one
//! gets in after the wait, also while many others try. They are looked at in the
//! order in which they come from the wait, a few at once. Where there are too many
//! all the same, the next one hears it ([`TooMany`]) and tries again.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;

/// How many wrong tries in a row nobody waits for: a person mistypes.
const FREE: u32 = 3;
const FIRST: Duration = Duration::from_millis(500);
/// The longest wait for the tries of one address.
pub const LONGEST: Duration = Duration::from_secs(8);
/// How often one wrong try of an address is forgotten.
const FORGET: Duration = Duration::from_secs(60);

/// From how many wrong tries of everybody on everybody waits, and how long. One
/// is forgotten every second.
const OF_ALL: [(u32, Duration); 2] = [(200, Duration::from_secs(2)), (100, Duration::from_secs(1))];
const FORGET_OF_ALL: Duration = Duration::from_secs(1);

/// How many tries of one address can be here at once, with those that wait.
const AT_ONCE: usize = 256;
/// How many tries of all together have waited, and are looked at or are next.
const ALL_AT_ONCE: usize = 1024;
/// How many addresses are kept.
const ADDRESSES: usize = 10_000;

/// There are as many tries already as there can be.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("too many tries at once: try again in {} seconds", LONGEST.as_secs())]
pub struct TooMany;

/// Wrong tries, of which one is forgotten every so often.
struct Wrong {
    count: u32,
    /// When one was forgotten last, or the first one came.
    since: Instant,
}

impl Wrong {
    fn none() -> Self {
        Self {
            count: 0,
            since: Instant::now(),
        }
    }

    fn now(&mut self, forget: Duration) -> u32 {
        let passed = self.since.elapsed().as_nanos() / forget.as_nanos();
        let passed = u32::try_from(passed).unwrap_or(u32::MAX);
        if passed >= self.count {
            *self = Self::none();
        } else {
            self.count -= passed;
            self.since += forget * passed;
        }
        self.count
    }

    fn one_more(&mut self, forget: Duration, most: u32) {
        self.count = (self.now(forget) + 1).min(most);
    }
}

/// How long the next try waits after `wrong` ones.
fn wait_after(wrong: u32) -> Duration {
    match wrong.checked_sub(FREE) {
        None => Duration::ZERO,
        Some(more) => (FIRST * 2_u32.pow(more.min(10))).min(LONGEST),
    }
}

/// The number of wrong tries after which the wait gets no longer.
fn most() -> u32 {
    (FREE..)
        .find(|wrong| wait_after(*wrong) == LONGEST)
        .unwrap_or(FREE)
}

struct Address {
    wrong: Wrong,
    /// How many tries are here now.
    here: usize,
}

struct State {
    addresses: HashMap<Option<IpAddr>, Address>,
    wrong: Wrong,
    /// How many have waited, and their password is looked at.
    looked_at: usize,
}

/// Counts the tries. A copy counts together with the one it is of.
#[derive(Clone)]
pub struct Pace {
    state: Arc<Mutex<State>>,
    /// One for each password that is looked at.
    places: Arc<Semaphore>,
}

/// As many at once as [`crate::passwords`] checks, so that nobody has to wait
/// there: there is room for others.
impl Default for Pace {
    fn default() -> Self {
        Self::new(crate::passwords::at_once())
    }
}

impl Pace {
    /// One that lets somebody look at `at_once` passwords together.
    pub fn new(at_once: usize) -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                addresses: HashMap::new(),
                wrong: Wrong::none(),
                looked_at: 0,
            })),
            places: Arc::new(Semaphore::new(at_once)),
        }
    }

    /// Comes back when somebody at the address `from` may try. The tries of
    /// those whose address nobody knows count together.
    pub async fn begin(&self, from: Option<IpAddr>) -> Result<Try, TooMany> {
        let (mut place, wait) = self.come(from.map(network))?;
        // Whoever goes away here gives the place back, and has tried nothing.
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
        place.next()?;
        let looks = self.places.clone().acquire_owned().await;
        let _looks = looks.map_err(|_| TooMany)?;
        Ok(Try {
            place,
            _looks,
            right: false,
        })
    }

    /// How many addresses are kept.
    pub fn addresses(&self) -> usize {
        self.state().addresses.len()
    }

    fn come(&self, from: Option<IpAddr>) -> Result<(Place, Duration), TooMany> {
        let mut state = self.state();
        let here = state.addresses.get(&from).map_or(0, |a| a.here);
        if here >= AT_ONCE {
            return Err(TooMany);
        }
        if !state.addresses.contains_key(&from) {
            state.make_room();
        }
        let address = state.addresses.entry(from).or_insert_with(|| Address {
            wrong: Wrong::none(),
            here: 0,
        });
        address.here += 1;
        let of_address = wait_after(address.wrong.now(FORGET));
        let wrong = state.wrong.now(FORGET_OF_ALL);
        let of_all = OF_ALL.iter().find(|(from, _)| wrong >= *from);
        let of_all = of_all.map_or(Duration::ZERO, |(_, wait)| *wait);
        let place = Place {
            pace: self.clone(),
            from,
            is_looked_at: false,
        };
        Ok((place, of_address.max(of_all)))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // Numbers, which are right enough after whatever happened.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl State {
    fn make_room(&mut self) {
        if self.addresses.len() < ADDRESSES {
            return;
        }
        self.addresses
            .retain(|_, address| address.here > 0 || address.wrong.now(FORGET) > 0);
        if self.addresses.len() < ADDRESSES {
            return;
        }
        let gone = self.addresses.iter().filter(|(_, a)| a.here == 0);
        // Those with the fewest wrong tries, and of these the oldest. Many at
        // once: this looks at all of them.
        let mut gone: Vec<_> = gone
            .map(|(from, a)| (a.wrong.count, a.wrong.since, *from))
            .collect();
        gone.sort_by_key(|(count, since, _)| (*count, *since));
        for (.., from) in gone.into_iter().take(ADDRESSES / 10) {
            self.addresses.remove(&from);
        }
    }
}

struct Place {
    pace: Pace,
    from: Option<IpAddr>,
    is_looked_at: bool,
}

impl Place {
    /// After the wait.
    fn next(&mut self) -> Result<(), TooMany> {
        let mut state = self.pace.state();
        if state.looked_at >= ALL_AT_ONCE {
            return Err(TooMany);
        }
        state.looked_at += 1;
        self.is_looked_at = true;
        Ok(())
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut state = self.pace.state();
        state.looked_at -= usize::from(self.is_looked_at);
        if let Some(address) = state.addresses.get_mut(&self.from) {
            address.here -= 1;
        }
    }
}

/// One try. It counts as a wrong one unless [`Try::right`] says that it was
/// not, also when somebody goes away before there is an answer.
#[must_use]
pub struct Try {
    place: Place,
    _looks: OwnedSemaphorePermit,
    right: bool,
}

impl Try {
    pub fn right(mut self) {
        self.right = true;
    }
}

impl Drop for Try {
    fn drop(&mut self) {
        if self.right {
            return;
        }
        let mut state = self.place.pace.state();
        let most_of_all = OF_ALL[0].0;
        state.wrong.one_more(FORGET_OF_ALL, most_of_all);
        if let Some(address) = state.addresses.get_mut(&self.place.from) {
            address.wrong.one_more(FORGET, most());
        }
    }
}

/// What counts as one address: with IPv6 a network of 64 bits, which is what
/// one customer has at least (RFC 6177).
fn network(address: IpAddr) -> IpAddr {
    match address.to_canonical() {
        IpAddr::V6(address) => {
            let network = u128::from(address) >> 64 << 64;
            Ipv6Addr::from(network).into()
        }
        address => address,
    }
}
