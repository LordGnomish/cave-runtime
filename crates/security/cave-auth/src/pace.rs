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
//! gets in after the wait, also while many others try. A few are looked at at
//! once, and the addresses take turns with one try of each. Where there are too many
//! all the same, the next one hears it ([`TooMany`]) and tries again.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv6Addr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::Instant;

/// Which wrong tries count together, and from how many on.
struct Rule {
    /// How many nobody waits for: a person mistypes.
    free: u32,
    /// How often one is forgotten.
    forget: Duration,
}

/// The tries of one address.
const ONE: Rule = Rule {
    free: 3,
    forget: Duration::from_secs(60),
};
/// The tries of a network of IPv6 with 56 bits, which one customer has as often
/// as one of 64 (RFC 6177). There can be others in it, so it takes ten times as
/// many.
const NEIGHBOURS: Rule = Rule {
    free: 10 * ONE.free,
    forget: Duration::from_secs(6),
};

const FIRST: Duration = Duration::from_millis(500);
/// The longest wait for the tries of one address.
pub const LONGEST: Duration = Duration::from_secs(8);

/// From how many wrong tries of everybody on everybody waits, and how long. One
/// is forgotten every second.
const OF_ALL: [(u32, Duration); 2] = [(200, Duration::from_secs(2)), (100, Duration::from_secs(1))];
const FORGET_OF_ALL: Duration = Duration::from_secs(1);

/// How many tries of one address, or of its neighbours, can be here at once,
/// with those that wait.
const AT_ONCE: usize = 256;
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

impl Rule {
    /// How long the next try waits after `wrong` ones.
    fn wait_after(&self, wrong: u32) -> Duration {
        match wrong.checked_sub(self.free) {
            None => Duration::ZERO,
            Some(more) => (FIRST * 2_u32.pow(more.min(10))).min(LONGEST),
        }
    }

    /// The number of wrong tries after which the wait gets no longer.
    fn most(&self) -> u32 {
        (self.free..)
            .find(|wrong| self.wait_after(*wrong) == LONGEST)
            .unwrap_or(self.free)
    }
}

/// Whose tries count together.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Group {
    /// Those whose address nobody knows.
    Unknown,
    One(IpAddr),
    Neighbours(Ipv6Addr),
}

impl Group {
    fn rule(self) -> &'static Rule {
        match self {
            Self::Neighbours(_) => &NEIGHBOURS,
            _ => &ONE,
        }
    }
}

/// The groups of somebody at `from`; the last one is who takes turns with
/// others. With IPv6 one address is a network of 64 bits, which is what one
/// customer has at least (RFC 6177).
fn groups(from: Option<IpAddr>) -> Vec<Group> {
    let network = |address: Ipv6Addr, bits: u32| {
        let rest = 128 - bits;
        Ipv6Addr::from(u128::from(address) >> rest << rest)
    };
    match from.map(|from| from.to_canonical()) {
        None => vec![Group::Unknown],
        Some(IpAddr::V6(address)) => vec![
            Group::One(network(address, 64).into()),
            Group::Neighbours(network(address, 56)),
        ],
        Some(address) => vec![Group::One(address)],
    }
}

struct Tries {
    wrong: Wrong,
    /// How many are here now.
    here: usize,
}

struct State {
    groups: HashMap<Group, Tries>,
    wrong: Wrong,
    /// How many more passwords can be looked at now.
    free: usize,
    /// Who is next, and those behind them at the same address. None of them is
    /// empty.
    next: VecDeque<(Group, VecDeque<oneshot::Sender<()>>)>,
}

/// Counts the tries. A copy counts together with the one it is of.
#[derive(Clone)]
pub struct Pace(Arc<Mutex<State>>);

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
        Self(Arc::new(Mutex::new(State {
            groups: HashMap::new(),
            wrong: Wrong::none(),
            free: at_once,
            next: VecDeque::new(),
        })))
    }

    /// Comes back when somebody at the address `from` may try. The tries of
    /// those whose address nobody knows count together.
    pub async fn begin(&self, from: Option<IpAddr>) -> Result<Try, TooMany> {
        let (place, wait) = self.come(groups(from))?;
        // Whoever goes away here gives the place back, and has tried nothing.
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
        let turn = self.turn(place.takes_turns()).await;
        Ok(Try {
            place,
            _turn: turn,
            right: false,
        })
    }

    /// How many addresses are kept.
    pub fn addresses(&self) -> usize {
        self.state().groups.len()
    }

    fn come(&self, groups: Vec<Group>) -> Result<(Place, Duration), TooMany> {
        let mut state = self.state();
        let here = |group| state.groups.get(group).map_or(0, |tries| tries.here);
        if groups.iter().any(|group| here(group) >= AT_ONCE) {
            return Err(TooMany);
        }
        if groups.iter().any(|group| !state.groups.contains_key(group)) {
            state.make_room();
        }
        let wrong = state.wrong.now(FORGET_OF_ALL);
        let of_all = OF_ALL.iter().find(|(from, _)| wrong >= *from);
        let mut wait = of_all.map_or(Duration::ZERO, |(_, wait)| *wait);
        for group in &groups {
            let tries = state.groups.entry(*group).or_insert_with(|| Tries {
                wrong: Wrong::none(),
                here: 0,
            });
            tries.here += 1;
            let rule = group.rule();
            wait = wait.max(rule.wait_after(tries.wrong.now(rule.forget)));
        }
        let pace = self.clone();
        Ok((Place { pace, groups }, wait))
    }

    /// Comes back when it is the turn of `group`.
    async fn turn(&self, group: Group) -> Turn {
        let comes = {
            let mut state = self.state();
            if state.free > 0 {
                state.free -= 1;
                return Turn(self.clone());
            }
            let (go, comes) = oneshot::channel();
            match state.next.iter_mut().find(|(of, _)| *of == group) {
                Some((_, behind)) => behind.push_back(go),
                None => state.next.push_back((group, [go].into())),
            }
            comes
        };
        let mut waiting = Waiting {
            pace: self,
            comes: Some(comes),
        };
        if let Some(comes) = &mut waiting.comes {
            // The other end is there for as long as the state, which this has.
            let _ = comes.await;
        }
        waiting.comes = None;
        Turn(self.clone())
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // Numbers, which are right enough after whatever happened.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl State {
    /// Somebody is done: the next one may go, or there is a place more.
    fn done(&mut self) {
        while let Some((group, mut behind)) = self.next.pop_front() {
            let go = behind.pop_front();
            if !behind.is_empty() {
                self.next.push_back((group, behind));
            }
            // Whoever has gone away meanwhile does not take the turn.
            if go.is_some_and(|go| go.send(()).is_ok()) {
                return;
            }
        }
        self.free += 1;
    }

    fn make_room(&mut self) {
        if self.groups.len() < ADDRESSES {
            return;
        }
        self.groups
            .retain(|group, tries| tries.here > 0 || tries.wrong.now(group.rule().forget) > 0);
        if self.groups.len() < ADDRESSES {
            return;
        }
        let gone = self.groups.iter().filter(|(_, tries)| tries.here == 0);
        // Those with the fewest wrong tries, and of these the oldest. Many at
        // once: this looks at all of them.
        let mut gone: Vec<_> = gone
            .map(|(group, tries)| (tries.wrong.count, tries.wrong.since, *group))
            .collect();
        gone.sort_by_key(|(count, since, _)| (*count, *since));
        for (.., group) in gone.into_iter().take(ADDRESSES / 10) {
            self.groups.remove(&group);
        }
    }
}

/// Somebody who waits for a turn.
struct Waiting<'a> {
    pace: &'a Pace,
    comes: Option<oneshot::Receiver<()>>,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let Some(comes) = &mut self.comes else {
            return;
        };
        comes.close();
        // The turn has come at the moment of going away: it is for the next.
        if comes.try_recv().is_ok() {
            self.pace.state().done();
        }
    }
}

/// The right to look at a password.
struct Turn(Pace);

impl Drop for Turn {
    fn drop(&mut self) {
        self.0.state().done();
    }
}

struct Place {
    pace: Pace,
    groups: Vec<Group>,
}

impl Place {
    fn takes_turns(&self) -> Group {
        self.groups.last().copied().unwrap_or(Group::Unknown)
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut state = self.pace.state();
        for group in &self.groups {
            if let Some(tries) = state.groups.get_mut(group) {
                tries.here -= 1;
            }
        }
    }
}

/// One try. It counts as a wrong one unless [`Try::right`] says that it was
/// not, also when somebody goes away before there is an answer.
#[must_use]
pub struct Try {
    place: Place,
    _turn: Turn,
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
        for group in &self.place.groups {
            let rule = group.rule();
            if let Some(tries) = state.groups.get_mut(group) {
                tries.wrong.one_more(rule.forget, rule.most());
            }
        }
    }
}
