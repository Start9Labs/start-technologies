//! DNS stamps (`sdns://…`) for `DNSCrypt` resolvers and Anonymized `DNSCrypt`
//! relays, as specified at <https://dnscrypt.info/stamps-specifications>.

use std::net::{IpAddr, SocketAddr};

use crate::{Error, Relay, Resolver};

const PROTO_DNSCRYPT: u8 = 0x01;
const PROTO_DNSCRYPT_RELAY: u8 = 0x81;
const DEFAULT_PORT: u16 = 443;

impl Resolver {
    /// Parse a `DNSCrypt` server stamp (`sdns://AQ…`), as published in the
    /// [public resolver list].
    ///
    /// The informal properties (DNSSEC, no-logs, no-filter) are ignored.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidStamp`] if the stamp is malformed, is not a `DNSCrypt`
    /// stamp, has a host name instead of an IP address, or has a provider key
    /// that is not 32 bytes.
    ///
    /// # Example
    ///
    /// ```
    /// use dnscrypt::{DEFAULT_RESOLVERS, Resolver};
    ///
    /// let quad9 = Resolver::from_stamp(
    ///     "sdns://AQMAAAAAAAAADDkuOS45Ljk6ODQ0MyBnyEe4yHWM0SAkVUO-dWdG3zTfHYTAC4xHA2jfgh2GPhkyLmRuc2NyeXB0LWNlcnQucXVhZDkubmV0",
    /// )?;
    /// assert_eq!(quad9, DEFAULT_RESOLVERS[0]);
    /// # Ok::<(), dnscrypt::Error>(())
    /// ```
    ///
    /// [public resolver list]: https://github.com/DNSCrypt/dnscrypt-resolvers/blob/master/v3/public-resolvers.md
    pub fn from_stamp(stamp: &str) -> Result<Self, Error> {
        let bytes = decode(stamp, PROTO_DNSCRYPT)?;
        let mut rest = bytes.as_slice();
        take(&mut rest, 8)?; // informal properties
        let addr = parse_addr(length_prefixed(&mut rest)?)?;
        let provider_pk = length_prefixed(&mut rest)?
            .try_into()
            .map_err(|_| Error::InvalidStamp("provider key must be 32 bytes"))?;
        let provider_name = std::str::from_utf8(length_prefixed(&mut rest)?)
            .map_err(|_| Error::InvalidStamp("provider name is not UTF-8"))?
            .to_owned();
        finish(rest)?;
        Ok(Self {
            addr,
            provider_name: provider_name.into(),
            provider_pk,
        })
    }
}

impl Relay {
    /// Parse an Anonymized `DNSCrypt` relay stamp (`sdns://gQ…`), as
    /// published in the [public relay list].
    ///
    /// # Errors
    ///
    /// [`Error::InvalidStamp`] if the stamp is malformed, is not a relay
    /// stamp, or has a host name instead of an IP address.
    ///
    /// # Example
    ///
    /// ```
    /// use dnscrypt::Relay;
    ///
    /// let relay = Relay::from_stamp("sdns://gQ4xMzcuNzQuMjIzLjIzNA")?;
    /// assert_eq!(relay.addr, "137.74.223.234:443".parse().unwrap());
    /// # Ok::<(), dnscrypt::Error>(())
    /// ```
    ///
    /// [public relay list]: https://github.com/DNSCrypt/dnscrypt-resolvers/blob/master/v3/relays.md
    pub fn from_stamp(stamp: &str) -> Result<Self, Error> {
        let bytes = decode(stamp, PROTO_DNSCRYPT_RELAY)?;
        let mut rest = bytes.as_slice();
        let addr = parse_addr(length_prefixed(&mut rest)?)?;
        finish(rest)?;
        Ok(Self::new(addr))
    }
}

/// Decode the stamp, keeping everything after its expected protocol byte.
fn decode(stamp: &str, protocol: u8) -> Result<Vec<u8>, Error> {
    let encoded = stamp
        .strip_prefix("sdns://")
        .ok_or(Error::InvalidStamp("missing sdns:// prefix"))?;
    let mut bytes = base64url_decode(encoded).ok_or(Error::InvalidStamp("invalid base64url"))?;
    if bytes.first() != Some(&protocol) {
        return Err(Error::InvalidStamp("unexpected stamp protocol"));
    }
    bytes.remove(0);
    Ok(bytes)
}

fn take<'a>(rest: &mut &'a [u8], len: usize) -> Result<&'a [u8], Error> {
    let (head, tail) = rest
        .split_at_checked(len)
        .ok_or(Error::InvalidStamp("stamp is truncated"))?;
    *rest = tail;
    Ok(head)
}

fn length_prefixed<'a>(rest: &mut &'a [u8]) -> Result<&'a [u8], Error> {
    let (&len, tail) = rest
        .split_first()
        .ok_or(Error::InvalidStamp("stamp is truncated"))?;
    *rest = tail;
    take(rest, usize::from(len))
}

const fn finish(rest: &[u8]) -> Result<(), Error> {
    if rest.is_empty() {
        Ok(())
    } else {
        Err(Error::InvalidStamp("trailing data after stamp"))
    }
}

/// `IP`, `IP:port`, `[IPv6]` or `[IPv6]:port`, with port 443 by default.
fn parse_addr(raw: &[u8]) -> Result<SocketAddr, Error> {
    const INVALID: Error = Error::InvalidStamp("address must be an IP with an optional port");
    let addr = std::str::from_utf8(raw).map_err(|_| INVALID)?;
    if let Ok(addr) = addr.parse() {
        return Ok(addr);
    }
    let ip = addr
        .strip_prefix('[')
        .and_then(|a| a.strip_suffix(']'))
        .unwrap_or(addr);
    ip.parse::<IpAddr>()
        .map(|ip| SocketAddr::new(ip, DEFAULT_PORT))
        .map_err(|_| INVALID)
}

/// Unpadded URL-safe base64 (RFC 4648 §5). Trailing `=` is tolerated.
fn base64url_decode(encoded: &str) -> Option<Vec<u8>> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = Vec::with_capacity(encoded.len());
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in encoded.trim_end_matches('=').bytes() {
        let sextet = ALPHABET.iter().position(|&a| a == c)?;
        acc = acc.wrapping_shl(6) | u32::try_from(sextet).ok()?;
        bits = bits.wrapping_add(6);
        if bits >= 8 {
            bits = bits.wrapping_sub(8);
            let [byte, ..] = acc.wrapping_shr(bits).to_le_bytes();
            out.push(byte);
        }
    }
    // A single leftover character cannot encode a whole byte.
    (bits < 6).then_some(out)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
mod tests {
    use super::*;
    use crate::packet::tests::random_name;

    fn base64url_encode(bytes: &[u8]) -> String {
        const ALPHABET: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let bits: Vec<bool> = bytes
            .iter()
            .flat_map(|b| (0..8).rev().map(move |i| b >> i & 1 == 1))
            .collect();
        bits.chunks(6)
            .map(|chunk| {
                let v = (0..6).fold(0, |acc, i| {
                    acc << 1 | usize::from(chunk.get(i) == Some(&true))
                });
                char::from(ALPHABET[v])
            })
            .collect()
    }

    fn lp(field: &[u8]) -> Vec<u8> {
        [&[u8::try_from(field.len()).unwrap()], field].concat()
    }

    #[test]
    fn test_base64url_matches_rfc4648_vectors() {
        for (encoded, decoded) in [
            ("", ""),
            ("Zg", "f"),
            ("Zm8", "fo"),
            ("Zm9v", "foo"),
            ("Zm9vYg==", "foob"),
            ("Zm9vYmE", "fooba"),
            ("Zm9vYmFy", "foobar"),
        ] {
            assert_eq!(base64url_decode(encoded).unwrap(), decoded.as_bytes());
        }
        assert_eq!(base64url_decode("-_-_").unwrap(), [0xfb, 0xff, 0xbf]);
        assert!(base64url_decode("Zm9vY").is_none());
        assert!(base64url_decode("Zm9v+g").is_none());
    }

    #[test]
    fn test_stamps_roundtrip_random_endpoints() {
        let port = rand::random::<u16>();
        let v4 = IpAddr::from(rand::random::<[u8; 4]>());
        let v6 = IpAddr::from(rand::random::<[u8; 16]>());
        for (text, addr) in [
            (format!("[{v6}]:{port}"), SocketAddr::new(v6, port)),
            (format!("[{v6}]"), SocketAddr::new(v6, DEFAULT_PORT)),
            (v4.to_string(), SocketAddr::new(v4, DEFAULT_PORT)),
        ] {
            let (pk, name): ([u8; 32], _) = (rand::random(), random_name());
            let resolver = [
                &[PROTO_DNSCRYPT][..],
                &rand::random::<[u8; 8]>(),
                &lp(text.as_bytes()),
                &lp(&pk),
                &lp(name.as_bytes()),
            ]
            .concat();
            let parsed = Resolver::from_stamp(&format!("sdns://{}", base64url_encode(&resolver)));
            assert_eq!(
                parsed.unwrap(),
                Resolver {
                    addr,
                    provider_name: name.into(),
                    provider_pk: pk
                }
            );

            let relay = [&[PROTO_DNSCRYPT_RELAY][..], &lp(text.as_bytes())].concat();
            let parsed = Relay::from_stamp(&format!("sdns://{}", base64url_encode(&relay)));
            assert_eq!(parsed.unwrap(), Relay::new(addr));
        }
    }

    #[test]
    fn test_stamps_reject_malformed_input() {
        let valid = [&[PROTO_DNSCRYPT_RELAY][..], &lp(b"192.0.2.1")].concat();
        let stamp = |bytes: &[u8]| format!("sdns://{}", base64url_encode(bytes));
        assert!(Relay::from_stamp(&stamp(&valid)).is_ok());

        for (bad, reason) in [
            (base64url_encode(&valid), "prefix"),
            ("sdns://!!".to_string(), "base64url"),
            (stamp(&[PROTO_DNSCRYPT]), "protocol"),
            (stamp(&valid[..valid.len() - 1]), "truncated"),
            (stamp(&[valid.as_slice(), &[0]].concat()), "trailing"),
            (
                stamp(&[&[PROTO_DNSCRYPT_RELAY][..], &lp(b"relay.example")].concat()),
                "address",
            ),
        ] {
            assert!(
                matches!(Relay::from_stamp(&bad), Err(Error::InvalidStamp(m)) if m.contains(reason)),
                "{reason}"
            );
        }

        let short_key = [
            &[PROTO_DNSCRYPT][..],
            &[0; 8],
            &lp(b"192.0.2.1"),
            &lp(&[0; 31]),
            &lp(b"x"),
        ]
        .concat();
        assert!(matches!(
            Resolver::from_stamp(&stamp(&short_key)),
            Err(Error::InvalidStamp(m)) if m.contains("32 bytes")
        ));
    }
}
