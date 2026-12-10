//! `XSalsa20-Poly1305` / `XChaCha20-Poly1305` AEAD and `HSalsa20`/`HChaCha20`
//! key derivation.
//!
//! `DNSCrypt` v2 certificates advertise one of two cipher suites via their ES
//! version field:
//!
//! - `0x0001`: `X25519-XSalsa20Poly1305` (the original `DNSCrypt` construction).
//! - `0x0002`: `X25519-XChacha20Poly1305` (the modern, preferred construction).
//!
//! Both follow the `NaCl` secretbox construction: the first 32 keystream bytes
//! become the one-time Poly1305 key and the rest encrypt the message.

use chacha20::XChaCha20;
use chacha20::cipher::{KeyIvInit, StreamCipher};
use poly1305::Poly1305;
use poly1305::universal_hash::KeyInit;
use salsa20::XSalsa20;
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use crate::Error;

const TAG_LEN: usize = 16;

/// Which `DNSCrypt` AEAD construction a session uses, selected by the
/// certificate's ES version field. Ordered by preference.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum CipherSuite {
    /// ES version `0x0001`: `X25519-XSalsa20Poly1305`.
    XSalsa20Poly1305,
    /// ES version `0x0002`: `X25519-XChacha20Poly1305`.
    XChaCha20Poly1305,
}

impl CipherSuite {
    /// Derive the session key from a raw X25519 shared secret, i.e.
    /// `HSalsa20`/`HChaCha20` with an all-zero input.
    pub(crate) fn derive_key(self, shared_secret: &[u8; 32]) -> Zeroizing<[u8; 32]> {
        let zero = [0u8; 16];
        let key = match self {
            Self::XChaCha20Poly1305 => {
                chacha20::hchacha::<chacha20::R20>(shared_secret.into(), (&zero).into())
            }
            Self::XSalsa20Poly1305 => salsa20::hsalsa::<salsa20::cipher::consts::U10>(
                shared_secret.into(),
                (&zero).into(),
            ),
        };
        Zeroizing::new(key.into())
    }

    /// Encrypt `plaintext`, returning `[tag (16 bytes) | ciphertext]`.
    pub(crate) fn seal(self, key: &[u8; 32], nonce: &[u8; 24], plaintext: &[u8]) -> Vec<u8> {
        match self {
            Self::XChaCha20Poly1305 => {
                seal_with(XChaCha20::new(key.into(), nonce.into()), plaintext)
            }
            Self::XSalsa20Poly1305 => seal_with(XSalsa20::new(key.into(), nonce.into()), plaintext),
        }
    }

    /// Verify and decrypt the output of [`Self::seal`].
    ///
    /// # Errors
    ///
    /// [`Error::Protocol`] if `sealed` is shorter than the tag, or
    /// [`Error::AuthenticationFailure`] if the tag does not match.
    pub(crate) fn open(
        self,
        key: &[u8; 32],
        nonce: &[u8; 24],
        sealed: &[u8],
    ) -> Result<Vec<u8>, Error> {
        match self {
            Self::XChaCha20Poly1305 => open_with(XChaCha20::new(key.into(), nonce.into()), sealed),
            Self::XSalsa20Poly1305 => open_with(XSalsa20::new(key.into(), nonce.into()), sealed),
        }
    }
}

fn seal_with(mut cipher: impl StreamCipher, plaintext: &[u8]) -> Vec<u8> {
    let mac = one_time_mac(&mut cipher);
    let mut out = vec![0u8; TAG_LEN];
    out.extend_from_slice(plaintext);
    let (tag, body) = out.split_at_mut(TAG_LEN);
    cipher.apply_keystream(body);
    tag.copy_from_slice(&mac.compute_unpadded(body));
    out
}

fn open_with(mut cipher: impl StreamCipher, sealed: &[u8]) -> Result<Vec<u8>, Error> {
    let (tag, body) = sealed
        .split_first_chunk::<TAG_LEN>()
        .ok_or(Error::Protocol("ciphertext too short"))?;
    let expected = one_time_mac(&mut cipher).compute_unpadded(body);
    if !bool::from(expected.as_slice().ct_eq(tag.as_slice())) {
        return Err(Error::AuthenticationFailure);
    }

    let mut plaintext = body.to_vec();
    cipher.apply_keystream(&mut plaintext);
    Ok(plaintext)
}

/// Consume the first 32 keystream bytes as the one-time Poly1305 key.
fn one_time_mac(cipher: &mut impl StreamCipher) -> Poly1305 {
    let mut key = Zeroizing::new([0u8; 32]);
    cipher.apply_keystream(key.as_mut());
    Poly1305::new((&*key).into())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    const SUITES: [CipherSuite; 2] = [
        CipherSuite::XSalsa20Poly1305,
        CipherSuite::XChaCha20Poly1305,
    ];

    fn random_message() -> Vec<u8> {
        let mut msg = vec![0u8; rand::random_range(0..2048)];
        rand::fill(&mut msg[..]);
        msg
    }

    #[test]
    fn test_seal_open_roundtrip() {
        for suite in SUITES {
            let (key, nonce, msg) = (rand::random(), rand::random(), random_message());
            let sealed = suite.seal(&key, &nonce, &msg);
            assert_eq!(sealed.len(), TAG_LEN + msg.len());
            assert_eq!(suite.open(&key, &nonce, &sealed).unwrap(), msg);
        }
    }

    #[test]
    fn test_open_rejects_tampering_wrong_key_and_short_input() {
        for suite in SUITES {
            let (key, nonce, msg) = (rand::random(), rand::random(), random_message());
            let mut sealed = suite.seal(&key, &nonce, &msg);

            assert!(matches!(
                suite.open(&rand::random(), &nonce, &sealed),
                Err(Error::AuthenticationFailure)
            ));

            let pos = rand::random_range(0..sealed.len());
            sealed[pos] ^= 1 << rand::random_range(0..8);
            assert!(matches!(
                suite.open(&key, &nonce, &sealed),
                Err(Error::AuthenticationFailure)
            ));

            assert!(matches!(
                suite.open(&key, &nonce, &sealed[..TAG_LEN - 1]),
                Err(Error::Protocol(_))
            ));
        }
    }

    #[test]
    fn test_derive_key_depends_on_suite() {
        let secret = rand::random();
        assert_ne!(
            *CipherSuite::XSalsa20Poly1305.derive_key(&secret),
            *CipherSuite::XChaCha20Poly1305.derive_key(&secret)
        );
    }
}
