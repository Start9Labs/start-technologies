#![doc = include_str!("../../signed-session.md")]

use std::future::Future;

use hkdf::Hkdf;
use openssl::symm::{Cipher, Crypter, Mode, decrypt_aead, encrypt_aead};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroizing;

use super::commitment::request::binary::BinaryRequestProof;
use super::commitment::request::{RequestCommitment, RequestProof, unix_timestamp};
use super::{AnyVerifyingKey, Signer};
use crate::prelude::*;
use crate::rpc_continuations::Guid;
use crate::util::serde::binary::{ByteString, Integer};

mod cbor;

const PROTOCOL: &str = "Start-RPC-Session";
pub(crate) const VERSION: u8 = 1;
const CIPHER_KEY_BYTES: usize = 32;
const NONCE_BYTES: usize = 12;
pub(crate) const MAX_HANDSHAKE_BYTES: usize = 1024;
pub(crate) const MAX_HANDSHAKE_DEPTH: usize = 16;
pub(crate) const TAG_BYTES: usize = 16;
const MAX_RECORDS_PER_KEY: u64 = 1 << 32;

/// Logical admission intent, independent of deployment prefixes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, VisitVariants)]
#[serde(rename_all = "camelCase")]
pub enum Target {
    /// The shared JSON-RPC channel.
    Rpc,
    /// Redemption of this continuation, not another known capability.
    Continuation(Guid),
}

rpc_toolkit::reflect_ts!(Target);
rpc_toolkit::ts_export!(Target, namespaces = ["session"]);

#[derive(Serialize, Deserialize, VisitFields)]
#[serde(deny_unknown_fields)]
struct Message {
    protocol: String,
    version: u8,
    hello: Hello,
}

rpc_toolkit::reflect_ts!(Message);
rpc_toolkit::ts_export!(Message, namespaces = ["session"]);

#[derive(Serialize, Deserialize, VisitVariants)]
#[serde(tag = "role", rename_all = "camelCase", deny_unknown_fields)]
enum Hello {
    Client {
        ephemeral: ByteString<[u8; 32]>,
        target: Target,
    },
    Server {
        ephemeral: ByteString<[u8; 32]>,
        #[serde(rename = "clientHello")]
        client_hello: ByteString<[u8; 32]>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        temporary: bool,
    },
    /// Unsigned server answer to a refused client hello.
    Reject { reason: Rejection },
}

rpc_toolkit::reflect_ts!(Hello);

/// Why a server refused a client hello.
// Serde ignores unknown fields on internally tagged unit variants.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, VisitVariants)]
#[serde(tag = "code", rename_all = "camelCase", deny_unknown_fields)]
pub enum Rejection {
    /// Framing, CBOR, field, role or key material the protocol does not accept.
    Malformed {},
    /// A protocol name or version this server does not speak.
    UnsupportedProtocol {},
    /// A proof that verifies the captured body under none of this server's names.
    InvalidSignature {},
    /// A hello for a different endpoint than the one it reached.
    WrongTarget {},
    /// A nonce this server has already accepted.
    ReusedNonce {},
    /// A timestamp outside the window of this server's synchronized clock.
    /// The rejected nonce stays unrecorded.
    ClockSkew {
        /// The server's clock in Unix seconds.
        timestamp: Integer<i64>,
    },
}

rpc_toolkit::reflect_ts!(Rejection);
rpc_toolkit::ts_export!(Rejection, namespaces = ["session"]);

impl std::fmt::Display for Rejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&match self {
            Self::Malformed {} => t!("sign.session.malformed"),
            Self::UnsupportedProtocol {} => t!("sign.session.unsupported-protocol"),
            Self::InvalidSignature {} => t!("middleware.auth.invalid-request-signature"),
            Self::WrongTarget {} => t!("sign.session.wrong-target"),
            Self::ReusedNonce {} => t!("middleware.auth.replay-attack-detected"),
            Self::ClockSkew { .. } => t!("middleware.auth.timestamp-not-within-30s"),
        })
    }
}

impl std::error::Error for Rejection {}

impl Rejection {
    /// The rejection behind an error, distinct from transport or server failures.
    pub fn of(error: &Error) -> Option<&Self> {
        error.source.downcast_ref()
    }

    pub(crate) fn error(self, kind: ErrorKind) -> Error {
        Error::new(self, kind)
    }

    /// The unsigned record answering a refused hello.
    pub(crate) fn record(&self) -> Result<Vec<u8>, Error> {
        encode_body(Hello::Reject {
            reason: self.clone(),
        })
    }

    /// The server's answer from an unsigned reject record, else `None`.
    pub fn from_record(response: &[u8]) -> Option<Self> {
        if response.len() > MAX_HANDSHAKE_BYTES {
            return None;
        }
        let mut reader = std::io::Cursor::new(response);
        let message: Message = cbor::read(&mut reader).ok()?;
        match message {
            Message {
                protocol,
                version: VERSION,
                hello: Hello::Reject { reason },
            } if protocol == PROTOCOL && reader.position() as usize == response.len() => {
                Some(reason)
            }
            _ => None,
        }
    }
}

fn malformed() -> Error {
    Rejection::Malformed {}.error(ErrorKind::InvalidSignature)
}

fn invalid() -> Error {
    Error::new(
        eyre!("{}", t!("middleware.auth.invalid-request-signature")),
        ErrorKind::InvalidSignature,
    )
}

fn ephemeral() -> StaticSecret {
    StaticSecret::from(rand::random::<[u8; 32]>())
}

fn encode_body(hello: Hello) -> Result<Vec<u8>, Error> {
    let mut wire = Vec::new();
    serde_cbor::ser::into_writer(
        &Message {
            protocol: PROTOCOL.into(),
            version: VERSION,
            hello,
        },
        &mut wire,
    )
    .with_kind(ErrorKind::Serialization)?;
    Ok(wire)
}

async fn encode(
    signer: &Signer,
    context: &str,
    hello: Hello,
    timestamp: i64,
) -> Result<Vec<u8>, Error> {
    let mut wire = encode_body(hello)?;
    let proof = RequestProof::sign_commitment_at(signer, &wire, context, timestamp).await?;
    serde_cbor::ser::into_writer(&BinaryRequestProof::from(&proof), &mut wire)
        .with_kind(ErrorKind::Serialization)?;
    if wire.len() > MAX_HANDSHAKE_BYTES {
        return Err(invalid());
    }
    Ok(wire)
}

async fn decode(
    wire: &[u8],
    contexts: &[InternedString],
) -> Result<(Hello, RequestProof, InternedString), Error> {
    if wire.len() > MAX_HANDSHAKE_BYTES {
        return Err(malformed());
    }
    let mut reader = std::io::Cursor::new(wire);
    let message: Message = cbor::read(&mut reader)?;
    let body_end = reader.position() as usize;
    let proof: BinaryRequestProof = cbor::read(&mut reader)?;
    if reader.position() as usize != wire.len() {
        return Err(malformed());
    }
    if message.protocol != PROTOCOL || message.version != VERSION {
        return Err(Rejection::UnsupportedProtocol {}.error(ErrorKind::InvalidSignature));
    }
    let proof = RequestProof::from(proof);
    let context = proof.verify_commitment(&wire[..body_end], contexts).await?;
    Ok((message.hello, proof, context))
}

fn transcript(client: &[u8], server: &[u8]) -> [u8; 32] {
    let mut digest = Sha256::new();
    for message in [client, server] {
        digest.update((message.len() as u32).to_be_bytes());
        digest.update(message);
    }
    digest.finalize().into()
}

/// The server's proof identity and its admission scope.
#[derive(Clone)]
pub struct ServerIdentity {
    pub signer: Signer,
    pub temporary: bool,
}

impl ServerIdentity {
    pub fn temporary(signer: Signer) -> Self {
        Self {
            signer,
            temporary: true,
        }
    }
}

impl From<Signer> for ServerIdentity {
    fn from(signer: Signer) -> Self {
        Self {
            signer,
            temporary: false,
        }
    }
}

/// A verified server identity. Temporary identities must not enter fingerprint history.
#[derive(Clone, Debug)]
pub struct PeerIdentity {
    pub key: AnyVerifyingKey,
    pub temporary: bool,
}

/// A single connection's signed initiation, prepared before network deadlines.
pub struct PreparedClient {
    secret: StaticSecret,
    context: InternedString,
    message: Vec<u8>,
}

impl PreparedClient {
    /// Uses a fresh DH key and request commitment for every connection.
    pub async fn new(signer: &Signer, context: &str, target: Target) -> Result<Self, Error> {
        Self::at(signer, context, target, unix_timestamp()).await
    }

    /// As [`Self::new`], stamped with the given Unix seconds.
    pub async fn at(
        signer: &Signer,
        context: &str,
        target: Target,
        timestamp: i64,
    ) -> Result<Self, Error> {
        let secret = ephemeral();
        let message = encode(
            signer,
            context,
            Hello::Client {
                ephemeral: ByteString(PublicKey::from(&secret).to_bytes()),
                target,
            },
            timestamp,
        )
        .await?;
        Ok(Self {
            secret,
            context: context.into(),
            message,
        })
    }

    /// The signed client envelope, without the transport's length prefix.
    pub fn message(&self) -> &[u8] {
        &self.message
    }

    /// Authenticates the server response bound to this exact initiation.
    pub async fn finish(self, response: &[u8]) -> Result<(PeerIdentity, SessionCipher), Error> {
        let (
            Hello::Server {
                ephemeral,
                client_hello,
                temporary,
            },
            proof,
            _,
        ) = decode(response, std::slice::from_ref(&self.context)).await?
        else {
            return Err(invalid());
        };
        if client_hello.0 != <[u8; 32]>::from(Sha256::digest(&self.message)) {
            return Err(invalid());
        }
        let shared = self.secret.diffie_hellman(&PublicKey::from(ephemeral.0));
        if !shared.was_contributory() {
            return Err(invalid());
        }
        let cipher = SessionCipher::derive(
            shared.as_bytes(),
            &transcript(&self.message, response),
            Side::Client,
        )?;
        Ok((
            PeerIdentity {
                key: proof.signer,
                temporary,
            },
            cipher,
        ))
    }
}

/// Authenticates a client and applies the caller's replay policy before responding.
/// The expected target comes from the accepting route, not the client's claim.
pub async fn accept<F, Fut>(
    identity: &ServerIdentity,
    contexts: &[InternedString],
    request: &[u8],
    expected_target: &Target,
    accept_nonce: F,
) -> Result<(AnyVerifyingKey, InternedString, Vec<u8>, SessionCipher), Error>
where
    F: FnOnce(RequestCommitment) -> Fut,
    Fut: Future<Output = Result<(), Error>>,
{
    let (
        Hello::Client {
            ephemeral: remote,
            target,
        },
        proof,
        context,
    ) = decode(request, contexts).await?
    else {
        return Err(malformed());
    };
    if &target != expected_target {
        return Err(Rejection::WrongTarget {}.error(ErrorKind::InvalidSignature));
    }
    let secret = ephemeral();
    let shared = secret.diffie_hellman(&PublicKey::from(remote.0));
    if !shared.was_contributory() {
        return Err(malformed());
    }
    accept_nonce(proof.commitment).await?;
    let response = encode(
        &identity.signer,
        &context,
        Hello::Server {
            ephemeral: ByteString(PublicKey::from(&secret).to_bytes()),
            client_hello: ByteString(Sha256::digest(request).into()),
            temporary: identity.temporary,
        },
        unix_timestamp(),
    )
    .await?;
    let cipher = SessionCipher::derive(
        shared.as_bytes(),
        &transcript(request, &response),
        Side::Server,
    )?;
    Ok((proof.signer, context, response, cipher))
}

fn protocol_label() -> Vec<u8> {
    format!("{PROTOCOL} v{VERSION}\0").into_bytes()
}

#[derive(Clone, Copy)]
enum Side {
    Client,
    Server,
}

impl Side {
    fn code(self) -> u8 {
        match self {
            Self::Client => 0,
            Self::Server => 1,
        }
    }

    fn key_info(self) -> Vec<u8> {
        let direction = match self {
            Self::Client => b"client-to-server",
            Self::Server => b"server-to-client",
        };
        [protocol_label().as_slice(), direction].concat()
    }
}

struct RecordKey {
    key: Zeroizing<[u8; CIPHER_KEY_BYTES]>,
    aad: Vec<u8>,
    counter: u64,
}

impl RecordKey {
    fn nonce(&self) -> Result<[u8; NONCE_BYTES], Error> {
        if self.counter >= MAX_RECORDS_PER_KEY {
            return Err(invalid());
        }
        let mut nonce = [0; NONCE_BYTES];
        nonce[NONCE_BYTES - std::mem::size_of::<u64>()..]
            .copy_from_slice(&self.counter.to_be_bytes());
        Ok(nonce)
    }
}

/// Direction-separated AES-GCM records; framing and connection lifetime belong to the adapter.
pub struct SessionCipher {
    send: RecordKey,
    receive: RecordKey,
}

impl SessionCipher {
    fn derive(shared: &[u8; 32], transcript: &[u8; 32], side: Side) -> Result<Self, Error> {
        let hkdf = Hkdf::<Sha256>::new(Some(transcript), shared);
        let key = |direction: Side| -> Result<RecordKey, Error> {
            let mut key = Zeroizing::new([0; CIPHER_KEY_BYTES]);
            hkdf.expand(&direction.key_info(), &mut *key)
                .map_err(|_| invalid())?;
            Ok(RecordKey {
                key,
                aad: [protocol_label(), vec![direction.code()]].concat(),
                counter: 0,
            })
        };
        let client = key(Side::Client)?;
        let server = key(Side::Server)?;
        let (send, receive) = match side {
            Side::Client => (client, server),
            Side::Server => (server, client),
        };
        Ok(Self { send, receive })
    }

    /// Writes ciphertext and its tag; the caller supplies the record framing.
    pub fn write_message(&mut self, plaintext: &[u8], output: &mut [u8]) -> Result<usize, Error> {
        if output.len() < plaintext.len() + TAG_BYTES {
            return Err(invalid());
        }
        let mut tag = [0; TAG_BYTES];
        let ciphertext = encrypt_aead(
            Cipher::aes_256_gcm(),
            &*self.send.key,
            Some(&self.send.nonce()?),
            &self.send.aad,
            plaintext,
            &mut tag,
        )
        .map_err(|_| invalid())?;
        output[..ciphertext.len()].copy_from_slice(&ciphertext);
        output[ciphertext.len()..ciphertext.len() + TAG_BYTES].copy_from_slice(&tag);
        self.send.counter += 1;
        Ok(ciphertext.len() + TAG_BYTES)
    }

    /// Appends the ciphertext of the concatenated parts, then its tag, to the output.
    pub fn seal_into(
        &mut self,
        parts: &[&[u8]],
        output: &mut bytes::BytesMut,
    ) -> Result<(), Error> {
        let cipher = Cipher::aes_256_gcm();
        let mut crypter = Crypter::new(
            cipher,
            Mode::Encrypt,
            &*self.send.key,
            Some(&self.send.nonce()?),
        )
        .map_err(|_| invalid())?;
        crypter.aad_update(&self.send.aad).map_err(|_| invalid())?;
        let start = output.len();
        let length = parts.iter().map(|part| part.len()).sum::<usize>();
        output.resize(start + length + cipher.block_size(), 0);
        let mut written = 0;
        for part in parts {
            written += crypter
                .update(part, &mut output[start + written..])
                .map_err(|_| invalid())?;
        }
        written += crypter
            .finalize(&mut output[start + written..])
            .map_err(|_| invalid())?;
        output.truncate(start + written);
        let mut tag = [0; TAG_BYTES];
        crypter.get_tag(&mut tag).map_err(|_| invalid())?;
        output.extend_from_slice(&tag);
        self.send.counter += 1;
        Ok(())
    }

    /// Authentication failure requires the caller to terminate the channel.
    pub(crate) fn open_record(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>, Error> {
        let (data, tag) = ciphertext
            .split_last_chunk::<TAG_BYTES>()
            .ok_or_else(invalid)?;
        let plaintext = decrypt_aead(
            Cipher::aes_256_gcm(),
            &*self.receive.key,
            Some(&self.receive.nonce()?),
            &self.receive.aad,
            data,
            tag,
        )
        .map_err(|_| invalid())?;
        self.receive.counter += 1;
        Ok(plaintext)
    }

    /// Authentication failure requires the caller to terminate the channel.
    pub fn read_message(&mut self, ciphertext: &[u8], output: &mut [u8]) -> Result<usize, Error> {
        if output.len() < ciphertext.len().saturating_sub(TAG_BYTES) {
            return Err(invalid());
        }
        let plaintext = self.open_record(ciphertext)?;
        output[..plaintext.len()].copy_from_slice(&plaintext);
        Ok(plaintext.len())
    }
}

pub(crate) fn wire_profile() -> serde_json::Value {
    serde_json::json!({
        "protocol": PROTOCOL, "version": VERSION,
        "dh": "X25519", "kdf": "HKDF", "hash": "SHA-256", "cipher": "AES-GCM",
        "clientKeyInfo": Side::Client.key_info(), "serverKeyInfo": Side::Server.key_info(),
        "aadPrefix": protocol_label(), "tagBytes": TAG_BYTES, "maxRecordsPerKey": MAX_RECORDS_PER_KEY,
        "keyBytes": CIPHER_KEY_BYTES, "nonceBytes": NONCE_BYTES,
        "directions": { "client": Side::Client.code(), "server": Side::Server.code() },
        "rpcTarget": Target::Rpc,
    })
}

#[cfg(test)]
mod tests;
