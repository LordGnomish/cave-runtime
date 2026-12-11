// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Fixed queries and the exact response bytes `cave-dns` answers with.
//!
//! Every expected image is put together here from the RFC layout, not copied
//! from a library run: header and question per RFC 1035 section 4.1, resource
//! records per section 3.2.1, name compression pointers per section 4.1.4,
//! AAAA per RFC 3596, SRV per RFC 2782. The images were then compared with
//! what the crate produced before the DNS library was moved.

/// A name as a sequence of length-prefixed labels with the root terminator.
fn name(labels: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    for l in labels {
        out.push(l.len() as u8);
        out.extend_from_slice(l.as_bytes());
    }
    out.push(0);
    out
}

/// Labels followed by a compression pointer to `offset` in the message.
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

/// OPT pseudo-record of RFC 6891: root owner, type 41, class = payload size,
/// TTL = extended RCODE, version, flags; no options.
fn opt(payload: u16, flags: u16) -> Vec<u8> {
    rr(&[0], 41, payload, u32::from(flags), &[])
}

const QR: u16 = 0x8000;
const AA: u16 = 0x0400;
const TC: u16 = 0x0200;
const RD: u16 = 0x0100;
const RA: u16 = 0x0080;
/// Offset of the question name: right after the 12-octet header.
const QNAME: u16 = 12;

/// The plugin a query is run through.
pub enum Via {
    File,
    AnyMinimal,
    AnyRefuse,
    Chaos,
    WhoamiV4,
    WhoamiV6,
    Template,
}

pub struct Exchange {
    pub name: &'static str,
    pub via: Via,
    /// Apply the UDP size limit of the request, as the UDP listener does.
    pub udp_limit: bool,
    pub query: Vec<u8>,
    pub response: Vec<u8>,
}

/// Zone served by the file plugin in the `Via::File` exchanges.
pub fn zone_text() -> &'static str {
    "$ORIGIN example.com.\n\
     $TTL 300\n\
     @ IN SOA ns1 hostmaster 2024010100 3600 900 604800 300\n\
     @ IN NS ns1\n\
     ns1 IN A 192.0.2.53\n\
     www IN A 192.0.2.10\n\
     www IN A 192.0.2.11\n\
     v6 IN AAAA 2001:db8::1\n\
     alias IN CNAME www\n\
     @ IN MX 10 mail\n\
     mail IN A 192.0.2.25\n\
     txt IN TXT \"hello world\"\n\
     _sip._tcp IN SRV 10 20 5060 sip\n\
     ptr IN PTR www\n\
     *.wild IN A 192.0.2.99\n"
}

/// Text of the twelve TXT answers of the template rule `^big\.`.
pub fn big_answer_text(i: usize) -> String {
    format!("{i:02}-{}", "x".repeat(47))
}

fn file_exchange(
    name: &'static str,
    labels: &[&str],
    qtype: u16,
    flags: u16,
    answers: Vec<Vec<u8>>,
) -> Exchange {
    let q = question(&self::name(labels), qtype, 1);
    let mut response = cat(&[
        header(0x1234, flags, [1, answers.len() as u16, 0, 0]),
        q.clone(),
    ]);
    for a in answers {
        response.extend_from_slice(&a);
    }
    Exchange {
        name,
        via: Via::File,
        udp_limit: false,
        query: cat(&[header(0x1234, RD, [1, 0, 0, 0]), q]),
        response,
    }
}

pub fn exchanges() -> Vec<Exchange> {
    let me = name_then_ptr(&[], QNAME); // owner = the question name
    let auth = QR | AA | RD | RA;
    let mut v = vec![
        // Two A records; each owner is a pointer to the question name.
        file_exchange(
            "file: A rrset, owner compressed to the question",
            &["www", "example", "com"],
            1,
            auth,
            vec![
                rr(&me, 1, 1, 300, &[192, 0, 2, 10]),
                rr(&me, 1, 1, 300, &[192, 0, 2, 11]),
            ],
        ),
        file_exchange(
            "file: AAAA (RFC 3596, 16 octets)",
            &["v6", "example", "com"],
            28,
            auth,
            vec![rr(
                &me,
                28,
                1,
                300,
                &[0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1],
            )],
        ),
        // "alias" takes 6 octets, so "example.com" of the question starts at 18.
        file_exchange(
            "file: CNAME, target compressed to the question suffix",
            &["alias", "example", "com"],
            5,
            auth,
            vec![rr(&me, 5, 1, 300, &name_then_ptr(&["www"], 18))],
        ),
        file_exchange(
            "file: CNAME returned for an A question at the alias",
            &["alias", "example", "com"],
            1,
            auth,
            vec![rr(&me, 5, 1, 300, &name_then_ptr(&["www"], 18))],
        ),
        file_exchange(
            "file: NS",
            &["example", "com"],
            2,
            auth,
            vec![rr(&me, 2, 1, 300, &name_then_ptr(&["ns1"], QNAME))],
        ),
        file_exchange(
            "file: MX, preference then exchange",
            &["example", "com"],
            15,
            auth,
            vec![rr(
                &me,
                15,
                1,
                300,
                &cat(&[vec![0, 10], name_then_ptr(&["mail"], QNAME)]),
            )],
        ),
        file_exchange(
            "file: TXT, one character-string",
            &["txt", "example", "com"],
            16,
            auth,
            vec![rr(
                &me,
                16,
                1,
                300,
                &cat(&[vec![11], b"hello world".to_vec()]),
            )],
        ),
        file_exchange(
            "file: SOA, MNAME and RNAME compressed, five 32-bit fields",
            &["example", "com"],
            6,
            auth,
            vec![rr(
                &me,
                6,
                1,
                300,
                &cat(&[
                    name_then_ptr(&["ns1"], QNAME),
                    name_then_ptr(&["hostmaster"], QNAME),
                    2024010100u32.to_be_bytes().to_vec(),
                    3600u32.to_be_bytes().to_vec(),
                    900u32.to_be_bytes().to_vec(),
                    604800u32.to_be_bytes().to_vec(),
                    300u32.to_be_bytes().to_vec(),
                ]),
            )],
        ),
        // RFC 2782: the target is not compressed.
        file_exchange(
            "file: SRV, priority weight port, target written in full",
            &["_sip", "_tcp", "example", "com"],
            33,
            auth,
            vec![rr(
                &me,
                33,
                1,
                300,
                &cat(&[
                    vec![0, 10, 0, 20, 0x13, 0xC4],
                    name(&["sip", "example", "com"]),
                ]),
            )],
        ),
        // "ptr" takes 4 octets, so "example.com" of the question starts at 16.
        file_exchange(
            "file: PTR",
            &["ptr", "example", "com"],
            12,
            auth,
            vec![rr(&me, 12, 1, 300, &name_then_ptr(&["www"], 16))],
        ),
        file_exchange(
            "file: wildcard answer takes the question name as owner",
            &["a", "wild", "example", "com"],
            1,
            auth,
            vec![rr(&me, 1, 1, 300, &[192, 0, 2, 99])],
        ),
        file_exchange(
            "file: NXDOMAIN (RCODE 3) with AA for a name the zone does not have",
            &["nope", "example", "com"],
            1,
            auth | 3,
            vec![],
        ),
        // The question keeps the case it was asked in; the owner stored in the
        // zone is lower case and is written in full after it.
        file_exchange(
            "file: question in mixed case",
            &["WWW", "Example", "COM"],
            1,
            auth,
            vec![
                rr(
                    &name(&["www", "example", "com"]),
                    1,
                    1,
                    300,
                    &[192, 0, 2, 10],
                ),
                rr(&name_then_ptr(&[], 33), 1, 1, 300, &[192, 0, 2, 11]),
            ],
        ),
    ];

    // A request that carries an OPT record is answered without one.
    let q = question(&name(&["www", "example", "com"]), 1, 1);
    v.push(Exchange {
        name: "file: request with EDNS (4096, DO) gets no OPT back",
        via: Via::File,
        udp_limit: true,
        query: cat(&[header(7, RD, [1, 0, 0, 1]), q.clone(), opt(4096, 0x8000)]),
        response: cat(&[
            header(7, auth, [1, 2, 0, 0]),
            q,
            rr(&me, 1, 1, 300, &[192, 0, 2, 10]),
            rr(&me, 1, 1, 300, &[192, 0, 2, 11]),
        ]),
    });

    // RFC 8482 minimal answer: HINFO with CPU "RFC8482" and an empty OS.
    let q = question(&name(&["example", "org"]), 255, 1);
    v.push(Exchange {
        name: "any: minimal HINFO answer",
        via: Via::AnyMinimal,
        udp_limit: false,
        query: cat(&[header(0xABCD, RD, [1, 0, 0, 0]), q.clone()]),
        response: cat(&[
            header(0xABCD, QR | RD | RA, [1, 1, 0, 0]),
            q.clone(),
            rr(
                &me,
                13,
                1,
                3600,
                &cat(&[vec![7], b"RFC8482".to_vec(), vec![0]]),
            ),
        ]),
    });
    v.push(Exchange {
        name: "any: REFUSED (RCODE 5)",
        via: Via::AnyRefuse,
        udp_limit: false,
        query: cat(&[header(0xABCD, 0, [1, 0, 0, 0]), q.clone()]),
        response: cat(&[header(0xABCD, QR | RA | 5, [1, 0, 0, 0]), q]),
    });

    // CHAOS class (3) TXT with TTL 0.
    let q = question(&name(&["version", "bind"]), 16, 3);
    v.push(Exchange {
        name: "chaos: version.bind TXT in class CH",
        via: Via::Chaos,
        udp_limit: false,
        query: cat(&[header(1, 0, [1, 0, 0, 0]), q.clone()]),
        response: cat(&[
            header(1, QR | RA, [1, 1, 0, 0]),
            q,
            rr(&me, 16, 3, 0, &cat(&[vec![8], b"cave-dns".to_vec()])),
        ]),
    });

    let q = question(&name(&["who", "example", "net"]), 1, 1);
    v.push(Exchange {
        name: "whoami: A with the IPv4 client address",
        via: Via::WhoamiV4,
        udp_limit: false,
        query: cat(&[header(2, RD, [1, 0, 0, 0]), q.clone()]),
        response: cat(&[
            header(2, QR | RD | RA, [1, 1, 0, 0]),
            q,
            rr(&me, 1, 1, 0, &[192, 0, 2, 77]),
        ]),
    });
    let q = question(&name(&["who", "example", "net"]), 28, 1);
    v.push(Exchange {
        name: "whoami: AAAA with the IPv6 client address",
        via: Via::WhoamiV6,
        udp_limit: false,
        query: cat(&[header(3, RD, [1, 0, 0, 0]), q.clone()]),
        response: cat(&[
            header(3, QR | RD | RA, [1, 1, 0, 0]),
            q,
            rr(
                &me,
                28,
                1,
                0,
                &[
                    0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x77,
                ],
            ),
        ]),
    });

    // Template rules: one RCODE each, no records.
    for (label, rcode) in [
        ("noerror", 0u16),
        ("formerr", 1),
        ("servfail", 2),
        ("nxdomain", 3),
        ("notimp", 4),
        ("refused", 5),
    ] {
        let q = question(&name(&[label, "example", "org"]), 1, 1);
        v.push(Exchange {
            name: "template: RCODE only",
            via: Via::Template,
            udp_limit: false,
            query: cat(&[header(0x0100 + rcode, RD, [1, 0, 0, 0]), q.clone()]),
            response: cat(&[
                header(0x0100 + rcode, QR | RD | RA | rcode, [1, 0, 0, 0]),
                q,
            ]),
        });
    }

    // Template answer: the question name in its text form inside a TXT string.
    let q = question(&name(&["Echo", "example", "org"]), 16, 1);
    let text = b"name=Echo.example.org.".to_vec();
    v.push(Exchange {
        name: "template: TXT answer carrying the question name as text",
        via: Via::Template,
        udp_limit: false,
        query: cat(&[header(9, 0, [1, 0, 0, 0]), q.clone()]),
        response: cat(&[
            header(9, QR | RA, [1, 1, 0, 0]),
            q,
            rr(&me, 16, 1, 300, &cat(&[vec![text.len() as u8], text])),
        ]),
    });

    // Twelve TXT answers of 51 octets RDATA: 33 + 12 * 63 = 789 octets.
    let q = question(&name(&["big", "example", "org"]), 16, 1);
    let mut full = cat(&[header(10, QR | RD | RA, [1, 12, 0, 0]), q.clone()]);
    for i in 0..12 {
        let t = big_answer_text(i).into_bytes();
        full.extend_from_slice(&rr(&me, 16, 1, 300, &cat(&[vec![t.len() as u8], t])));
    }
    v.push(Exchange {
        name: "udp: over 512 octets without EDNS: TC set, all records dropped",
        via: Via::Template,
        udp_limit: true,
        query: cat(&[header(10, RD, [1, 0, 0, 0]), q.clone()]),
        response: cat(&[header(10, QR | TC | RD | RA, [1, 0, 0, 0]), q.clone()]),
    });
    v.push(Exchange {
        name: "udp: the same answer fits the 4096 octets the request advertises",
        via: Via::Template,
        udp_limit: true,
        query: cat(&[header(10, RD, [1, 0, 0, 1]), q, opt(4096, 0)]),
        response: full,
    });
    v
}

/// The two TCP frames `send_axfr` writes for the default zone, which holds
/// only its SOA: a two-octet length, then a message with ID 0, QR and AA set,
/// no question and the SOA as the single answer (RFC 5936 starts and ends
/// the transfer with the SOA).
pub fn axfr_frames() -> Vec<Vec<u8>> {
    let owner = name(&["example", "com"]);
    let soa = rr(
        &owner,
        6,
        1,
        300,
        &cat(&[
            name_then_ptr(&["ns1"], QNAME),
            name_then_ptr(&["hostmaster"], QNAME),
            2024010100u32.to_be_bytes().to_vec(),
            3600u32.to_be_bytes().to_vec(),
            900u32.to_be_bytes().to_vec(),
            604800u32.to_be_bytes().to_vec(),
            300u32.to_be_bytes().to_vec(),
        ]),
    );
    let msg = cat(&[header(0, QR | AA, [0, 1, 0, 0]), soa]);
    let frame = cat(&[(msg.len() as u16).to_be_bytes().to_vec(), msg]);
    vec![frame.clone(), frame]
}

/// RFC 2136 UPDATE requests (opcode 5) for the default zone `example.com.`
/// and the response each gets: the ID, QR, opcode 5 and the RCODE, no records.
pub fn updates() -> Vec<(&'static str, Vec<u8>, Vec<u8>)> {
    const UPDATE: u16 = 5 << 11;
    let zone = question(&name(&["example", "com"]), 6, 1);
    let reply = |id: u16, rcode: u16| header(id, QR | UPDATE | rcode, [0, 0, 0, 0]);
    vec![
        (
            "no zone section: FORMERR (1)",
            header(21, UPDATE, [0, 0, 0, 0]),
            reply(21, 1),
        ),
        (
            "zone the server does not hold: NOTAUTH (9)",
            cat(&[
                header(22, UPDATE, [1, 0, 0, 0]),
                question(&name(&["example", "org"]), 6, 1),
            ]),
            reply(22, 9),
        ),
        (
            // class ANY (255), TTL 0, RDLENGTH 0: "the RRset exists"
            "prerequisite names an RRset that is absent: NXRRSET (8)",
            cat(&[
                header(23, UPDATE, [1, 1, 0, 0]),
                zone.clone(),
                rr(&name_then_ptr(&["nope"], QNAME), 1, 255, 0, &[]),
            ]),
            reply(23, 8),
        ),
        (
            "add www A 192.0.2.80: NOERROR (0)",
            cat(&[
                header(24, UPDATE, [1, 0, 1, 0]),
                zone,
                rr(&name_then_ptr(&["www"], QNAME), 1, 1, 300, &[192, 0, 2, 80]),
            ]),
            reply(24, 0),
        ),
    ]
}
