// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Messages as bytes (RFC 1035 section 4, RFC 6891). A question is taken
//! apart here, and an answer from outside is passed on as it came, so that
//! records of any type arrive unchanged.

use hickory_proto::op::ResponseCode;
use hickory_proto::rr::Name;

pub(super) const A: u16 = 1;
pub(super) const NS: u16 = 2;
pub(super) const CNAME: u16 = 5;
pub(super) const SOA: u16 = 6;
pub(super) const PTR: u16 = 12;
pub(super) const TXT: u16 = 16;
pub(super) const AAAA: u16 = 28;
pub(super) const SRV: u16 = 33;
pub(super) const OPT: u16 = 41;
pub(super) const IXFR: u16 = 251;
pub(super) const AXFR: u16 = 252;
pub(super) const IN: u16 = 1;

const HEADER: usize = 12;
/// The size of the datagrams that is asked for and sent: what fits into one
/// packet on nearly every way (DNS flag day 2020).
pub(super) const DATAGRAM: u16 = 1232;
const PLAIN_DATAGRAM: u16 = 512;
/// The OPT record of this server: no options, version 0.
const OPT_SIZE: usize = 11;

// Bits of the third and the fourth byte.
const RESPONSE: u8 = 0x80;
const AUTHORITATIVE: u8 = 0x04;
const CUT: u8 = 0x02;
const RECURSION_DESIRED: u8 = 0x01;
const RECURSION_AVAILABLE: u8 = 0x80;
const CHECKING_DISABLED: u8 = 0x10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Edns {
    pub(super) size: u16,
    pub(super) dnssec: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Question {
    pub(super) id: u16,
    /// The name as it is in the message, with the root at its end.
    pub(super) name: Vec<u8>,
    pub(super) kind: u16,
    pub(super) class: u16,
    pub(super) recursion_desired: bool,
    pub(super) checking_disabled: bool,
    pub(super) edns: Option<Edns>,
}

/// What to do with a message that is not a question.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum NoQuestion {
    /// Nobody waits for an answer, or there is no telling who.
    Ignore,
    Answer(Vec<u8>),
}

struct RecordAt {
    kind: u16,
    start: usize,
    /// Where the class is; the time to live comes after it.
    class_at: usize,
    data: std::ops::Range<usize>,
    section: usize,
}

struct Layout {
    /// The end of the name of the question.
    name_end: usize,
    records: Vec<RecordAt>,
    end: usize,
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    let bytes = bytes.get(at..at.checked_add(2)?)?;
    Some(u16::from_be_bytes([bytes[0], bytes[1]]))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from(u16_at(bytes, at)?) << 16 | u32::from(u16_at(bytes, at + 2)?))
}

/// The end of a name; what a pointer leads to is not looked at.
fn skip_name(bytes: &[u8], mut at: usize, pointers: bool) -> Option<usize> {
    let start = at;
    loop {
        let length = usize::from(*bytes.get(at)?);
        at += 1;
        match length {
            0 => break,
            1..=63 => at += length,
            0xc0.. if pointers => {
                bytes.get(at)?;
                at += 1;
                break;
            }
            _ => return None,
        }
    }
    (at - start <= 255 && at <= bytes.len()).then_some(at)
}

/// Goes over a message with one question. Nothing for any other.
fn layout(bytes: &[u8]) -> Option<Layout> {
    if u16_at(bytes, 4)? != 1 {
        return None;
    }
    let name_end = skip_name(bytes, HEADER, false)?;
    let mut at = name_end + 4;
    bytes.get(..at)?;
    let mut records = Vec::new();
    for section in 0..3 {
        for _ in 0..u16_at(bytes, 6 + 2 * section)? {
            let class_at = skip_name(bytes, at, true)? + 2;
            let data = class_at + 8;
            let end = data + usize::from(u16_at(bytes, data - 2)?);
            bytes.get(..end)?;
            records.push(RecordAt {
                kind: u16_at(bytes, class_at - 2)?,
                start: at,
                class_at,
                data: data..end,
                section,
            });
            at = end;
        }
    }
    Some(Layout {
        name_end,
        records,
        end: at,
    })
}

/// An answer without a question in it, for a message that has none that can
/// be read.
fn bare(message: &[u8], code: ResponseCode) -> Vec<u8> {
    let mut answer = vec![0; HEADER];
    answer[..2].copy_from_slice(&message[..2]);
    // The operation and the wish for recursion are repeated.
    answer[2] = RESPONSE | message[2] & 0x79;
    answer[3] = RECURSION_AVAILABLE | code.low();
    answer
}

pub(super) fn read_question(message: &[u8]) -> Result<Question, NoQuestion> {
    if message.len() < HEADER || message[2] & RESPONSE != 0 {
        return Err(NoQuestion::Ignore);
    }
    let refuse = |code| NoQuestion::Answer(bare(message, code));
    if message[2] & 0x78 != 0 {
        return Err(refuse(ResponseCode::NotImp));
    }
    let malformed = || refuse(ResponseCode::FormErr);
    let layout = layout(message).ok_or_else(malformed)?;
    let mut question = Question {
        id: u16::from_be_bytes([message[0], message[1]]),
        name: message[HEADER..layout.name_end].to_vec(),
        kind: u16_at(message, layout.name_end).ok_or_else(malformed)?,
        class: u16_at(message, layout.name_end + 2).ok_or_else(malformed)?,
        recursion_desired: message[2] & RECURSION_DESIRED != 0,
        checking_disabled: message[3] & CHECKING_DISABLED != 0,
        edns: None,
    };
    let mut options = layout.records.iter().filter(|r| r.kind == OPT);
    if let Some(opt) = options.next() {
        // One at most, in the additional section, for the root.
        if options.next().is_some() || opt.section != 2 || message[opt.start] != 0 {
            return Err(malformed());
        }
        let class_at = opt.class_at;
        question.edns = Some(Edns {
            size: u16_at(message, class_at).ok_or_else(malformed)?,
            dnssec: message[class_at + 4] & 0x80 != 0,
        });
        if message[class_at + 3] != 0 {
            let code = ResponseCode::BADVERS;
            let mut answer = question.start_answer(code.low(), false);
            question.add_edns(&mut answer, code.high());
            return Err(NoQuestion::Answer(answer));
        }
    }
    Ok(question)
}

impl Question {
    /// The labels of the name in lower case, without the root.
    pub(super) fn labels(&self) -> Vec<Vec<u8>> {
        self.raw_labels().map(<[u8]>::to_ascii_lowercase).collect()
    }

    fn raw_labels(&self) -> impl Iterator<Item = &[u8]> {
        let mut at = 0;
        std::iter::from_fn(move || {
            let length = usize::from(*self.name.get(at)?);
            let label = self.name.get(at + 1..at + 1 + length)?;
            at += 1 + length;
            (length > 0).then_some(label)
        })
    }

    pub(super) fn record_name(&self) -> Name {
        // Every label was checked when the message was read.
        let mut name = Name::from_labels(self.raw_labels()).unwrap_or_default();
        name.set_fqdn(true);
        name
    }

    /// How long an answer over UDP can be.
    pub(super) fn datagram(&self) -> usize {
        let size = self.edns.as_ref().map_or(PLAIN_DATAGRAM, |e| e.size);
        size.clamp(PLAIN_DATAGRAM, DATAGRAM).into()
    }

    fn start_answer(&self, code: u8, authoritative: bool) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(512);
        bytes.extend_from_slice(&self.id.to_be_bytes());
        let mut flags = RESPONSE;
        if self.recursion_desired {
            flags |= RECURSION_DESIRED;
        }
        if authoritative {
            flags |= AUTHORITATIVE;
        }
        bytes.push(flags);
        let checking = if self.checking_disabled {
            CHECKING_DISABLED
        } else {
            0
        };
        bytes.push(RECURSION_AVAILABLE | checking | code & 0x0f);
        bytes.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 0]);
        self.write_question(&mut bytes);
        bytes
    }

    fn write_question(&self, bytes: &mut Vec<u8>) {
        bytes.extend_from_slice(&self.name);
        bytes.extend_from_slice(&self.kind.to_be_bytes());
        bytes.extend_from_slice(&self.class.to_be_bytes());
    }

    /// Adds an OPT record when the question had one.
    fn add_edns(&self, bytes: &mut Vec<u8>, code_high: u8) {
        let Some(edns) = &self.edns else { return };
        write_opt(bytes, code_high, edns.dnssec);
    }

    /// An answer with a code and nothing else.
    pub(super) fn failure(&self, code: ResponseCode) -> Vec<u8> {
        let mut bytes = self.start_answer(code.low(), false);
        self.add_edns(&mut bytes, code.high());
        bytes
    }

    /// The same question for a name server outside.
    pub(super) fn to_outside(&self, id: u16, edns: bool) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(HEADER + self.name.len() + 4 + OPT_SIZE);
        bytes.extend_from_slice(&id.to_be_bytes());
        bytes.push(RECURSION_DESIRED);
        bytes.push(if self.checking_disabled {
            CHECKING_DISABLED
        } else {
            0
        });
        bytes.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 0]);
        self.write_question(&mut bytes);
        if edns {
            write_opt(&mut bytes, 0, self.wants_dnssec());
        }
        bytes
    }

    pub(super) fn wants_dnssec(&self) -> bool {
        self.edns.as_ref().is_some_and(|e| e.dnssec)
    }
}

fn write_opt(bytes: &mut Vec<u8>, code_high: u8, dnssec: bool) {
    bytes.push(0);
    bytes.extend_from_slice(&OPT.to_be_bytes());
    bytes.extend_from_slice(&DATAGRAM.to_be_bytes());
    bytes.extend_from_slice(&[code_high, 0, if dnssec { 0x80 } else { 0 }, 0, 0, 0]);
    let count = u16_at(bytes, 10).unwrap_or(0) + 1;
    bytes[10..12].copy_from_slice(&count.to_be_bytes());
}

/// Whether a code can mean that the server does not know the OPT record
/// (RFC 6891 section 7).
fn is_about_edns(code: u8) -> bool {
    code == ResponseCode::FormErr.low() || code == ResponseCode::NotImp.low()
}

/// Whether a message is such a code and does not repeat the question, as some
/// servers do it.
pub(super) fn is_short_refusal(bytes: &[u8], id: u16) -> bool {
    bytes.len() >= HEADER
        && u16_at(bytes, 0) == Some(id)
        && bytes[2] & 0xf8 == RESPONSE
        && is_about_edns(bytes[3] & 0x0f)
        && u16_at(bytes, 4) == Some(0)
}

/// An answer from outside.
#[derive(Debug, Clone)]
pub(super) struct Answer {
    /// The message without its OPT record.
    bytes: Vec<u8>,
    /// Where the times to live are.
    times: Vec<usize>,
    question_end: usize,
    pub(super) cut: bool,
    pub(super) code: u8,
    /// For how many seconds it holds. Nothing when it does not say so.
    pub(super) holds: Option<u32>,
}

impl Answer {
    /// Reads the answer to `question` with this id. Nothing when it is not
    /// that.
    pub(super) fn read(mut bytes: Vec<u8>, id: u16, question: &Question) -> Option<Self> {
        if u16_at(&bytes, 0)? != id || bytes.get(2)? & 0xf8 != RESPONSE {
            return None;
        }
        let layout = layout(&bytes)?;
        let name = &bytes[HEADER..layout.name_end];
        if !name.eq_ignore_ascii_case(&question.name)
            || u16_at(&bytes, layout.name_end)? != question.kind
            || u16_at(&bytes, layout.name_end + 2)? != question.class
        {
            return None;
        }
        // The OPT record is between the two servers. A record after it can
        // refer to a name by its place, so then all additional ones go.
        let mut records = layout.records;
        let mut end = layout.end;
        let mut extended = 0;
        if let Some(at) = records.iter().position(|r| r.kind == OPT) {
            extended = bytes[records[at].class_at + 2];
            let first = if at + 1 == records.len() {
                at
            } else {
                records
                    .iter()
                    .position(|r| r.section == records[at].section)?
            };
            let section = records[first].section;
            let kept = records[..first].iter().filter(|r| r.section == section);
            let count = u16::try_from(kept.count()).ok()?;
            end = records[first].start;
            bytes[6 + 2 * section..8 + 2 * section].copy_from_slice(&count.to_be_bytes());
            if section < 2 {
                bytes[8 + 2 * section..12].fill(0);
            }
            records.truncate(first);
        }
        bytes.truncate(end);
        let code = bytes[3] & 0x0f;
        let mut holds: Option<u32> = None;
        let answers = records.iter().filter(|r| r.section == 0).count();
        for record in records.iter().filter(|r| r.section < 2) {
            let mut time = u32_at(&bytes, record.class_at + 2)?;
            if record.kind == SOA {
                let minimum = record.data.end.checked_sub(4)?;
                time = time.min(u32_at(&bytes, minimum.max(record.data.start))?);
            } else if answers == 0 {
                // Only a SOA says how long "no" holds (RFC 2308 section 5).
                continue;
            }
            holds = Some(holds.map_or(time, |t| t.min(time)));
        }
        Some(Self {
            times: records.iter().map(|r| r.class_at + 2).collect(),
            question_end: layout.name_end + 4,
            cut: bytes[2] & CUT != 0,
            code,
            // An extended code is a failure between the two servers.
            holds: holds.filter(|_| extended == 0 && matches!(code, 0 | 3)),
            bytes,
        })
    }

    pub(super) fn may_not_know_edns(&self) -> bool {
        is_about_edns(self.code)
    }

    pub(super) fn is_failure(&self) -> bool {
        !matches!(self.code, 0 | 3)
    }

    /// Whether it says that there are no records.
    pub(super) fn is_negative(&self) -> bool {
        self.code != 0 || self.bytes[6..8] == [0, 0]
    }

    pub(super) fn size(&self) -> usize {
        self.bytes.len() + self.times.len() * size_of::<usize>()
    }

    /// The whole message as it came, for the records in it.
    pub(super) fn message(&self) -> &[u8] {
        &self.bytes
    }

    /// The bytes for a client that asked `question`, `age` seconds after the
    /// answer came, and not longer than `limit`.
    pub(super) fn to_client(&self, question: &Question, age: u32, limit: usize) -> Vec<u8> {
        let mut bytes = self.bytes.clone();
        bytes[..2].copy_from_slice(&question.id.to_be_bytes());
        bytes[2] = RESPONSE | bytes[2] & CUT;
        if question.recursion_desired {
            bytes[2] |= RECURSION_DESIRED;
        }
        bytes[3] |= RECURSION_AVAILABLE;
        // The spelling of the client.
        bytes[HEADER..HEADER + question.name.len()].copy_from_slice(&question.name);
        for &at in &self.times {
            if let Some(time) = u32_at(&bytes, at) {
                bytes[at..at + 4].copy_from_slice(&time.saturating_sub(age).to_be_bytes());
            }
        }
        let opt = if question.edns.is_some() { OPT_SIZE } else { 0 };
        if bytes.len() + opt > limit {
            bytes.truncate(self.question_end);
            bytes[2] |= CUT;
            bytes[6..12].fill(0);
        }
        question.add_edns(&mut bytes, 0);
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hickory_proto::op::{Message, MessageType, OpCode, Query};
    use hickory_proto::rr::rdata::{A as Address, CNAME as Alias, SOA as Start};
    use hickory_proto::rr::{RData, Record, RecordType};
    use proptest::prelude::*;

    fn question(name: &str) -> Question {
        let mut message = Message::new(7, MessageType::Query, OpCode::Query);
        let name = Name::from_ascii(name).unwrap();
        message.add_query(Query::query(name, RecordType::A));
        read_question(&message.to_vec().unwrap()).unwrap()
    }

    fn answer(name: &str, change: impl FnOnce(&mut Message)) -> Vec<u8> {
        let mut message = Message::new(9, MessageType::Response, OpCode::Query);
        let name = Name::from_ascii(name).unwrap();
        message.add_query(Query::query(name.clone(), RecordType::A));
        change(&mut message);
        message.to_vec().unwrap()
    }

    fn records(message: &mut Message) {
        let name = message.queries[0].name().clone();
        let target = Name::from_ascii("target.example.com.").unwrap();
        let alias = RData::CNAME(Alias(target.clone()));
        message.add_answer(Record::from_rdata(name, 60, alias));
        let address = RData::A(Address([192, 0, 2, 1].into()));
        message.add_answer(Record::from_rdata(target, 20, address));
        message.set_edns(hickory_proto::op::Edns::new());
    }

    #[test]
    fn an_answer_is_passed_on_with_the_time_that_is_left() {
        let bytes = answer("www.example.com.", records);
        let read = Answer::read(bytes, 9, &question("www.example.com.")).unwrap();
        assert_eq!(read.holds, Some(20));
        assert!(!read.is_negative() && !read.is_failure() && !read.cut);
        let client = question("WWW.example.com.");
        let message = Message::from_vec(&read.to_client(&client, 5, 512)).unwrap();
        assert_eq!(message.id, 7);
        assert!(message.edns.is_none(), "the client did not send any");
        let times: Vec<u32> = message.answers.iter().map(|r| r.ttl).collect();
        assert_eq!(times, [55, 15]);
        assert_eq!(message.answers[0].name.to_ascii(), "WWW.example.com.");
        let cut = Message::from_vec(&read.to_client(&client, 5, 60)).unwrap();
        assert!(cut.metadata.truncation && cut.answers.is_empty());
    }

    #[test]
    fn a_no_holds_as_long_as_the_soa_says() {
        let zone = Name::from_ascii("example.com.").unwrap();
        for (ttl, minimum, expected) in [(3600, 30, 30), (10, 300, 10)] {
            let bytes = answer("missing.example.com.", |message| {
                message.metadata.response_code = ResponseCode::NXDomain;
                let soa = Start::new(zone.clone(), zone.clone(), 1, 2, 3, 4, minimum);
                message.add_authority(Record::from_rdata(zone.clone(), ttl, RData::SOA(soa)));
            });
            let read = Answer::read(bytes, 9, &question("missing.example.com.")).unwrap();
            assert_eq!(read.holds, Some(expected));
            assert!(read.is_negative());
        }
        let bytes = answer("missing.example.com.", |_| {});
        let read = Answer::read(bytes, 9, &question("missing.example.com.")).unwrap();
        assert_eq!(read.holds, None);
    }

    #[test]
    fn only_the_answer_to_the_question_is_taken() {
        let good = answer("www.example.com.", records);
        let asked = question("www.example.com.");
        assert!(Answer::read(good.clone(), 10, &asked).is_none());
        assert!(Answer::read(good.clone(), 9, &question("w.example.com.")).is_none());
        let mut query = good.clone();
        query[2] &= 0x7f;
        assert!(Answer::read(query, 9, &asked).is_none());
        for end in 0..good.len() {
            assert!(Answer::read(good[..end].to_vec(), 9, &asked).is_none());
        }
    }

    proptest! {
        #[test]
        fn any_bytes_can_be_read(bytes in proptest::collection::vec(any::<u8>(), 0..200)) {
            if let Ok(question) = read_question(&bytes) {
                question.record_name();
                question.labels();
            }
        }

        #[test]
        fn any_change_of_an_answer_can_be_read(
            changes in proptest::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..6),
            limit in 0usize..600,
        ) {
            let mut bytes = answer("www.example.com.", records);
            for (at, value) in changes {
                let at = at.index(bytes.len());
                bytes[at] = value;
            }
            let id = u16::from_be_bytes([bytes[0], bytes[1]]);
            let question = question("www.example.com.");
            if let Some(answer) = Answer::read(bytes, id, &question) {
                answer.to_client(&question, 5, limit);
            }
        }
    }
}
