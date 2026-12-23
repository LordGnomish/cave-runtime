// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! From a question to an answer, or to the question that has to be asked
//! outside.

use super::ClusterDnsError;
use super::names::{Found, Names, Target};
use super::wire::{self, Question};
use hickory_proto::op::{Edns, Message, MessageType, OpCode, Query, ResponseCode};
use hickory_proto::rr::rdata::{A, AAAA, CNAME, NS, PTR, SOA, SRV, TXT};
use hickory_proto::rr::{DNSClass, Name, RData, Record, RecordType};
use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::{SystemTime, UNIX_EPOCH};

/// The version of the specification (its section 2.2), and how long that
/// answer holds.
const VERSION: &str = "1.1.0";
const VERSION_TTL: u32 = 28800;
/// How many names a name can lead over.
const LONGEST_CHAIN: usize = 8;

pub(super) struct Zone {
    /// In lower case, without the root.
    labels: Vec<Vec<u8>>,
    name: Name,
    ttl: u32,
    pods_by_address: bool,
    addresses: Vec<IpAddr>,
}

/// An answer of this server.
#[derive(Debug, Default)]
pub(super) struct Records {
    pub(super) code: u16,
    authoritative: bool,
    /// Something is missing that a question over TCP would bring.
    pub(super) cut: bool,
    pub(super) answers: Vec<Record>,
    pub(super) authorities: Vec<Record>,
    additionals: Vec<Record>,
}

#[derive(Debug)]
pub(super) enum Decision {
    Answer(Records),
    /// The name is not of the cluster.
    Outside,
    /// The names so far lead to one that is not of the cluster.
    Follow(Records, Name),
}

impl Records {
    fn code(code: ResponseCode) -> Self {
        Self {
            code: code.into(),
            ..Self::default()
        }
    }

    /// The bytes for a client, with as many records as fit into `limit`.
    pub(super) fn encode(self, question: &Question, limit: usize) -> Vec<u8> {
        let mut message = Message::new(question.id, MessageType::Response, OpCode::Query);
        message.metadata.response_code = self.code.into();
        message.metadata.authoritative = self.authoritative;
        message.metadata.truncation = self.cut;
        message.metadata.recursion_desired = question.recursion_desired;
        message.metadata.recursion_available = true;
        message.metadata.checking_disabled = question.checking_disabled;
        let kind = RecordType::from(question.kind);
        let mut query = Query::query(question.record_name(), kind);
        query.set_query_class(DNSClass::from(question.class));
        message.add_query(query);
        message.answers = self.answers;
        message.authorities = self.authorities;
        message.additionals = self.additionals;
        if question.edns.is_some() {
            let mut edns = Edns::new();
            edns.set_max_payload(wire::DATAGRAM).set_version(0);
            edns.set_dnssec_ok(question.wants_dnssec());
            message.set_edns(edns);
        }
        let encode = |message: &Message| message.to_vec();
        let Ok(bytes) = encode(&message) else {
            return question.failure(ResponseCode::ServFail);
        };
        if bytes.len() <= limit {
            return bytes;
        }
        // What is only added for convenience goes first, without a word.
        message.additionals.clear();
        if let Ok(bytes) = encode(&message) {
            if bytes.len() <= limit {
                return bytes;
            }
        }
        message.metadata.truncation = true;
        let all = std::mem::take(&mut message.answers);
        let (mut fits, mut too_many) = (0, all.len());
        let mut best = question.failure(ResponseCode::ServFail);
        loop {
            let count = (fits + too_many) / 2;
            message.answers = all[..count].to_vec();
            match encode(&message) {
                Ok(bytes) if bytes.len() <= limit => {
                    fits = count;
                    best = bytes;
                }
                _ => too_many = count,
            }
            if too_many <= fits + 1 {
                if fits == 0 {
                    message.answers.clear();
                    best = encode(&message).unwrap_or(best);
                }
                return best;
            }
        }
    }
}

fn address_record(name: Name, ttl: u32, ip: IpAddr) -> Record {
    let data = match ip {
        IpAddr::V4(ip) => RData::A(A(ip)),
        IpAddr::V6(ip) => RData::AAAA(AAAA(ip)),
    };
    Record::from_rdata(name, ttl, data)
}

/// The address that a name below `in-addr.arpa` or `ip6.arpa` stands for,
/// and the number of labels of that zone.
fn address_of(labels: &[Vec<u8>]) -> Option<IpAddr> {
    let texts: Vec<&str> = labels
        .iter()
        .map(|label| std::str::from_utf8(label).ok())
        .collect::<Option<_>>()?;
    match texts.as_slice() {
        [bytes @ .., "in-addr", "arpa"] if bytes.len() == 4 => {
            let text: Vec<&str> = bytes.iter().rev().copied().collect();
            text.join(".").parse::<Ipv4Addr>().ok().map(IpAddr::V4)
        }
        [digits @ .., "ip6", "arpa"] if digits.len() == 32 => {
            let mut number = 0u128;
            for digit in digits.iter().rev() {
                if digit.len() != 1 {
                    return None;
                }
                number = number << 4 | u128::from_str_radix(digit, 16).ok()?;
            }
            Some(IpAddr::V6(Ipv6Addr::from(number)))
        }
        _ => None,
    }
}

impl Zone {
    pub(super) fn new(
        zone: &str,
        ttl: u32,
        pods_by_address: bool,
        addresses: Vec<IpAddr>,
    ) -> Result<Self, ClusterDnsError> {
        let error = |reason: String| ClusterDnsError::Zone {
            zone: zone.into(),
            reason,
        };
        let lower = zone.trim_end_matches('.').to_ascii_lowercase();
        let name = Name::from_ascii(format!("{lower}.")).map_err(|e| error(e.to_string()))?;
        if name.is_root() {
            return Err(error("it is empty".into()));
        }
        // The longest name of a service has to fit in front of it.
        if name.len() > 100 {
            return Err(error("it is longer than 100 characters".into()));
        }
        Ok(Self {
            labels: name.iter().map(<[u8]>::to_vec).collect(),
            name,
            ttl,
            pods_by_address,
            addresses,
        })
    }

    /// A name in this zone.
    fn below(&self, labels: &str) -> Name {
        let name = Name::from_ascii(labels).and_then(|n| n.append_domain(&self.name));
        name.unwrap_or_else(|_| self.name.clone())
    }

    fn soa(&self, zone: Name) -> Record {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let serial = now.map_or(1, |d| d.as_secs() as u32);
        let (server, contact) = (self.below("ns.dns"), self.below("hostmaster"));
        let soa = SOA::new(server, contact, serial, 7200, 1800, 86400, self.ttl);
        Record::from_rdata(zone, self.ttl, RData::SOA(soa))
    }

    /// No records, and for how long that holds.
    fn negative(&self, code: ResponseCode, zone: Name) -> Records {
        Records {
            code: code.into(),
            authoritative: true,
            authorities: vec![self.soa(zone)],
            ..Records::default()
        }
    }

    pub(super) fn decide(&self, names: &Names, question: &Question) -> Decision {
        if question.class != wire::IN || matches!(question.kind, wire::AXFR | wire::IXFR) {
            return Decision::Answer(Records::code(ResponseCode::Refused));
        }
        let labels = question.labels();
        if labels.ends_with(&self.labels) {
            return self.in_zone(names, question, labels);
        }
        match address_of(&labels) {
            Some(ip) => self.reverse(names, question, ip),
            None => Decision::Outside,
        }
    }

    fn reverse(&self, names: &Names, question: &Question, ip: IpAddr) -> Decision {
        if !names.knows_everything() {
            return Decision::Answer(Records::code(ResponseCode::ServFail));
        }
        let of = names.of_address(ip);
        if of.is_empty() {
            return Decision::Outside;
        }
        if question.kind != wire::PTR {
            let zone = if ip.is_ipv4() { "in-addr" } else { "ip6" };
            let zone = Name::from_ascii(format!("{zone}.arpa.")).unwrap_or_default();
            return Decision::Answer(self.negative(ResponseCode::NoError, zone));
        }
        let owner = question.record_name();
        let record = |name: &String| {
            let data = RData::PTR(PTR(self.below(name)));
            Record::from_rdata(owner.clone(), self.ttl, data)
        };
        Decision::Answer(Records {
            authoritative: true,
            answers: of.iter().map(record).collect(),
            ..Records::default()
        })
    }

    fn in_zone(&self, names: &Names, question: &Question, labels: Vec<Vec<u8>>) -> Decision {
        let mut labels = labels;
        let mut owner = question.record_name();
        let mut aliases = Vec::new();
        loop {
            let texts: Option<Vec<&str>> = labels[..labels.len() - self.labels.len()]
                .iter()
                .map(|label| std::str::from_utf8(label).ok())
                .collect();
            let mut records = match texts.as_deref() {
                None => self.negative(ResponseCode::NXDomain, self.name.clone()),
                Some(texts) => match self.own(question.kind, texts, &owner) {
                    Some(records) => records,
                    None if !names.knows_everything() => {
                        return Decision::Answer(Records::code(ResponseCode::ServFail));
                    }
                    None => match names.find(texts, self.pods_by_address) {
                        Found::Alias(target) => {
                            let Some(target) = Self::alias(&target) else {
                                return Decision::Answer(Records::code(ResponseCode::ServFail));
                            };
                            let data = RData::CNAME(CNAME(target.clone()));
                            aliases.push(Record::from_rdata(owner, self.ttl, data));
                            let mut records = Records {
                                authoritative: true,
                                ..Records::default()
                            };
                            if question.kind != wire::CNAME {
                                if aliases.len() > LONGEST_CHAIN {
                                    let code = ResponseCode::ServFail;
                                    return Decision::Answer(Records::code(code));
                                }
                                labels = target.iter().map(<[u8]>::to_ascii_lowercase).collect();
                                if labels.ends_with(&self.labels) {
                                    owner = target;
                                    continue;
                                }
                                records.answers = aliases;
                                return Decision::Follow(records, target);
                            }
                            records
                        }
                        Found::Targets(targets) => self.records(question.kind, &targets, &owner),
                        Found::Empty => self.negative(ResponseCode::NoError, self.name.clone()),
                        Found::Nothing => self.negative(ResponseCode::NXDomain, self.name.clone()),
                    },
                },
            };
            aliases.append(&mut records.answers);
            records.answers = aliases;
            return Decision::Answer(records);
        }
    }

    fn alias(target: &str) -> Option<Name> {
        let name = Name::from_ascii(target.trim_end_matches('.')).ok()?;
        let mut name = name.to_lowercase();
        name.set_fqdn(true);
        (!name.is_root()).then_some(name)
    }

    /// The records of the zone itself. Nothing for the names of services.
    fn own(&self, kind: u16, labels: &[&str], owner: &Name) -> Option<Records> {
        let mut records = Records {
            authoritative: true,
            ..Records::default()
        };
        let none = || self.negative(ResponseCode::NoError, self.name.clone());
        let record = |ttl, data| Record::from_rdata(owner.clone(), ttl, data);
        match (labels, kind) {
            ([], wire::SOA) => records.answers.push(self.soa(owner.clone())),
            ([], wire::NS) => {
                let server = self.below("ns.dns");
                records.answers = vec![record(self.ttl, RData::NS(NS(server.clone())))];
                let addresses = self.addresses.iter();
                records.additionals = addresses
                    .map(|ip| address_record(server.clone(), self.ttl, *ip))
                    .collect();
            }
            (["dns-version"], wire::TXT) => {
                let text = TXT::try_new([VERSION.as_bytes().to_vec()].into_iter()).ok()?;
                records.answers = vec![record(VERSION_TTL, RData::TXT(text))];
            }
            (["ns", "dns"], wire::A | wire::AAAA) => {
                records.answers = self.addresses(kind, self.addresses.iter(), owner);
                if records.answers.is_empty() {
                    return Some(none());
                }
            }
            ([] | ["dns-version"] | ["dns"] | ["ns", "dns"], _) => return Some(none()),
            _ => return None,
        }
        Some(records)
    }

    fn addresses<'a>(
        &self,
        kind: u16,
        ips: impl Iterator<Item = &'a IpAddr>,
        owner: &Name,
    ) -> Vec<Record> {
        let mut seen = HashSet::new();
        ips.filter(|ip| ip.is_ipv4() == (kind == wire::A) && seen.insert(**ip))
            .map(|ip| address_record(owner.clone(), self.ttl, *ip))
            .collect()
    }

    fn records(&self, kind: u16, targets: &[Target], owner: &Name) -> Records {
        let mut records = Records {
            authoritative: true,
            ..Records::default()
        };
        match kind {
            wire::A | wire::AAAA => {
                let ips = targets.iter().map(|t| &t.ip);
                records.answers = self.addresses(kind, ips, owner);
                shuffle(&mut records.answers);
            }
            wire::SRV => {
                // One share for each address and port, as CoreDNS gives it.
                let weight = (100 / targets.len().max(1)).max(1) as u16;
                let (mut seen, mut seen_ips) = (HashSet::new(), HashSet::new());
                for target in targets {
                    let Some(port) = target.port else { continue };
                    let name = self.below(&target.name);
                    if seen_ips.insert((&target.name, target.ip)) {
                        let record = address_record(name.clone(), self.ttl, target.ip);
                        records.additionals.push(record);
                    }
                    if seen.insert((&target.name, port)) {
                        let data = RData::SRV(SRV::new(0, weight, port, name));
                        let record = Record::from_rdata(owner.clone(), self.ttl, data);
                        records.answers.push(record);
                    }
                }
            }
            _ => {}
        }
        if records.answers.is_empty() {
            return self.negative(ResponseCode::NoError, self.name.clone());
        }
        records
    }
}

/// Another order each time: many clients take the first address. This does
/// not have to be hard to guess.
fn shuffle(records: &mut [Record]) {
    use std::hash::{BuildHasher, RandomState};
    if records.len() < 2 {
        return;
    }
    let state = RandomState::new();
    for i in (1..records.len()).rev() {
        records.swap(i, state.hash_one(i) as usize % (i + 1));
    }
}
