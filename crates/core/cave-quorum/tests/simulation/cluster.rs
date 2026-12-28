// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A cluster in which everything goes wrong that can.
//!
//! Around each node there is what the program has around it: a disk, a store in
//! which kept changes are carried out, clients that wait for an answer, and
//! somebody who starts it again. There is no clock. Whatever could happen next is
//! drawn, so more happens here than clocks and networks allow.

use crate::draw::Draw;
use crate::promises::{Change, Looked, Promises, change_in, seen};
use cave_quorum::{
    AppendEntriesArgs, AppendEntriesReply, LogEntry, LogIndex, Node, NodeId, PersistentState,
    RequestVoteArgs, RequestVoteReply, Role, Step, Term,
};
use std::fmt::Debug;

/// What somebody does otherwise than the rules say: nothing, by default.
#[derive(Debug, Clone, Copy, Default)]
pub struct Otherwise {
    /// An answer to what a node has asked in an earlier term counts for it.
    pub late_answers_count: bool,
    /// What the disk has not taken is in the memory all the same.
    pub goes_on_without_the_disk: bool,
    /// A node that cannot read its disk begins like a new one.
    pub begins_like_a_new_one: bool,
    /// After a power cut a disk can have what it had before the last write.
    pub forgets_the_last_write: bool,
    /// A client is told that its change is kept when any entry with its index is.
    pub looks_at_the_index_only: bool,
    /// After a start a node carries out everything from the first entry on.
    pub begins_at_the_first_entry: bool,
    /// A leader takes no entry by itself, and waits for the next change.
    pub waits_for_the_next_change: bool,
}

#[derive(Debug, Clone)]
enum Message {
    AsksForAVote(RequestVoteArgs),
    Votes(RequestVoteReply),
    Appends(AppendEntriesArgs),
    /// With the entry in front of what was sent, and how many there were.
    HasAppended(AppendEntriesReply, LogIndex, usize),
}

#[derive(Debug, Clone)]
struct Letter {
    from: usize,
    to: usize,
    message: Message,
}

struct Machine {
    id: NodeId,
    /// `None` while it is off.
    node: Option<Node>,
    /// How often it was started.
    run: u32,
    /// How often it got a state by hand.
    by_hand: u32,
    disk: PersistentState,
    /// What the disk had before the last write.
    before: PersistentState,
    is_readable: bool,
    /// The disk does not take the next write.
    refuses: bool,
    /// The changes that were carried out, with their terms. It is on a disk, too.
    store: Vec<(Term, Change)>,
    /// Up to here the node has taken everything as kept in this run.
    kept: LogIndex,
    /// The clients that wait, each with the place of its change.
    clients: Vec<(LogIndex, Term, Change)>,
}

impl Machine {
    fn new(id: NodeId, members: &[NodeId]) -> Self {
        let disk = PersistentState::default();
        Self {
            id,
            node: Some(Node::new(id, members.to_vec(), disk.clone(), (0, 0))),
            run: 1,
            by_hand: 0,
            before: disk.clone(),
            disk,
            is_readable: true,
            refuses: false,
            store: Vec::new(),
            kept: 0,
            clients: Vec::new(),
        }
    }

    fn leads(&self) -> bool {
        let node = self.node.as_ref();
        node.is_some_and(|node| node.role == Role::Leader)
    }
}

/// How often things happen. Each run has a weather of its own.
struct Weather {
    // Against each other.
    deliver: usize,
    late_one_comes: usize,
    send: usize,
    time_is_up: usize,
    change: usize,
    carry_out: usize,
    stop: usize,
    start: usize,
    refuse: usize,
    cut: usize,
    heal: usize,
    // Of a thousand letters.
    late: usize,
    lost: usize,
    twice: usize,
    /// Of a thousand writes: a stop right before it, and one right behind it.
    stop_at_a_write: usize,
    /// Of a thousand stops.
    unreadable: usize,
    /// How many bytes a leader sends at once. A change has eight.
    most: usize,
}

impl Weather {
    fn drawn(draw: &mut Draw) -> Self {
        Self {
            deliver: draw.one_of(&[500, 1000, 2000]),
            late_one_comes: draw.one_of(&[10, 30]),
            send: draw.one_of(&[30, 60]),
            time_is_up: draw.one_of(&[10, 20, 40]),
            change: draw.one_of(&[20, 40]),
            carry_out: draw.one_of(&[20, 80]),
            stop: draw.one_of(&[0, 2, 10]),
            start: draw.one_of(&[20, 60]),
            refuse: draw.one_of(&[0, 2, 10]),
            cut: draw.one_of(&[0, 5, 10]),
            heal: draw.one_of(&[10, 30]),
            late: draw.one_of(&[0, 200, 400]),
            lost: draw.one_of(&[0, 50, 200]),
            twice: draw.one_of(&[0, 50, 200]),
            stop_at_a_write: draw.one_of(&[0, 5, 20]),
            unreadable: draw.one_of(&[0, 0, 300]),
            most: draw.one_of(&[0, 16, 1000]),
        }
    }
}

#[derive(Clone, Copy)]
enum Event {
    Deliver,
    LateOneComes,
    Send,
    TimeIsUp,
    Change,
    CarryOut,
    Stop,
    Start,
    Refuse,
    Cut,
    Heal,
}

/// What has happened in a run.
#[derive(Debug, Clone, Copy, Default)]
pub struct Count {
    pub leaders: usize,
    pub kept: usize,
    /// Clients that were told that their change is kept.
    pub told: usize,
    /// Those that were told that something else has the place of it.
    pub replaced: usize,
    pub stops: usize,
    pub refused: usize,
    pub cuts: usize,
    /// Nodes that got the state of the leader by hand.
    pub by_hand: usize,
}

impl Count {
    pub fn add(&mut self, other: &Self) {
        self.leaders += other.leaders;
        self.kept += other.kept;
        self.told += other.told;
        self.replaced += other.replaced;
        self.stops += other.stops;
        self.refused += other.refused;
        self.cuts += other.cuts;
        self.by_hand += other.by_hand;
    }
}

pub struct Cluster {
    draw: Draw,
    otherwise: Otherwise,
    weather: Weather,
    machines: Vec<Machine>,
    letters: Vec<Letter>,
    /// Those that take much longer than the others.
    late: Vec<Letter>,
    /// Nothing gets from one side to the other.
    side: Vec<usize>,
    promises: Promises,
    next_change: Change,
    pub count: Count,
    /// What has happened, if somebody wants to read it.
    pub story: Option<Vec<String>>,
}

/// Which promise, and how.
type Broken = String;

impl Cluster {
    pub fn new(seed: u64, otherwise: Otherwise) -> Self {
        let mut draw = Draw::new(seed);
        let nodes = draw.one_of(&[3, 5, 5]);
        let members: Vec<NodeId> = (1..=nodes as NodeId).collect();
        let machines = members.iter().map(|id| Machine::new(*id, &members));
        Self {
            machines: machines.collect(),
            weather: Weather::drawn(&mut draw),
            draw,
            otherwise,
            letters: Vec::new(),
            late: Vec::new(),
            side: vec![0; nodes],
            promises: Promises::default(),
            next_change: 1,
            count: Count::default(),
            story: None,
        }
    }

    fn tell(&mut self, what: impl FnOnce() -> String) {
        if let Some(story) = &mut self.story {
            story.push(what());
        }
    }

    fn is_more_than_half(&self, machines: usize) -> bool {
        machines > self.machines.len() / 2
    }

    // ── What comes next ──────────────────────────────────────────────────────

    pub fn step(&mut self) -> Result<(), Broken> {
        // Any of the machines.
        let at = self.draw.below(self.machines.len());
        match self.event() {
            Event::Deliver => self.deliver(),
            Event::LateOneComes => self.late_one_comes(),
            Event::Send => match self.a_leader() {
                Some(leader) => self.send(leader),
                None => Ok(()),
            },
            Event::TimeIsUp => {
                // Two of them wait less long than the others and lead more often.
                let at = if self.draw.is(700) { at % 2 } else { at };
                self.time_is_up(at)
            }
            Event::Change => match self.a_leader() {
                Some(leader) => self.change(leader),
                None => Ok(()),
            },
            Event::CarryOut => self.carry_out(at),
            Event::Stop => {
                self.stop(at);
                Ok(())
            }
            Event::Start => self.start(at),
            Event::Refuse => {
                self.machines[at].refuses = true;
                Ok(())
            }
            Event::Cut => {
                self.cut(at);
                Ok(())
            }
            Event::Heal => {
                self.side.fill(0);
                self.tell(|| "the network is whole".into());
                Ok(())
            }
        }
    }

    fn event(&mut self) -> Event {
        let w = &self.weather;
        let is_cut = self.side.contains(&1);
        let is_off = self.machines.iter().any(|m| m.node.is_none());
        let can = |is_so: bool, weight: usize| if is_so { weight } else { 0 };
        let events = [
            (Event::Deliver, can(!self.letters.is_empty(), w.deliver)),
            (
                Event::LateOneComes,
                can(!self.late.is_empty(), w.late_one_comes),
            ),
            (Event::Send, w.send),
            (Event::TimeIsUp, w.time_is_up),
            (Event::Change, w.change),
            (Event::CarryOut, w.carry_out),
            (Event::Stop, w.stop),
            (Event::Start, can(is_off, w.start)),
            (Event::Refuse, w.refuse),
            (Event::Cut, can(!is_cut, w.cut)),
            (Event::Heal, can(is_cut, w.heal)),
        ];
        let sum = events.iter().map(|(_, weight)| weight).sum();
        let mut drawn = self.draw.below(sum);
        for (event, weight) in events {
            if drawn < weight {
                return event;
            }
            drawn -= weight;
        }
        unreachable!("something is drawn")
    }

    /// Somebody who leads, or thinks so. There can be more than one.
    fn a_leader(&mut self) -> Option<usize> {
        let from = self.draw.below(self.machines.len());
        let mut all = (from..self.machines.len()).chain(0..from);
        all.find(|at| self.machines[*at].leads())
    }

    /// Cuts the network in two. Often a leader is on the smaller side: it goes on
    /// there for a while, and the others choose another one.
    fn cut(&mut self, at: usize) {
        match self.a_leader() {
            Some(leader) if self.draw.is(700) => {
                self.side[leader] = 1;
                if !self.is_more_than_half(2) {
                    self.side[at] = 1;
                }
            }
            _ => {
                for side in &mut self.side {
                    *side = self.draw.below(2);
                }
            }
        }
        self.count.cuts += 1;
        let side = self.side.clone();
        self.tell(|| format!("the network is cut: {side:?}"));
    }

    // ── Messages ─────────────────────────────────────────────────────────────

    fn posts(&mut self, from: usize, to: usize, message: Message) {
        let is_late = self.draw.is(self.weather.late);
        let pile = if is_late {
            &mut self.late
        } else {
            &mut self.letters
        };
        pile.push(Letter { from, to, message });
        // What nobody has taken by then is lost.
        if pile.len() > 30 {
            let which = self.draw.below(pile.len());
            pile.swap_remove(which);
        }
    }

    /// One of the letters that are on their way, whichever.
    fn deliver(&mut self) -> Result<(), Broken> {
        let which = self.draw.below(self.letters.len());
        let letter = if self.draw.is(self.weather.twice) {
            self.letters[which].clone()
        } else {
            self.letters.swap_remove(which)
        };
        if self.draw.is(self.weather.lost) {
            return Ok(());
        }
        self.arrives(letter)
    }

    /// Best an answer to somebody who leads, because it says what others have.
    fn late_one_comes(&mut self) -> Result<(), Broken> {
        let matters = |letter: &Letter| {
            matches!(letter.message, Message::HasAppended(..)) && self.machines[letter.to].leads()
        };
        let from = self.draw.below(self.late.len());
        let mut all = (from..self.late.len()).chain(0..from);
        let which = all.find(|which| matters(&self.late[*which]));
        let letter = self.late.swap_remove(which.unwrap_or(from));
        self.arrives(letter)
    }

    fn arrives(&mut self, letter: Letter) -> Result<(), Broken> {
        let Letter { from, to, message } = letter;
        let sender = self.machines[from].id;
        let Some(node) = &self.machines[to].node else {
            return Ok(());
        };
        if self.side[from] != self.side[to] {
            return Ok(());
        }
        let answer = match message {
            Message::AsksForAVote(args) => {
                let step = node.request_vote(&args);
                self.takes(to, step)?.map(Message::Votes)
            }
            Message::Appends(args) => {
                let (prev, entries) = (args.prev_log_index, args.entries.len());
                let step = node.append_entries(args);
                let reply = self.takes(to, step)?;
                reply.map(|reply| Message::HasAppended(reply, prev, entries))
            }
            Message::Votes(reply) => {
                let step = node.vote_reply(sender, &reply);
                self.takes(to, step)?;
                None
            }
            Message::HasAppended(mut reply, prev, entries) => {
                if self.otherwise.late_answers_count {
                    reply.term = reply.term.max(node.persistent.current_term);
                }
                let step = node.append_reply(sender, &reply, prev, entries);
                self.takes(to, step)?;
                None
            }
        };
        if let Some(Message::Votes(reply)) = &answer
            && reply.vote_granted
        {
            self.votes(to, reply.term, sender)?;
        }
        if let Some(message) = answer {
            self.posts(to, from, message);
        }
        Ok(())
    }

    fn votes(&mut self, at: usize, term: Term, whom: NodeId) -> Result<(), Broken> {
        let voter = (self.machines[at].id, self.machines[at].by_hand);
        self.promises.votes(voter, term, whom)
    }

    /// The leader sends what the others lack.
    fn send(&mut self, at: usize) -> Result<(), Broken> {
        let Some(node) = &self.machines[at].node else {
            return Ok(());
        };
        for (to, args) in node.appends(self.weather.most) {
            self.posts(at, to as usize - 1, Message::Appends(args));
        }
        Ok(())
    }

    fn time_is_up(&mut self, at: usize) -> Result<(), Broken> {
        let Some(node) = &self.machines[at].node else {
            return Ok(());
        };
        let step = node.election_timeout();
        for (to, args) in self.takes(at, step)?.unwrap_or_default() {
            self.votes(at, args.term, args.candidate_id)?;
            self.posts(at, to as usize - 1, Message::AsksForAVote(args));
        }
        Ok(())
    }

    // ── The disk ─────────────────────────────────────────────────────────────

    /// Writes what `step` has to write, and gives the answer when it is there. The
    /// disk can say no, and the machine can stop before that and behind it.
    fn takes<A: Debug>(&mut self, at: usize, step: Step<A>) -> Result<Option<A>, Broken> {
        // Up to here the log is one that was looked at.
        let mut known = self.machines[at].disk.log.len() as LogIndex;
        if let Some(write) = &step.write {
            if self.draw.is(self.weather.stop_at_a_write) {
                self.stop(at);
                return Ok(None);
            }
            let machine = &mut self.machines[at];
            if std::mem::take(&mut machine.refuses) {
                if let (true, Some(node)) =
                    (self.otherwise.goes_on_without_the_disk, &mut machine.node)
                {
                    let _ = node.take(step);
                }
                self.count.refused += 1;
                let id = machine.id;
                self.tell(|| format!("the disk of node {id} refuses a write"));
                return Ok(None);
            }
            known = known.min(write.keep);
            if self.otherwise.forgets_the_last_write {
                machine.before = machine.disk.clone();
            }
            machine.disk.change(write.clone());
            if self.draw.is(self.weather.stop_at_a_write) {
                self.stop(at);
                return Ok(None);
            }
        }
        let Some(node) = &mut self.machines[at].node else {
            return Ok(None);
        };
        let answer = node.take(step);
        self.looks(at, known)?;
        if self.story.is_some() {
            let what = format!("{}, and says {answer:?}", self.portrait(at));
            self.tell(|| what);
        }
        Ok(Some(answer))
    }

    /// Looks whether the promises are kept after a step of a node.
    fn looks(&mut self, at: usize, known: LogIndex) -> Result<(), Broken> {
        let machine = &mut self.machines[at];
        let Some(node) = &machine.node else {
            return Ok(());
        };
        let before = self.promises.kept().len();
        self.promises.look(&Looked {
            node,
            run: machine.run,
            known,
            kept: machine.kept,
        })?;
        machine.kept = node.commit_index;
        // What counts as kept for the first time is on more than half of the disks.
        for (place, (entry, _)) in self.promises.kept().iter().enumerate().skip(before) {
            let has = |machine: &&Machine| seen(&machine.disk.log, place) == Some(*entry);
            let disks = self.machines.iter().filter(has).count();
            if !self.is_more_than_half(disks) {
                return Err(format!(
                    "node {} takes {entry:?} as kept at {}, and that is on {disks} of {} disks",
                    self.machines[at].id,
                    place + 1,
                    self.machines.len()
                ));
            }
        }
        self.knows_the_others(at)
    }

    /// What a leader takes for the log of another node is there, as long as that
    /// one has not heard of a later term.
    fn knows_the_others(&self, at: usize) -> Result<(), Broken> {
        let node = match &self.machines[at].node {
            Some(node) if node.role == Role::Leader => node,
            _ => return Ok(()),
        };
        let term = node.persistent.current_term;
        for other in &self.machines {
            let index = node.match_index.get(&other.id).copied().unwrap_or(0);
            let entry = node.persistent.log_at(index);
            let is_there = entry.is_none_or(|entry| other.disk.has(index, entry.term));
            if !is_there && other.disk.current_term <= term {
                return Err(format!(
                    "node {} leads in term {term} and thinks that node {} has its log up to \
                     {index}",
                    node.local_id, other.id
                ));
            }
        }
        Ok(())
    }

    /// The node as somebody would describe it, with its last entries.
    fn portrait(&self, at: usize) -> String {
        let machine = &self.machines[at];
        let Some(node) = &machine.node else {
            return format!("node {} is off", machine.id);
        };
        let state = &node.persistent;
        let last = state.log.iter().skip(state.log.len().saturating_sub(4));
        let entry = |e: &LogEntry| format!("{}: {} from term {}", e.index, change_in(e), e.term);
        let last: Vec<String> = last.map(entry).collect();
        format!(
            "node {} is {:?} in term {} with the vote for {:?}, has [{}], {} kept",
            machine.id,
            node.role,
            state.current_term,
            state.voted_for,
            last.join(", "),
            node.commit_index
        )
    }

    // ── Changes and clients ──────────────────────────────────────────────────

    fn change(&mut self, at: usize) -> Result<(), Broken> {
        let Some(node) = &self.machines[at].node else {
            return Ok(());
        };
        let (change, term) = (self.next_change, node.persistent.current_term);
        let Some(step) = node.propose(change.to_le_bytes().to_vec()) else {
            return Ok(());
        };
        self.next_change += 1;
        if let Some(index) = self.takes(at, step)? {
            self.machines[at].clients.push((index, term, change));
        }
        Ok(())
    }

    /// The store gets what is kept, and the clients that wait for it an answer.
    fn carry_out(&mut self, at: usize) -> Result<(), Broken> {
        let machine = &mut self.machines[at];
        let Some(node) = &mut machine.node else {
            return Ok(());
        };
        for entry in node.take_committed_entries() {
            let there = machine.store.len();
            if entry.index != there as LogIndex + 1 {
                return Err(format!(
                    "node {} carries out the entry {}, and has {there} already",
                    machine.id, entry.index
                ));
            }
            machine.store.push((entry.term, change_in(&entry)));
        }
        let is_done = |client: &(LogIndex, Term, Change)| client.0 <= node.last_applied;
        let clients = std::mem::take(&mut machine.clients);
        let (done, waiting) = clients.into_iter().partition::<Vec<_>, _>(is_done);
        machine.clients = waiting;
        for (index, term, change) in done {
            let is_it = self.otherwise.looks_at_the_index_only || node.persistent.has(index, term);
            let ((_, kept), _) = self.promises.kept()[index as usize - 1];
            if is_it != (kept == change) {
                let told = if is_it { "kept" } else { "replaced" };
                return Err(format!(
                    "whoever wants the change {change} is told that it is {told}, and {kept} is \
                     kept in its place, {index}"
                ));
            }
            match is_it {
                true => self.count.told += 1,
                false => self.count.replaced += 1,
            }
        }
        Ok(())
    }

    // ── Stops and starts ─────────────────────────────────────────────────────

    fn stop(&mut self, at: usize) {
        if self.machines[at].node.is_none() {
            return;
        }
        // Without more than half of the disks nobody can know what was kept.
        let others = self.machines.iter().filter(|m| m.is_readable).count() - 1;
        let breaks = self.is_more_than_half(others) && self.draw.is(self.weather.unreadable);
        let is_a_power_cut = self.otherwise.forgets_the_last_write && self.draw.is(500);
        let machine = &mut self.machines[at];
        machine.node = None;
        machine.clients.clear();
        if breaks {
            machine.is_readable = false;
        }
        if is_a_power_cut {
            machine.disk = machine.before.clone();
        }
        self.count.stops += 1;
        let (id, readable) = (machine.id, machine.is_readable);
        self.tell(|| format!("node {id} stops, and its disk can be read: {readable}"));
    }

    fn start(&mut self, at: usize) -> Result<(), Broken> {
        if self.machines[at].node.is_some() {
            return Ok(());
        }
        if !self.machines[at].is_readable {
            if self.otherwise.begins_like_a_new_one {
                self.machines[at].disk = PersistentState::default();
                self.machines[at].store.clear();
            } else if !self.gets_a_state_by_hand(at) {
                return Ok(());
            }
        }
        let members = self.machines.iter().map(|m| m.id).collect();
        let machine = &mut self.machines[at];
        let applied = match machine.store.last() {
            Some((term, _)) if !self.otherwise.begins_at_the_first_entry => {
                (machine.store.len() as LogIndex, *term)
            }
            _ => (0, 0),
        };
        let node = Node::new(machine.id, members, machine.disk.clone(), applied);
        machine.is_readable = true;
        machine.before = machine.disk.clone();
        machine.run += 1;
        machine.kept = node.commit_index;
        machine.node = Some(node);
        let id = machine.id;
        self.tell(|| format!("node {id} starts"));
        self.looks(at, 0)
    }

    /// What docs/runbook/04-kubernetes-infrastructure.md says about a state that
    /// nobody can read: when more than half of the nodes run, and all that run name
    /// the same leader and the same term, the node gets the state of that leader.
    fn gets_a_state_by_hand(&mut self, at: usize) -> bool {
        let running = self.machines.iter().filter_map(|m| m.node.as_ref());
        let say = running.map(|node| (node.leader_id, node.persistent.current_term));
        let say: Vec<_> = say.collect();
        let agree = say.iter().all(|one| *one == say[0]);
        let leader = self.machines.iter().position(Machine::leads);
        let Some(leader) = leader.filter(|_| agree && self.is_more_than_half(say.len())) else {
            return false;
        };
        self.machines[at].disk = self.machines[leader].disk.clone();
        self.machines[at].by_hand += 1;
        self.count.by_hand += 1;
        let (id, leader) = (self.machines[at].id, self.machines[leader].id);
        self.tell(|| format!("node {id} gets the state of node {leader}"));
        true
    }

    // ── The end ──────────────────────────────────────────────────────────────

    /// The weather is good again and all nodes run. After a while they have the same
    /// log, and all of it is kept and carried out.
    pub fn ends_well(&mut self) -> Result<(), Broken> {
        self.side.fill(0);
        self.letters.clear();
        self.weather.late = 0;
        self.weather.stop_at_a_write = 0;
        for machine in &mut self.machines {
            machine.refuses = false;
        }
        for round in 0..200 {
            for at in 0..self.machines.len() {
                self.start(at)?;
            }
            // Of several that think so, the one with the last term leads.
            let leaders = (0..self.machines.len()).filter(|at| self.machines[*at].leads());
            let leader = leaders.max_by_key(|at| self.machines[*at].disk.current_term);
            match leader {
                None => self.time_is_up(round % self.machines.len())?,
                Some(leader) => {
                    let node = self.machines[leader].node.as_ref();
                    let needs_one = node.is_some_and(Node::needs_an_entry);
                    if needs_one && !self.otherwise.waits_for_the_next_change {
                        self.change(leader)?;
                    }
                    self.send(leader)?;
                }
            }
            while !self.letters.is_empty() {
                let letter = self.letters.remove(0);
                self.arrives(letter)?;
            }
            for at in 0..self.machines.len() {
                self.carry_out(at)?;
            }
            if self.is_settled() {
                self.count.leaders = self.promises.leaders();
                self.count.kept = self.promises.kept().len();
                return Ok(());
            }
        }
        Err("the nodes do not come to the same log with all of it carried out".into())
    }

    fn is_settled(&self) -> bool {
        let first = &self.machines[0];
        let is_like_it = |machine: &Machine| {
            machine.node.is_some()
                && machine.disk.log == first.disk.log
                && machine.store.len() == first.disk.log.len()
                && machine.store == first.store
        };
        !first.store.is_empty() && self.machines.iter().all(is_like_it)
    }
}
