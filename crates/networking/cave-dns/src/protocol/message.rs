// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
use hickory_proto::{
    op::{Message, MessageType, OpCode, Query, ResponseCode},
    rr::{DNSClass, Name, RData, Record, RecordType},
    serialize::binary::{BinDecodable, BinEncodable, BinEncoder},
};
use std::str::FromStr;

use crate::error::{DnsError, DnsResult, proto_error_text};

/// Parse a DNS message from raw bytes (UDP datagram or after 2-byte TCP length).
pub fn parse_message(buf: &[u8]) -> DnsResult<Message> {
    let mut msg = Message::from_vec(buf).map_err(|e| DnsError::Protocol(e.to_string()))?;
    // A message with an opcode the library has no name for is refused, as it
    // was when the library itself refused it.
    if let OpCode::Unknown(code) = msg.op_code {
        return Err(DnsError::Protocol(format!("unknown OpCode: {code}")));
    }
    // RFC 6891 section 6.1.4: the reserved EDNS flag bits are sent as zero, so
    // they are not carried over when the message is written again.
    if let Some(edns) = msg.edns.as_mut() {
        edns.flags_mut().z = 0;
    }
    Ok(msg)
}

/// Encode a DNS message to bytes.
pub fn encode_message(msg: &Message) -> DnsResult<Vec<u8>> {
    let mut buf = Vec::with_capacity(512);
    let mut encoder = BinEncoder::new(&mut buf);
    msg.emit(&mut encoder)?;
    Ok(buf)
}

/// Create a response skeleton mirroring the query header.
pub fn make_response(query: &Message) -> Message {
    let mut resp = Message::new(query.id, MessageType::Response, query.op_code);
    resp.metadata.recursion_desired = query.recursion_desired;
    resp.metadata.recursion_available = true;
    resp.metadata.response_code = ResponseCode::NoError;

    for q in &query.queries {
        resp.add_query(q.clone());
    }
    resp
}

/// Create an error response with the given RCODE.
pub fn make_error_response(query: &Message, rcode: ResponseCode) -> Message {
    let mut resp = make_response(query);
    resp.metadata.response_code = rcode;
    resp
}

/// Truncate message to fit within `max_bytes`, setting the TC bit.
pub fn truncate_to_udp(msg: &mut Message, max_bytes: usize) {
    // Encode, check length; if over budget, clear answers and set TC.
    if let Ok(encoded) = encode_message(msg) {
        if encoded.len() > max_bytes {
            msg.metadata.truncation = true;
            msg.answers.clear();
            msg.additionals.clear();
            msg.authorities.clear();
        }
    }
}

/// Extract the EDNS0 advertised payload size from a request (defaults to 512).
pub fn edns_payload_size(msg: &Message) -> u16 {
    msg.edns.as_ref().map(|e| e.max_payload()).unwrap_or(512)
}

/// Return true when the DNSSEC OK bit is set in the request.
pub fn dnssec_ok(msg: &Message) -> bool {
    msg.edns
        .as_ref()
        .map(|e| e.flags().dnssec_ok)
        .unwrap_or(false)
}

/// Build a simple A record.
pub fn a_record(name: &str, ttl: u32, addr: std::net::Ipv4Addr) -> DnsResult<Record> {
    let n = Name::from_str(name).map_err(|e| DnsError::Parse(proto_error_text(&e)))?;
    let mut r = Record::from_rdata(n, ttl, RData::A(hickory_proto::rr::rdata::A(addr)));
    r.dns_class = DNSClass::IN;
    Ok(r)
}

/// Build a simple AAAA record.
pub fn aaaa_record(name: &str, ttl: u32, addr: std::net::Ipv6Addr) -> DnsResult<Record> {
    let n = Name::from_str(name).map_err(|e| DnsError::Parse(proto_error_text(&e)))?;
    let mut r = Record::from_rdata(n, ttl, RData::AAAA(hickory_proto::rr::rdata::AAAA(addr)));
    r.dns_class = DNSClass::IN;
    Ok(r)
}

/// Build a TXT record.
pub fn txt_record(name: &str, ttl: u32, texts: Vec<String>) -> DnsResult<Record> {
    let n = Name::from_str(name).map_err(|e| DnsError::Parse(proto_error_text(&e)))?;
    let txt = hickory_proto::rr::rdata::TXT::try_new(texts.into_iter().map(String::into_bytes))
        .map_err(|e| DnsError::Parse(e.to_string()))?;
    let mut r = Record::from_rdata(n, ttl, RData::TXT(txt));
    r.dns_class = DNSClass::IN;
    Ok(r)
}

/// Build a query (useful for health checks / forwarder probes).
pub fn make_query(name: &str, qtype: RecordType) -> DnsResult<Message> {
    let n = Name::from_str(name).map_err(|e| DnsError::Parse(proto_error_text(&e)))?;
    let mut q = Query::new();
    q.set_name(n);
    q.set_query_type(qtype);
    q.set_query_class(DNSClass::IN);

    let mut msg = Message::new(rand_id(), MessageType::Query, OpCode::Query);
    msg.metadata.recursion_desired = true;
    msg.add_query(q);
    Ok(msg)
}

fn rand_id() -> u16 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    (ns & 0xffff) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_empty_message() {
        let mut msg = Message::new(42, MessageType::Query, OpCode::Query);
        msg.metadata.recursion_desired = true;

        let encoded = encode_message(&msg).unwrap();
        let decoded = parse_message(&encoded).unwrap();
        assert_eq!(decoded.id, 42);
        assert_eq!(decoded.message_type, MessageType::Query);
    }

    #[test]
    fn make_response_copies_id_and_queries() {
        let mut query = Message::new(1234, MessageType::Query, OpCode::Query);

        let mut q = Query::new();
        q.set_name(Name::from_str("example.com.").unwrap());
        q.set_query_type(RecordType::A);
        q.set_query_class(DNSClass::IN);
        query.add_query(q);

        let resp = make_response(&query);
        assert_eq!(resp.id, 1234);
        assert_eq!(resp.message_type, MessageType::Response);
        assert_eq!(resp.queries.len(), 1);
    }

    #[test]
    fn a_record_encodes() {
        let r = a_record("foo.example.com.", 300, "1.2.3.4".parse().unwrap()).unwrap();
        assert_eq!(r.record_type(), RecordType::A);
        assert_eq!(r.ttl, 300);
    }
}
