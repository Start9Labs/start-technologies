//! DNS wire-format building, parsing and padding, limited to the subset
//! `DNSCrypt` needs: single-question queries with EDNS0, their answer
//! sections, and ISO/IEC 7816-4 padding of encrypted payloads.

use crate::Error;
use crate::response::{Record, RecordType};

const HEADER_LEN: usize = 12;

/// Largest UDP response advertised via EDNS0 (RFC 6891).
const EDNS_UDP_SIZE: u16 = 4096;

/// EDNS0 Padding option code (RFC 7830).
const OPTION_PADDING: u16 = 12;

// ── Names ─────────────────────────────────────────────────────────────────────

/// A validated, lowercased domain name, held in DNS wire format.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct DomainName(Vec<u8>);

impl DomainName {
    /// Validate and encode `name` (RFC 1035 §2.3.4). A single trailing dot is
    /// accepted.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidDomain`] if the name is empty, has an empty label or a
    /// label over 63 bytes, or encodes to more than 255 bytes.
    pub(crate) fn new(name: &str) -> Result<Self, Error> {
        let name = name.strip_suffix('.').unwrap_or(name);
        if name.is_empty() {
            return Err(Error::InvalidDomain("domain name is empty"));
        }

        let mut wire = Vec::with_capacity(name.len().saturating_add(2));
        for label in name.split('.') {
            let len = u8::try_from(label.len())
                .ok()
                .filter(|len| (1..=63).contains(len))
                .ok_or(Error::InvalidDomain("domain label must be 1 to 63 bytes"))?;
            wire.push(len);
            wire.extend(label.bytes().map(|b| b.to_ascii_lowercase()));
        }
        wire.push(0);

        if wire.len() > 255 {
            return Err(Error::InvalidDomain(
                "domain name exceeds 255 bytes when encoded",
            ));
        }
        Ok(Self(wire))
    }

    /// Whether this name is `zone` (given in lowercase wire format) or one of
    /// its subdomains.
    pub(crate) fn is_in_zone(&self, zone: &[u8]) -> bool {
        let mut rest = self.0.as_slice();
        loop {
            if rest == zone {
                return true;
            }
            match rest.split_first() {
                Some((&len, labels)) if len != 0 => {
                    rest = labels.get(usize::from(len)..).unwrap_or_default();
                }
                _ => return false,
            }
        }
    }

    pub(crate) fn is_single_label(&self) -> bool {
        self.0
            .first()
            .is_some_and(|&len| self.0.get(usize::from(len).saturating_add(1)) == Some(&0))
    }
}

/// Build a single-question, recursion-desired query for `name` with an EDNS0
/// OPT record, padded (RFC 7830) to at least `min_len` bytes.
///
/// The AD bit asks the resolver for its DNSSEC verdict (RFC 6840 §5.7).
pub(crate) fn build_query(
    name: &DomainName,
    qtype: RecordType,
    txid: [u8; 2],
    min_len: usize,
) -> Vec<u8> {
    let [id_hi, id_lo] = txid;
    let mut query = vec![id_hi, id_lo, 0x01, 0x20, 0, 1, 0, 0, 0, 0, 0, 1];
    query.extend_from_slice(&name.0);
    query.extend_from_slice(&qtype.0.to_be_bytes());
    query.extend_from_slice(&[0x00, 0x01]); // QCLASS = IN

    // OPT: root owner, type 41, UDP payload size in CLASS, zero TTL.
    query.extend_from_slice(&[0, 0, 41]);
    query.extend_from_slice(&EDNS_UDP_SIZE.to_be_bytes());
    query.extend_from_slice(&[0, 0, 0, 0]);

    let unpadded = query.len().saturating_add(2);
    if min_len > unpadded {
        let pad = u16::try_from(min_len.saturating_sub(unpadded.saturating_add(4)))
            .unwrap_or(u16::MAX - 4);
        query.extend_from_slice(&pad.saturating_add(4).to_be_bytes());
        query.extend_from_slice(&OPTION_PADDING.to_be_bytes());
        query.extend_from_slice(&pad.to_be_bytes());
        query.resize(query.len().saturating_add(usize::from(pad)), 0);
    } else {
        query.extend_from_slice(&[0, 0]);
    }
    query
}

/// Whether the TC (truncated) header bit is set.
pub(crate) fn is_truncated(message: &[u8]) -> bool {
    message.get(2).is_some_and(|flags| flags & 0x02 != 0)
}

/// The 4-bit RCODE header field, or `None` if the header is cut short.
pub(crate) fn rcode(message: &[u8]) -> Option<u8> {
    message.get(3).map(|flags| flags & 0x0F)
}

// ── Padding ───────────────────────────────────────────────────────────────────

/// Pad `query` with ISO/IEC 7816-4 padding to a multiple of 64 bytes, at least
/// `min_len`, plus 0 to 2 random extra blocks to obscure its exact size.
pub(crate) fn pad_query(query: &[u8], min_len: usize) -> Vec<u8> {
    let mut padded = Vec::with_capacity(min_len.max(query.len()).saturating_add(192));
    padded.extend_from_slice(query);
    padded.push(0x80);

    let extra_blocks = crate::random_index(3);
    let target = padded
        .len()
        .max(min_len)
        .next_multiple_of(64)
        .saturating_add(extra_blocks.saturating_mul(64));
    padded.resize(target, 0x00);
    padded
}

/// Strip ISO/IEC 7816-4 padding in place.
///
/// # Errors
///
/// [`Error::Protocol`] if the last non-zero byte is not the `0x80` marker.
pub(crate) fn unpad_response(mut decrypted: Vec<u8>) -> Result<Vec<u8>, Error> {
    let marker = decrypted
        .iter()
        .rposition(|&b| b != 0x00)
        .filter(|&pos| decrypted.get(pos) == Some(&0x80))
        .ok_or(Error::Protocol("invalid ISO/IEC 7816-4 padding"))?;
    decrypted.truncate(marker);
    Ok(decrypted)
}

// ── Response parsing ──────────────────────────────────────────────────────────

/// Iterate over the answer section, stopping at the first malformed record.
pub(crate) fn answers(message: &[u8]) -> impl Iterator<Item = Record<'_>> {
    let mut remaining = if message.len() < HEADER_LEN {
        0
    } else {
        read_u16(message, 6).unwrap_or(0)
    };
    let mut offset = question_end(message);

    std::iter::from_fn(move || {
        remaining = remaining.checked_sub(1)?;
        let fixed = skip_name(message, offset);
        let rtype = RecordType(read_u16(message, fixed)?);
        let ttl = u32::from_be_bytes(
            message
                .get(fixed.checked_add(4)?..fixed.checked_add(8)?)?
                .try_into()
                .ok()?,
        );
        let rdlength = usize::from(read_u16(message, fixed.checked_add(8)?)?);
        let start = fixed.checked_add(10)?;
        let end = start.checked_add(rdlength)?;
        let rdata = message.get(start..end)?;
        offset = end;
        Some(Record { rtype, ttl, rdata })
    })
}

/// Offset just past the single question: QNAME, QTYPE, QCLASS.
pub(crate) fn question_end(message: &[u8]) -> usize {
    skip_name(message, HEADER_LEN).saturating_add(4)
}

fn read_u16(data: &[u8], offset: usize) -> Option<u16> {
    let bytes = data.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_be_bytes(bytes.try_into().ok()?))
}

/// Offset just past the name at `offset`, which may end in a compression
/// pointer.
fn skip_name(data: &[u8], mut offset: usize) -> usize {
    while let Some(&len) = data.get(offset) {
        if len & 0xC0 == 0xC0 {
            return offset.saturating_add(2);
        }
        if len == 0 {
            return offset.saturating_add(1);
        }
        offset = offset.saturating_add(1).saturating_add(usize::from(len));
    }
    offset
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation,
    clippy::as_conversions
)]
pub(crate) mod tests {
    use super::*;
    use crate::testutil::build_response;

    pub(crate) fn random_label(len: usize) -> String {
        (0..len)
            .map(|_| {
                char::from(
                    b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-"
                        [rand::random_range(0..63)],
                )
            })
            .collect()
    }

    pub(crate) fn random_name() -> String {
        (0..rand::random_range(1..=3))
            .map(|_| random_label(rand::random_range(1..=63)))
            .collect::<Vec<_>>()
            .join(".")
    }

    #[test]
    fn test_domain_name_encodes_and_normalizes() {
        let name = random_name();
        let wire = DomainName::new(&name).unwrap();
        assert_eq!(
            wire,
            DomainName::new(&format!("{}.", name.to_uppercase())).unwrap()
        );

        let mut expected = Vec::new();
        for label in name.split('.') {
            expected.push(label.len() as u8);
            expected.extend(label.to_ascii_lowercase().bytes());
        }
        expected.push(0);
        assert_eq!(wire.0, expected);
        assert_eq!(wire.is_single_label(), !name.contains('.'));
    }

    #[test]
    fn test_domain_name_rejects_invalid() {
        let label = random_label(rand::random_range(1..=63));
        for bad in [
            String::new(),
            ".".to_string(),
            format!(".{label}"),
            format!("{label}..{label}"),
            format!("{label}.."),
            random_label(64),
            [random_label(63).as_str(); 4].join("."),
        ] {
            assert!(
                matches!(DomainName::new(&bad), Err(Error::InvalidDomain(_))),
                "{bad:?}"
            );
        }
        // 3 x 63-byte labels + one 61-byte label encodes to exactly 255 bytes.
        let max = format!(
            "{}.{}",
            [random_label(63).as_str(); 3].join("."),
            random_label(61)
        );
        assert_eq!(DomainName::new(&max).unwrap().0.len(), 255);
    }

    #[test]
    fn test_is_in_zone_matches_whole_labels_only() {
        let zone = random_label(rand::random_range(1..=20)).to_lowercase();
        let zone_wire = DomainName::new(&zone).unwrap().0;
        let sub = format!("{}.{zone}", random_name());
        assert!(DomainName::new(&zone).unwrap().is_in_zone(&zone_wire));
        assert!(DomainName::new(&sub).unwrap().is_in_zone(&zone_wire));
        assert!(
            !DomainName::new(&format!("x{zone}"))
                .unwrap()
                .is_in_zone(&zone_wire)
        );
        assert!(
            !DomainName::new(&format!("{zone}.x"))
                .unwrap()
                .is_in_zone(&zone_wire)
        );
    }

    #[test]
    fn test_build_query_layout_and_padding() {
        let name = DomainName::new(&random_name()).unwrap();
        let txid: [u8; 2] = rand::random();
        let qtype = RecordType(rand::random());
        let query = build_query(&name, qtype, txid, 0);
        assert_eq!(
            query[..HEADER_LEN],
            [txid[0], txid[1], 1, 0x20, 0, 1, 0, 0, 0, 0, 0, 1]
        );
        let end = question_end(&query);
        assert_eq!(query[HEADER_LEN..end - 4], name.0);
        assert_eq!(query[end - 4..end - 2], qtype.0.to_be_bytes());
        assert_eq!(query[end..], [0, 0, 41, 0x10, 0, 0, 0, 0, 0, 0, 0]);
        assert!(!is_truncated(&query));

        let min_len = rand::random_range(query.len() + 1..2048);
        let padded = build_query(&name, qtype, txid, min_len);
        assert!(padded.len() >= min_len && padded.len() <= min_len + 4);
        let rdlen = u16::from_be_bytes([padded[end + 9], padded[end + 10]]);
        assert_eq!(usize::from(rdlen), padded.len() - end - 11);
        assert_eq!(padded[end + 11..end + 13], OPTION_PADDING.to_be_bytes());
    }

    #[test]
    fn test_answers_never_read_past_truncated_input() {
        let query = build_query(
            &DomainName::new(&random_name()).unwrap(),
            RecordType::A,
            rand::random(),
            0,
        );
        let response = build_response(
            &query,
            &[
                (RecordType::A, 1, rand::random::<[u8; 4]>().to_vec()),
                (RecordType::TXT, 1, vec![3, b'a', b'b', b'c']),
            ],
        );
        assert_eq!(answers(&response).count(), 2);
        for len in 0..response.len() {
            assert!(answers(&response[..len]).count() < 2);
        }
    }

    #[test]
    fn test_pad_unpad_roundtrip() {
        let mut query = vec![0u8; rand::random_range(0..600)];
        rand::fill(&mut query[..]);
        let min_len = rand::random_range(0..1024);

        let padded = pad_query(&query, min_len);
        assert!(padded.len() >= min_len.max(query.len() + 1));
        assert!(padded.len().is_multiple_of(64));
        assert!(padded.len() < (min_len.max(query.len() + 1)).next_multiple_of(64) + 3 * 64);
        assert_eq!(unpad_response(padded).unwrap(), query);

        for bad in [vec![], vec![0; 8], vec![1, 0x80, 0x7f, 0]] {
            assert!(matches!(unpad_response(bad), Err(Error::Protocol(_))));
        }
    }
}
