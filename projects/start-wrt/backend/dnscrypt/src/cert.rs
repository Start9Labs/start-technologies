//! `DNSCrypt` v2 certificate parsing and Ed25519 signature verification.
//!
//! A `DNSCrypt` certificate is fetched as a TXT record from the resolver's
//! provider name (e.g. `2.dnscrypt-cert.quad9.net`) and has the following
//! on-wire layout (all integers big-endian):
//!
//! ```text
//! Offset  Size  Field
//! ------  ----  -----
//!      0     4  Magic ("DNSC")
//!      4     2  ES version (0x00 0x01 = XSalsa20-Poly1305, 0x00 0x02 = XChaCha20-Poly1305)
//!      6     2  Minor version (ignored)
//!      8    64  Ed25519 signature over bytes [72..]
//!     72    32  Short-term resolver public key (X25519)
//!    104     8  Client magic prefix
//!    112     4  Serial number
//!    116     4  Not-before timestamp (Unix seconds, u32)
//!    120     4  Not-after  timestamp (Unix seconds, u32)
//! ```

use ed25519_dalek::{Signature, VerifyingKey};

use crate::crypto::CipherSuite;

/// Any clock reading before this (2026-07-01) is treated as untrustworthy.
const MIN_KNOWN_TIME: u64 = 1_782_864_000;

/// A parsed and signature-verified `DNSCrypt` v2 certificate.
#[derive(Clone, Debug)]
pub(crate) struct Cert {
    /// Short-term resolver X25519 public key used for key agreement.
    pub(crate) resolver_pk: [u8; 32],
    /// Prefix the client must prepend to every encrypted query.
    pub(crate) client_magic: [u8; 8],
    pub(crate) serial: u32,
    /// Not-after timestamp (Unix seconds).
    pub(crate) ts_end: u32,
    pub(crate) cipher_suite: CipherSuite,
}

/// Parse and verify a raw `DNSCrypt` certificate against `provider_pk`.
///
/// Returns `None` if the blob is shorter than 124 bytes, has the wrong magic
/// or an unknown ES version, or fails Ed25519 verification. With a trusted
/// clock, also if it is outside its validity window or the system clock reads
/// earlier than 2026-07-01.
pub(crate) fn verify_cert(
    cert: &[u8],
    provider_pk: &[u8; 32],
    clock_trusted: bool,
) -> Option<Cert> {
    verify_cert_at(cert, provider_pk, clock_trusted.then(crate::unix_now))
}

fn verify_cert_at(cert: &[u8], provider_pk: &[u8; 32], now: Option<u64>) -> Option<Cert> {
    if cert.len() < 124 || cert.get(0..4)? != b"DNSC" {
        return None;
    }
    let cipher_suite = match cert.get(4..6)? {
        [0x00, 0x01] => CipherSuite::XSalsa20Poly1305,
        [0x00, 0x02] => CipherSuite::XChaCha20Poly1305,
        _ => return None,
    };

    let signature = Signature::from_bytes(cert.get(8..72)?.try_into().ok()?);
    VerifyingKey::from_bytes(provider_pk)
        .ok()?
        .verify_strict(cert.get(72..)?, &signature)
        .ok()?;

    let be_u32 = |at: usize| {
        Some(u32::from_be_bytes(
            cert.get(at..at.checked_add(4)?)?.try_into().ok()?,
        ))
    };
    let ts_start = be_u32(116)?;
    let ts_end = be_u32(120)?;
    if let Some(now) = now
        && (now < MIN_KNOWN_TIME || now < u64::from(ts_start) || now > u64::from(ts_end))
    {
        return None;
    }

    Some(Cert {
        resolver_pk: cert.get(72..104)?.try_into().ok()?,
        client_magic: cert.get(104..112)?.try_into().ok()?,
        serial: be_u32(112)?,
        ts_end,
        cipher_suite,
    })
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
mod tests {
    use super::*;
    use crate::testutil::{signed_cert, signing_key};

    fn random_now() -> u32 {
        rand::random_range(u32::try_from(MIN_KNOWN_TIME).unwrap() + 10_000..u32::MAX - 10_000)
    }

    #[test]
    fn test_verify_cert_accepts_both_suites() {
        let now = random_now();
        for (es, suite) in [
            (1, CipherSuite::XSalsa20Poly1305),
            (2, CipherSuite::XChaCha20Poly1305),
        ] {
            let (key, pk) = signing_key();
            let (resolver_pk, magic, serial) = (rand::random(), rand::random(), rand::random());
            let raw = signed_cert(&key, es, resolver_pk, magic, serial, now - 1, now + 1);
            let cert = verify_cert_at(&raw, &pk, Some(u64::from(now))).unwrap();
            assert_eq!(cert.cipher_suite, suite);
            assert_eq!(cert.resolver_pk, resolver_pk);
            assert_eq!(cert.client_magic, magic);
            assert_eq!(cert.serial, serial);
            assert_eq!(cert.ts_end, now + 1);
        }
    }

    #[test]
    fn test_verify_cert_rejects_invalid_certs() {
        let now = random_now();
        let (key, pk) = signing_key();
        let cert =
            |es, start, end| signed_cert(&key, es, rand::random(), rand::random(), 1, start, end);
        let check = |raw: &[u8]| verify_cert_at(raw, &pk, Some(u64::from(now)));

        let valid = cert(2, now - 1, now + 1);
        assert!(check(&valid).is_some());

        let mut tampered = valid.clone();
        tampered[rand::random_range(72..124)] ^= 1;
        assert!(check(&tampered).is_none());
        let mut bad_magic = valid.clone();
        bad_magic[rand::random_range(0..4)] ^= 1;
        assert!(check(&bad_magic).is_none());
        assert!(check(&valid[..123]).is_none());
        assert!(verify_cert_at(&valid, &signing_key().1, Some(u64::from(now))).is_none());

        assert!(check(&cert(3, now - 1, now + 1)).is_none());
        assert!(check(&cert(2, now + 1, now + 2)).is_none());
        assert!(check(&cert(2, now - 2, now - 1)).is_none());

        let forever = cert(2, 0, u32::MAX);
        assert!(verify_cert_at(&forever, &pk, Some(MIN_KNOWN_TIME)).is_some());
        assert!(verify_cert_at(&forever, &pk, Some(MIN_KNOWN_TIME - 1)).is_none());
    }

    #[test]
    fn test_verify_cert_skips_validity_while_the_clock_is_untrusted() {
        let now = random_now();
        let (key, pk) = signing_key();
        let cert = |start, end| signed_cert(&key, 2, rand::random(), rand::random(), 1, start, end);
        let expired = cert(now - 2, now - 1);
        let not_yet = cert(now + 1, now + 2);
        for raw in [&expired, &not_yet] {
            assert!(verify_cert_at(raw, &pk, Some(u64::from(now))).is_none());
            assert!(verify_cert_at(raw, &pk, None).is_some());
        }
        let mut tampered = expired.clone();
        tampered[rand::random_range(72..124)] ^= 1;
        assert!(verify_cert_at(&tampered, &pk, None).is_none());
        assert!(verify_cert_at(&expired, &signing_key().1, None).is_none());
    }
}
