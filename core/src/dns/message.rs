//! Builds and parses the DNS packet shapes this app needs: A/AAAA queries and responses.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

/// The two record types this app queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryType {
    A = 1,
    Aaaa = 28,
}

/// A malformed or error DNS response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsMessageError(pub String);

impl fmt::Display for DnsMessageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for DnsMessageError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsAnswer {
    pub addresses: Vec<IpAddr>,
    pub ttl: Duration,
}

/// Builds an A or AAAA query with recursion desired.
pub fn build_query(id: u16, hostname: &str, qtype: QueryType) -> Result<Vec<u8>, String> {
    let mut buf: Vec<u8> = Vec::with_capacity(32);
    buf.extend_from_slice(&[
        (id >> 8) as u8,
        id as u8,
        0x01, 0x00, // flags: recursion desired
        0x00, 0x01, // QDCOUNT 1
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ]);
    for label in hostname.trim_end_matches('.').split('.') {
        let bytes = label.as_bytes();
        if bytes.is_empty() || bytes.len() > 63 || !label.is_ascii() {
            return Err(format!("Invalid hostname label in '{hostname}'"));
        }
        buf.push(bytes.len() as u8);
        buf.extend_from_slice(bytes);
    }
    buf.push(0x00);
    buf.extend_from_slice(&[0x00, qtype as u8, 0x00, 0x01]); // QTYPE, QCLASS IN
    Ok(buf)
}

/// Parses a response, returning all A- and AAAA-record addresses and the minimum TTL among them.
pub fn parse(response: &[u8], expected_id: u16) -> Result<DnsAnswer, DnsMessageError> {
    let err = |m: &str| Err(DnsMessageError(m.to_string()));
    if response.len() < 12 {
        return err("Response too short");
    }
    let id = (response[0] as u16) << 8 | response[1] as u16;
    if id != expected_id {
        return err("Response transaction id mismatch");
    }
    if response[2] & 0x80 == 0 {
        return err("Packet is not a response");
    }
    let rcode = response[3] & 0x0F;
    if rcode != 0 {
        return Err(DnsMessageError(format!("Server returned error rcode {rcode}")));
    }
    let qd_count = (response[4] as usize) << 8 | response[5] as usize;
    let an_count = (response[6] as usize) << 8 | response[7] as usize;

    let mut pos = 12usize;
    for _ in 0..qd_count {
        skip_name(response, &mut pos)?;
        if pos + 4 > response.len() {
            return err("Truncated question record");
        }
        pos += 4; // QTYPE + QCLASS
    }

    let mut addresses = Vec::new();
    let mut min_ttl = u64::MAX;
    for _ in 0..an_count {
        skip_name(response, &mut pos)?;
        if pos + 10 > response.len() {
            return err("Truncated answer record");
        }
        let rtype = (response[pos] as u16) << 8 | response[pos + 1] as u16;
        let class = (response[pos + 2] as u16) << 8 | response[pos + 3] as u16;
        let ttl = (response[pos + 4] as u64) << 24
            | (response[pos + 5] as u64) << 16
            | (response[pos + 6] as u64) << 8
            | response[pos + 7] as u64;
        let rd_length = (response[pos + 8] as usize) << 8 | response[pos + 9] as usize;
        pos += 10;
        if pos + rd_length > response.len() {
            return err("Truncated answer rdata");
        }
        if rtype == QueryType::A as u16 && class == 1 && rd_length == 4 {
            addresses.push(IpAddr::V4(Ipv4Addr::new(
                response[pos],
                response[pos + 1],
                response[pos + 2],
                response[pos + 3],
            )));
            min_ttl = min_ttl.min(ttl);
        } else if rtype == QueryType::Aaaa as u16 && class == 1 && rd_length == 16 {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&response[pos..pos + 16]);
            addresses.push(IpAddr::V6(Ipv6Addr::from(octets)));
            min_ttl = min_ttl.min(ttl);
        }
        pos += rd_length;
    }
    let ttl = if addresses.is_empty() {
        Duration::ZERO
    } else {
        Duration::from_secs(min_ttl)
    };
    Ok(DnsAnswer { addresses, ttl })
}

fn skip_name(data: &[u8], pos: &mut usize) -> Result<(), DnsMessageError> {
    loop {
        if *pos >= data.len() {
            return Err(DnsMessageError("Truncated name".into()));
        }
        let len = data[*pos];
        if len & 0xC0 == 0xC0 {
            if *pos + 1 >= data.len() {
                return Err(DnsMessageError("Truncated compression pointer".into()));
            }
            *pos += 2;
            return Ok(());
        }
        if len == 0 {
            *pos += 1;
            return Ok(());
        }
        if *pos + len as usize + 1 > data.len() {
            return Err(DnsMessageError("Truncated label".into()));
        }
        *pos += len as usize + 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a valid DNS response to `query` with one A record (test helper,
    /// port of DnsTestData.BuildResponse).
    pub(crate) fn build_response(query: &[u8], answer: IpAddr, ttl_seconds: u32) -> Vec<u8> {
        let mut buf = vec![
            query[0], query[1], // same transaction id
            0x81, 0x80, // QR=1 (response), RD, RA, rcode 0
            0x00, 0x01, // QDCOUNT 1
            0x00, 0x01, // ANCOUNT 1
            0x00, 0x00, 0x00, 0x00,
        ];
        buf.extend_from_slice(&query[12..]); // echo the question section
        buf.extend_from_slice(&[0xC0, 0x0C]); // answer name: pointer to offset 12
        match answer {
            IpAddr::V4(v4) => {
                buf.extend_from_slice(&[0x00, 0x01, 0x00, 0x01]); // type A, class IN
                buf.extend_from_slice(&ttl_seconds.to_be_bytes());
                buf.extend_from_slice(&[0x00, 0x04]); // RDLENGTH 4
                buf.extend_from_slice(&v4.octets());
            }
            IpAddr::V6(v6) => {
                buf.extend_from_slice(&[0x00, 0x1C, 0x00, 0x01]); // type AAAA, class IN
                buf.extend_from_slice(&ttl_seconds.to_be_bytes());
                buf.extend_from_slice(&[0x00, 0x10]); // RDLENGTH 16
                buf.extend_from_slice(&v6.octets());
            }
        }
        buf
    }

    #[test]
    fn builds_a_query_for_hostname() {
        let query = build_query(0x2A, "example.com", QueryType::A).unwrap();
        let expected: Vec<u8> = vec![
            0x00, 0x2A, // id
            0x01, 0x00, // flags: RD
            0x00, 0x01, // QDCOUNT 1
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            7, b'e', b'x', b'a', b'm', b'p', b'l', b'e',
            3, b'c', b'o', b'm',
            0,
            0x00, 0x01, // QTYPE A
            0x00, 0x01, // QCLASS IN
        ];
        assert_eq!(expected, query);
    }

    #[test]
    fn rejects_invalid_hostname_label() {
        assert!(build_query(1, "bad..host", QueryType::A).is_err());
    }

    #[test]
    fn parses_response_with_compressed_name() {
        let query = build_query(0x2A, "example.com", QueryType::A).unwrap();
        let response = build_response(&query, IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)), 60);
        let answer = parse(&response, 0x2A).unwrap();
        assert_eq!(vec![IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))], answer.addresses);
        assert_eq!(Duration::from_secs(60), answer.ttl);
    }

    #[test]
    fn builds_an_aaaa_query() {
        let query = build_query(0x2A, "example.com", QueryType::Aaaa).unwrap();
        // Same as the A query except QTYPE = 28 (0x001C).
        assert_eq!(&[0x00, 0x1C], &query[query.len() - 4..query.len() - 2]);
    }

    #[test]
    fn parses_aaaa_response() {
        let query = build_query(0x2A, "example.com", QueryType::Aaaa).unwrap();
        let v6: Ipv6Addr = "2606:2800:220:1:248:1893:25c8:1946".parse().unwrap();
        let response = build_response(&query, IpAddr::V6(v6), 120);
        let answer = parse(&response, 0x2A).unwrap();
        assert_eq!(vec![IpAddr::V6(v6)], answer.addresses);
        assert_eq!(Duration::from_secs(120), answer.ttl);
    }

    #[test]
    fn parses_response_with_cname_before_a_record() {
        let query = build_query(7, "example.com", QueryType::A).unwrap();
        let mut buf = vec![
            0x00, 0x07, 0x81, 0x80,
            0x00, 0x01, // QDCOUNT
            0x00, 0x02, // ANCOUNT 2
            0x00, 0x00, 0x00, 0x00,
        ];
        buf.extend_from_slice(&query[12..]);
        // CNAME record: name ptr, type 5, class 1, ttl 30, rdlength 2, rdata = pointer (lazy but legal)
        buf.extend_from_slice(&[0xC0, 0x0C, 0x00, 0x05, 0x00, 0x01, 0x00, 0x00, 0x00, 0x1E, 0x00, 0x02, 0xC0, 0x0C]);
        // A record: name ptr, type 1, class 1, ttl 60, rdlength 4, 1.2.3.4
        buf.extend_from_slice(&[0xC0, 0x0C, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x3C, 0x00, 0x04, 1, 2, 3, 4]);
        let answer = parse(&buf, 7).unwrap();
        assert_eq!(vec![IpAddr::V4(Ipv4Addr::new(1, 2, 3, 4))], answer.addresses);
        assert_eq!(Duration::from_secs(60), answer.ttl);
    }

    #[test]
    fn throws_on_id_mismatch() {
        let query = build_query(1, "example.com", QueryType::A).unwrap();
        let response = build_response(&query, IpAddr::V4(Ipv4Addr::LOCALHOST), 60);
        assert!(parse(&response, 2).is_err());
    }

    #[test]
    fn throws_on_error_rcode() {
        let query = build_query(1, "example.com", QueryType::A).unwrap();
        let mut response = build_response(&query, IpAddr::V4(Ipv4Addr::LOCALHOST), 60);
        response[3] = response[3] & 0xF0 | 0x03; // NXDOMAIN
        let err = parse(&response, 1).unwrap_err();
        assert!(err.0.contains('3'));
    }

    #[test]
    fn throws_on_truncated_question_record() {
        let response: Vec<u8> = vec![
            0x00, 0x07, 0x81, 0x80,
            0x00, 0x01, // QDCOUNT
            0x00, 0x00, // ANCOUNT
            0x00, 0x00, 0x00, 0x00,
            7, b'e', b'x', b'a', b'm', b'p', b'l', b'e',
            3, b'c', b'o', b'm',
            0,
            0x00, 0x01, 0x00, // truncated QCLASS
        ];
        let err = parse(&response, 7).unwrap_err();
        assert!(err.0.contains("Truncated question"));
    }

    #[test]
    fn throws_on_truncated_compression_pointer() {
        let response: Vec<u8> = vec![
            0x00, 0x07, 0x81, 0x80,
            0x00, 0x01, // QDCOUNT
            0x00, 0x01, // ANCOUNT
            0x00, 0x00, 0x00, 0x00,
            7, b'e', b'x', b'a', b'm', b'p', b'l', b'e',
            3, b'c', b'o', b'm',
            0,
            0x00, 0x01, 0x00, 0x01,
            0xC0, // truncated answer name pointer
        ];
        let err = parse(&response, 7).unwrap_err();
        assert!(err.0.contains("Truncated compression pointer"));
    }
}
