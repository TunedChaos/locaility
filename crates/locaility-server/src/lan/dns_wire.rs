// crates/locaility-server/src/lan/dns_wire.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Minimal DNS wire codec for mDNS/DNS-SD advertisement on the LAN. Supports
//! PTR/SRV/TXT/A/AAAA records, RFC 1035 name compression with strict loop and
//! hop guards, and display-text sanitization that strips secrets and paths.

pub const TYPE_A: u16 = 1;
pub const TYPE_PTR: u16 = 12;
pub const TYPE_TXT: u16 = 16;
pub const TYPE_AAAA: u16 = 28;
pub const TYPE_SRV: u16 = 33;
//TODO(issue-168-m2): used by active mDNS/DNS client queries in Milestone 2.
#[allow(dead_code)]
pub const TYPE_ANY: u16 = 255;
pub const CLASS_IN: u16 = 1;
pub const MAX_DNS_PACKET_BYTES: usize = 9000;
pub const MAX_COMPRESSION_HOPS: usize = 16;

const HEADER_LEN: usize = 12;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DnsRecordData {
    Ptr(String),
    Srv {
        priority: u16,
        weight: u16,
        port: u16,
        target: String,
    },
    Txt(Vec<String>),
    A([u8; 4]),
    Aaaa([u8; 16]),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsQuestion {
    pub name: String,
    pub qtype: u16,
    pub qclass: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsRecord {
    pub name: String,
    pub rtype: u16,
    pub rclass: u16,
    pub ttl: u32,
    pub data: DnsRecordData,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DnsPacket {
    pub id: u16,
    pub is_response: bool,
    pub questions: Vec<DnsQuestion>,
    pub answers: Vec<DnsRecord>,
}

/// Encode a DNS packet. Names are emitted with full labels (no compression),
/// which keeps the codec simple and round-trip safe within the size cap.
pub fn encode_packet(pkt: &DnsPacket) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(HEADER_LEN);
    out.push((pkt.id >> 8) as u8);
    out.push((pkt.id & 0xff) as u8);
    let flags: u16 = if pkt.is_response { 0x8400 } else { 0x0000 };
    out.push((flags >> 8) as u8);
    out.push((flags & 0xff) as u8);
    out.push((pkt.questions.len() >> 8) as u8);
    out.push((pkt.questions.len() & 0xff) as u8);
    out.push((pkt.answers.len() >> 8) as u8);
    out.push((pkt.answers.len() & 0xff) as u8);
    out.push(0);
    out.push(0); // nscount
    out.push(0);
    out.push(0); // arcount

    for q in &pkt.questions {
        encode_name(&mut out, &q.name)?;
        out.push((q.qtype >> 8) as u8);
        out.push((q.qtype & 0xff) as u8);
        out.push((q.qclass >> 8) as u8);
        out.push((q.qclass & 0xff) as u8);
    }
    for a in &pkt.answers {
        encode_name(&mut out, &a.name)?;
        out.push((a.rtype >> 8) as u8);
        out.push((a.rtype & 0xff) as u8);
        out.push((a.rclass >> 8) as u8);
        out.push((a.rclass & 0xff) as u8);
        out.push((a.ttl >> 24) as u8);
        out.push((a.ttl >> 16) as u8);
        out.push((a.ttl >> 8) as u8);
        out.push((a.ttl & 0xff) as u8);
        let mut rdata = Vec::new();
        encode_record_data(&mut rdata, a.rtype, &a.data)?;
        let rdlen =
            u16::try_from(rdata.len()).map_err(|_| "dns rdata exceeds 65535 bytes".to_string())?;
        out.extend_from_slice(&rdlen.to_be_bytes());
        out.extend_from_slice(&rdata);
    }
    if out.len() > MAX_DNS_PACKET_BYTES {
        return Err("encoded dns packet exceeds size cap".to_string());
    }
    Ok(out)
}

/// Encode a domain name as length-prefixed labels with a terminating zero.
/// A trailing dot in the input is accepted and not emitted as an empty label.
fn encode_name(out: &mut Vec<u8>, name: &str) -> Result<(), String> {
    let trimmed = name.strip_suffix('.').unwrap_or(name);
    if trimmed.is_empty() {
        out.push(0);
        return Ok(());
    }
    for label in trimmed.split('.') {
        if label.is_empty() {
            return Err("dns name contains an empty label".to_string());
        }
        if label.len() > 63 {
            return Err("dns label exceeds 63 bytes".to_string());
        }
        out.push(label.len() as u8);
        out.extend_from_slice(label.as_bytes());
    }
    out.push(0);
    Ok(())
}

fn encode_record_data(out: &mut Vec<u8>, rtype: u16, data: &DnsRecordData) -> Result<(), String> {
    match (rtype, data) {
        (TYPE_PTR, DnsRecordData::Ptr(target)) => {
            encode_name(out, target)?;
        }
        (
            TYPE_SRV,
            DnsRecordData::Srv {
                priority,
                weight,
                port,
                target,
            },
        ) => {
            out.push((*priority >> 8) as u8);
            out.push((*priority & 0xff) as u8);
            out.push((*weight >> 8) as u8);
            out.push((*weight & 0xff) as u8);
            out.push((*port >> 8) as u8);
            out.push((*port & 0xff) as u8);
            encode_name(out, target)?;
        }
        (TYPE_TXT, DnsRecordData::Txt(strings)) => {
            let mut total = 0usize;
            for s in strings {
                if s.len() > 255 {
                    return Err("txt string exceeds 255 bytes".to_string());
                }
                total += 1 + s.len();
            }
            if total > 512 {
                return Err("txt rdata exceeds 512 bytes".to_string());
            }
            for s in strings {
                out.push(s.len() as u8);
                out.extend_from_slice(s.as_bytes());
            }
        }
        (TYPE_A, DnsRecordData::A(bytes)) => out.extend_from_slice(bytes),
        (TYPE_AAAA, DnsRecordData::Aaaa(bytes)) => out.extend_from_slice(bytes),
        _ => return Err("unsupported dns record type/data combination".to_string()),
    }
    Ok(())
}

/// Decode a DNS packet. Authority RRs are skipped; additional RRs are parsed
/// and appended to `answers` so mDNS consumers see every record in one list.
pub fn decode_packet(bytes: &[u8]) -> Result<DnsPacket, String> {
    if bytes.len() < HEADER_LEN {
        return Err("dns packet shorter than header".to_string());
    }
    if bytes.len() > MAX_DNS_PACKET_BYTES {
        return Err("dns packet exceeds size cap".to_string());
    }
    let mut dec = DnsDecoder { bytes, pos: 0 };
    let id = dec.read_u16()?;
    let flags = dec.read_u16()?;
    let is_response = (flags & 0x8000) != 0;
    let qdcount = dec.read_u16()?;
    let ancount = dec.read_u16()?;
    let nscount = dec.read_u16()?;
    let arcount = dec.read_u16()?;

    let mut questions = Vec::new();
    for _ in 0..qdcount {
        let name = dec.read_name()?;
        let qtype = dec.read_u16()?;
        let qclass = dec.read_u16()?;
        questions.push(DnsQuestion {
            name,
            qtype,
            qclass,
        });
    }

    let mut answers = Vec::new();
    for _ in 0..ancount {
        answers.push(dec.read_record()?);
    }
    for _ in 0..nscount {
        dec.read_record()?;
    }
    for _ in 0..arcount {
        answers.push(dec.read_record()?);
    }

    Ok(DnsPacket {
        id,
        is_response,
        questions,
        answers,
    })
}

struct DnsDecoder<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> DnsDecoder<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        if self.pos + n > self.bytes.len() {
            return Err("dns packet truncated".to_string());
        }
        let slice = &self.bytes[self.pos..self.pos + n];
        self.pos += n;
        Ok(slice)
    }

    fn read_u16(&mut self) -> Result<u16, String> {
        let b = self.take(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    fn read_u32(&mut self) -> Result<u32, String> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// Read a domain name, following RFC 1035 compression pointers with a
    /// visited-pointer set and a hard hop cap so loops fail fast. Decoded names
    /// always carry a trailing dot.
    fn read_name(&mut self) -> Result<String, String> {
        let mut labels: Vec<String> = Vec::new();
        let mut pos = self.pos;
        let mut hops = 0usize;
        let mut seen_ptrs: Vec<usize> = Vec::new();
        let mut end_pos = self.pos;
        let mut jumped = false;
        loop {
            if pos >= self.bytes.len() {
                return Err("dns name runs past packet end".to_string());
            }
            let b = self.bytes[pos];
            if b == 0 {
                pos += 1;
                if !jumped {
                    end_pos = pos;
                }
                break;
            }
            if b & 0xC0 == 0xC0 {
                if pos + 2 > self.bytes.len() {
                    return Err("truncated dns compression pointer".to_string());
                }
                if seen_ptrs.contains(&pos) {
                    return Err("dns compression pointer loop".to_string());
                }
                seen_ptrs.push(pos);
                hops += 1;
                if hops > MAX_COMPRESSION_HOPS {
                    return Err("dns compression hop limit exceeded".to_string());
                }
                let target = (((b & 0x3F) as usize) << 8) | self.bytes[pos + 1] as usize;
                if !jumped {
                    end_pos = pos + 2;
                    jumped = true;
                }
                pos = target;
                continue;
            }
            if b & 0xC0 != 0 {
                return Err("unsupported dns label type".to_string());
            }
            let len = b as usize;
            if len > 63 {
                return Err("dns label exceeds 63 bytes".to_string());
            }
            if pos + 1 + len > self.bytes.len() {
                return Err("dns label runs past packet end".to_string());
            }
            let label = std::str::from_utf8(&self.bytes[pos + 1..pos + 1 + len])
                .map_err(|_| "dns label is not valid utf-8".to_string())?;
            labels.push(label.to_string());
            pos += 1 + len;
        }
        self.pos = end_pos;
        if labels.is_empty() {
            return Ok(".".to_string());
        }
        let mut name = labels.join(".");
        name.push('.');
        Ok(name)
    }

    fn read_record(&mut self) -> Result<DnsRecord, String> {
        let name = self.read_name()?;
        let rtype = self.read_u16()?;
        let rclass = self.read_u16()?;
        let ttl = self.read_u32()?;
        let rdlength = self.read_u16()? as usize;
        let rdata_start = self.pos;
        let rdata = self.take(rdlength)?;
        let data = decode_record_data(rtype, self.bytes, rdata_start, rdata)?;
        Ok(DnsRecord {
            name,
            rtype,
            rclass,
            ttl,
            data,
        })
    }
}

fn decode_record_data(
    rtype: u16,
    packet: &[u8],
    rdata_start: usize,
    rdata: &[u8],
) -> Result<DnsRecordData, String> {
    match rtype {
        TYPE_PTR => {
            let mut dec = DnsDecoder {
                bytes: &packet[..rdata_start + rdata.len()],
                pos: rdata_start,
            };
            let target = dec.read_name()?;
            Ok(DnsRecordData::Ptr(target))
        }
        TYPE_SRV => {
            if rdata.len() < 6 {
                return Err("srv rdata too short".to_string());
            }
            let priority = u16::from_be_bytes([rdata[0], rdata[1]]);
            let weight = u16::from_be_bytes([rdata[2], rdata[3]]);
            let port = u16::from_be_bytes([rdata[4], rdata[5]]);
            let mut dec = DnsDecoder {
                bytes: &packet[..rdata_start + rdata.len()],
                pos: rdata_start + 6,
            };
            let target = dec.read_name()?;
            Ok(DnsRecordData::Srv {
                priority,
                weight,
                port,
                target,
            })
        }
        TYPE_TXT => {
            let mut strings = Vec::new();
            let mut pos = 0usize;
            while pos < rdata.len() {
                let len = rdata[pos] as usize;
                pos += 1;
                if len > 255 || pos + len > rdata.len() {
                    return Err("txt rdata malformed".to_string());
                }
                let s = std::str::from_utf8(&rdata[pos..pos + len])
                    .map_err(|_| "txt string is not valid utf-8".to_string())?;
                strings.push(s.to_string());
                pos += len;
            }
            Ok(DnsRecordData::Txt(strings))
        }
        TYPE_A => {
            if rdata.len() != 4 {
                return Err("a rdata must be 4 bytes".to_string());
            }
            let mut out = [0u8; 4];
            out.copy_from_slice(rdata);
            Ok(DnsRecordData::A(out))
        }
        TYPE_AAAA => {
            if rdata.len() != 16 {
                return Err("aaaa rdata must be 16 bytes".to_string());
            }
            let mut out = [0u8; 16];
            out.copy_from_slice(rdata);
            Ok(DnsRecordData::Aaaa(out))
        }
        _ => Err("unsupported dns record type".to_string()),
    }
}

/// Strip non-printable ASCII and redact secret/path markers, collapsing to at
/// most 63 characters. Empty input yields empty output; secret-like input that
/// redacts to nothing yields a safe fallback label.
pub fn sanitize_display_text(s: &str) -> String {
    if s.is_empty() {
        return String::new();
    }
    let secret_markers = [
        "sk-",
        "ghp_",
        "github_pat_",
        "AKIA",
        "Bearer ",
        "/home/",
        "/Users/",
        "C:\\Users\\",
        ".ssh",
    ];
    if secret_markers.iter().any(|m| s.contains(m)) {
        return "locaility-coordinator".to_string();
    }
    let mut cleaned = String::with_capacity(s.len().min(63));
    let mut prev_was_space = false;
    for c in s.chars() {
        if (0x20..=0x7E).contains(&(c as u32)) {
            if c == ' ' && prev_was_space {
                continue;
            }
            prev_was_space = c == ' ';
            cleaned.push(c);
        }
        // Non-printable characters are dropped entirely.
    }
    let cleaned = cleaned.trim().to_string();
    if cleaned.is_empty() {
        return "locaility-coordinator".to_string();
    }
    cleaned.chars().take(63).collect()
}
