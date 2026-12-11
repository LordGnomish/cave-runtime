// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Fixed message images for `parse_message`, with what the crate makes of
//! each: refused, or accepted and written back as the given bytes.
//!
//! The images are put together from the RFC 1035 layout (header 4.1.1,
//! question 4.1.2, resource record 3.2.1 / 4.1.3, compression 4.1.4) and the
//! OPT layout of RFC 6891, not copied from a library run.

fn name(labels: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    for l in labels {
        out.push(l.len() as u8);
        out.extend_from_slice(l.as_bytes());
    }
    out.push(0);
    out
}

fn name_then_ptr(labels: &[&str], offset: u16) -> Vec<u8> {
    let mut out = name(labels);
    out.pop();
    out.extend_from_slice(&(0xC000u16 | offset).to_be_bytes());
    out
}

fn header(id: u16, flags: u16, counts: [u16; 4]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&flags.to_be_bytes());
    for c in counts {
        out.extend_from_slice(&c.to_be_bytes());
    }
    out
}

fn question(qname: &[u8], qtype: u16, qclass: u16) -> Vec<u8> {
    let mut out = qname.to_vec();
    out.extend_from_slice(&qtype.to_be_bytes());
    out.extend_from_slice(&qclass.to_be_bytes());
    out
}

fn rr(owner: &[u8], rtype: u16, class: u16, ttl: u32, rdata: &[u8]) -> Vec<u8> {
    let mut out = owner.to_vec();
    out.extend_from_slice(&rtype.to_be_bytes());
    out.extend_from_slice(&class.to_be_bytes());
    out.extend_from_slice(&ttl.to_be_bytes());
    out.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
    out.extend_from_slice(rdata);
    out
}

fn cat(parts: &[Vec<u8>]) -> Vec<u8> {
    parts.concat()
}

fn opt(payload: u16, flags: u16) -> Vec<u8> {
    rr(&[0], 41, payload, u32::from(flags), &[])
}

const QR: u16 = 0x8000;
const RD: u16 = 0x0100;
const QNAME: u16 = 12;

pub enum Expect {
    /// Accepted; writing it back gives the input again.
    Same,
    /// Accepted; writing it back gives these bytes.
    Bytes(Vec<u8>),
    /// `parse_message` returns an error.
    Refused,
}

pub struct Case {
    pub name: &'static str,
    pub input: Vec<u8>,
    pub expect: Expect,
}

fn case(name: &'static str, input: Vec<u8>, expect: Expect) -> Case {
    Case {
        name,
        input,
        expect,
    }
}

pub fn cases() -> Vec<Case> {
    let www = name(&["www", "example", "com"]);
    let q_www = question(&www, 1, 1);
    let me = name_then_ptr(&[], QNAME);
    let a = |owner: &[u8]| rr(owner, 1, 1, 300, &[192, 0, 2, 10]);
    let long = "b".repeat(63);
    let long_txt = cat(&[vec![1, b'a', 2, b'b', b'c', 0, 255], vec![b'x'; 255]]);
    let srv = |target: Vec<u8>| {
        cat(&[
            header(22, QR, [1, 1, 0, 0]),
            question(&name(&["_sip", "_tcp", "example", "com"]), 33, 1),
            rr(
                &me,
                33,
                1,
                60,
                &cat(&[vec![0, 1, 0, 2, 0x13, 0xC4], target]),
            ),
        ])
    };

    vec![
        case(
            "query with one question",
            cat(&[header(1, RD, [1, 0, 0, 0]), q_www.clone()]),
            Expect::Same,
        ),
        case(
            "header only, no question",
            header(2, 0, [0; 4]),
            Expect::Same,
        ),
        case(
            "three questions, the later names compressed",
            cat(&[
                header(3, RD, [3, 0, 0, 0]),
                q_www.clone(),
                question(&name_then_ptr(&["mail"], 16), 15, 1),
                question(&me, 28, 1),
            ]),
            Expect::Same,
        ),
        case(
            "question in mixed case keeps its case",
            cat(&[
                header(4, RD, [1, 0, 0, 0]),
                question(&name(&["WWW", "Example", "COM"]), 1, 1),
            ]),
            Expect::Same,
        ),
        case(
            "question for the root name",
            cat(&[header(5, 0, [1, 0, 0, 0]), question(&[0], 2, 1)]),
            Expect::Same,
        ),
        case(
            "wildcard owner",
            cat(&[
                header(6, QR, [1, 1, 0, 0]),
                question(&name(&["*", "example", "com"]), 1, 1),
                a(&me),
            ]),
            Expect::Same,
        ),
        case(
            "type and class the library has no name for",
            cat(&[header(7, 0, [1, 0, 0, 0]), question(&www, 65280, 65281)]),
            Expect::Same,
        ),
        case(
            "owner written in full is compressed when written back",
            cat(&[header(8, QR, [1, 1, 0, 0]), q_www.clone(), a(&www)]),
            Expect::Bytes(cat(&[header(8, QR, [1, 1, 0, 0]), q_www.clone(), a(&me)])),
        ),
        case(
            "owner in another case than the question stays written in full",
            cat(&[
                header(9, QR, [1, 1, 0, 0]),
                question(&name(&["WWW", "Example", "COM"]), 1, 1),
                a(&www),
            ]),
            Expect::Same,
        ),
        case(
            "TXT with four strings: 1, 2, 0 and 255 octets",
            cat(&[
                header(10, QR, [1, 1, 0, 0]),
                question(&www, 16, 1),
                rr(&me, 16, 1, 60, &long_txt),
            ]),
            Expect::Same,
        ),
        case(
            "request with OPT: 4096 octets, DO set",
            cat(&[
                header(11, RD, [1, 0, 0, 1]),
                q_www.clone(),
                opt(4096, 0x8000),
            ]),
            Expect::Same,
        ),
        case(
            "OPT with a reserved flag bit: the bit is cleared when written back",
            cat(&[
                header(12, RD, [1, 0, 0, 1]),
                q_www.clone(),
                opt(4096, 0x8040),
            ]),
            Expect::Bytes(cat(&[
                header(12, RD, [1, 0, 0, 1]),
                q_www.clone(),
                opt(4096, 0x8000),
            ])),
        ),
        case(
            "message cut inside the question",
            cat(&[header(13, RD, [1, 0, 0, 0]), q_www[..9].to_vec()]),
            Expect::Refused,
        ),
        case(
            "pointer that points forward",
            cat(&[
                header(14, 0, [1, 0, 0, 0]),
                question(&name_then_ptr(&["www"], 40), 1, 1),
                vec![0; 24],
            ]),
            Expect::Refused,
        ),
        case(
            "pointer that points at itself",
            cat(&[header(15, 0, [1, 0, 0, 0]), question(&me, 1, 1)]),
            Expect::Refused,
        ),
        case(
            "label length 64",
            cat(&[
                header(16, 0, [1, 0, 0, 0]),
                vec![64],
                vec![b'a'; 64],
                vec![0, 0, 1, 0, 1],
            ]),
            Expect::Refused,
        ),
        case(
            "name of 257 octets",
            cat(&[
                header(17, 0, [1, 0, 0, 0]),
                question(&name(&[&long, &long, &long, &long]), 1, 1),
            ]),
            Expect::Refused,
        ),
        case(
            "bytes after the last section are dropped",
            cat(&[
                header(18, RD, [1, 0, 0, 0]),
                q_www.clone(),
                vec![1, 2, 3, 4],
            ]),
            Expect::Bytes(cat(&[header(18, RD, [1, 0, 0, 0]), q_www.clone()])),
        ),
        case(
            "one question announced, none present",
            header(19, 0, [1, 0, 0, 0]),
            Expect::Refused,
        ),
        case(
            "opcode 1",
            cat(&[header(20, 1 << 11, [1, 0, 0, 0]), q_www.clone()]),
            Expect::Refused,
        ),
        case(
            "opcode 3",
            cat(&[header(20, 3 << 11, [1, 0, 0, 0]), q_www.clone()]),
            Expect::Refused,
        ),
        case(
            "opcode 2 (STATUS)",
            cat(&[header(20, 2 << 11, [1, 0, 0, 0]), q_www.clone()]),
            Expect::Same,
        ),
        case(
            "opcode 4 (NOTIFY)",
            cat(&[header(20, 4 << 11, [1, 0, 0, 0]), question(&www, 6, 1)]),
            Expect::Same,
        ),
        // Changed with hickory-proto 0.26 (accepted before): a record without
        // RDATA is only taken in an UPDATE message.
        case(
            "A record with RDLENGTH 0 in a response",
            cat(&[
                header(21, QR, [1, 1, 0, 0]),
                q_www.clone(),
                rr(&me, 1, 1, 300, &[]),
            ]),
            Expect::Refused,
        ),
        // Changed with hickory-proto 0.26 (written back in lower case before):
        // the target keeps the case it arrived in, like every other name.
        case(
            "SRV target in mixed case keeps its case",
            srv(name(&["Sip", "Example", "COM"])),
            Expect::Same,
        ),
        case(
            "UPDATE prerequisite with RDLENGTH 0",
            cat(&[
                header(23, 5 << 11, [1, 1, 0, 0]),
                question(&name(&["example", "com"]), 6, 1),
                rr(&name_then_ptr(&["www"], QNAME), 1, 255, 0, &[]),
            ]),
            Expect::Same,
        ),
        // Changed with hickory-proto 0.26 (accepted before): RFC 6891 section
        // 6.1.1 places the OPT record in the additional section only.
        case(
            "OPT record in the answer section",
            cat(&[header(24, QR, [1, 1, 0, 0]), q_www.clone(), opt(1232, 0)]),
            Expect::Refused,
        ),
        case(
            "two OPT records",
            cat(&[
                header(25, RD, [1, 0, 0, 2]),
                q_www,
                opt(1232, 0),
                opt(4096, 0),
            ]),
            Expect::Refused,
        ),
    ]
}
