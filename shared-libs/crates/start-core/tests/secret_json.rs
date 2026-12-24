use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use serde::Serialize;
use start_core::fde::bootstrap;
use start_core::fde::credentials::Credentials;
use zeroize::Zeroizing;

#[path = "../src/util/serde/secret.rs"]
mod secret;

struct InspectingAllocator;
static RECORDING: AtomicBool = AtomicBool::new(false);
static FREED_SECRETS: AtomicUsize = AtomicUsize::new(0);
static EXCLUSIVE: Mutex<()> = Mutex::new(());
const SECRET: &str = "S3CR3T-credential-allocation";
const ENCODED_SECRET: &[u8] = b"UzNDUjNULWNyZWRlbnRpYWwtYWxsb2NhdGlvbg==";

// SAFETY: zero-filled allocations keep every inspected byte initialized; deallocation delegates to System.
unsafe impl GlobalAlloc for InspectingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if RECORDING.load(Ordering::SeqCst) {
            let bytes = unsafe { std::slice::from_raw_parts(ptr, layout.size()) };
            if bytes
                .windows(SECRET.len())
                .any(|bytes| bytes == SECRET.as_bytes())
                || bytes
                    .windows(ENCODED_SECRET.len())
                    .any(|bytes| bytes == ENCODED_SECRET)
            {
                FREED_SECRETS.fetch_add(1, Ordering::SeqCst);
            }
        }
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: InspectingAllocator = InspectingAllocator;

fn freed_secrets<T>(operation: impl FnOnce() -> T) -> usize {
    FREED_SECRETS.store(0, Ordering::SeqCst);
    RECORDING.store(true, Ordering::SeqCst);
    let output = operation();
    RECORDING.store(false, Ordering::SeqCst);
    drop(output);
    FREED_SECRETS.load(Ordering::SeqCst)
}

fn credentials() -> Credentials {
    Credentials {
        disk_guid: "bootstrap-test".into(),
        hostname: start_core::hostname::ServerHostname::new_from_input("fde-test".into()).unwrap(),
        identities: Default::default(),
        local_issuer: None,
        acme: Default::default(),
        network: None,
        network_profiles: [(
            "private.nmconnection".into(),
            start_core::net::wifi::NetworkProfile {
                contents: Zeroizing::new(
                    format!("[connection]\nsecret={SECRET}\\\"\n").repeat(4096),
                ),
                modified: (1, 2),
            },
        )]
        .into_iter()
        .collect(),
    }
}

#[test]
fn credential_serialization_wipes_growth_and_final_output() {
    let _exclusive = EXCLUSIVE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let credentials = credentials();
    let key = bootstrap::generate_key().unwrap();
    assert!(freed_secrets(|| serde_json::to_vec(&credentials).unwrap()) > 0);
    assert_eq!(freed_secrets(|| credentials.encrypt(&key).unwrap()), 0);
}

#[test]
fn credential_parsing_wipes_scratch_and_completed_output() {
    let _exclusive = EXCLUSIVE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let credentials = credentials();
    let plaintext = secret::to_vec(&credentials).unwrap();
    let key = bootstrap::generate_key().unwrap();
    let envelope = bootstrap::encrypt(&plaintext, &key).unwrap();
    assert!(freed_secrets(|| serde_json::from_slice::<Credentials>(&plaintext).unwrap()) > 0);
    assert_eq!(
        freed_secrets(|| drop(Credentials::decrypt(&envelope, &key).unwrap())),
        0
    );
}

#[test]
fn credential_parse_failure_wipes_scratch_and_partial_output() {
    let _exclusive = EXCLUSIVE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let credentials = credentials();
    let plaintext = secret::to_vec(&credentials).unwrap();
    let mut invalid = Zeroizing::new(plaintext[..plaintext.len() - 1].to_vec());
    invalid.extend_from_slice(b",\"hostname\":");
    let key = bootstrap::generate_key().unwrap();
    let envelope = bootstrap::encrypt(&invalid, &key).unwrap();
    assert!(
        freed_secrets(|| serde_json::from_slice::<Credentials>(&invalid)
            .err()
            .unwrap())
            > 0
    );
    assert_eq!(
        freed_secrets(|| Credentials::decrypt(&envelope, &key).err().unwrap()),
        0
    );
}

#[test]
fn failed_authentication_wipes_discarded_plaintext() {
    let _exclusive = EXCLUSIVE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let key = bootstrap::generate_key().unwrap();
    let nonce = [1; 12];
    let mut tag = [0; 16];
    let ciphertext = openssl::symm::encrypt_aead(
        openssl::symm::Cipher::aes_256_gcm(),
        &*key,
        Some(&nonce),
        b"",
        SECRET.as_bytes(),
        &mut tag,
    )
    .unwrap();
    tag[0] ^= 1;
    assert!(
        freed_secrets(|| openssl::symm::decrypt_aead(
            openssl::symm::Cipher::aes_256_gcm(),
            &*key,
            Some(&nonce),
            b"",
            &ciphertext,
            &tag,
        )
        .unwrap_err())
            > 0
    );
    let mut envelope = bootstrap::encrypt(SECRET.as_bytes(), &key).unwrap();
    let tag_end = envelope.len() - SECRET.len();
    envelope[tag_end - 1] ^= 1;
    assert_eq!(
        freed_secrets(|| bootstrap::decrypt(&envelope, &key).unwrap_err()),
        0
    );
}

struct Fails<'a>(&'a str, bool);
impl Serialize for Fails<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let mut sequence = serializer.serialize_seq(Some(2))?;
        sequence.serialize_element(self.0)?;
        if self.1 {
            panic!("serializer failure");
        }
        Err(serde::ser::Error::custom("serializer failure"))
    }
}

#[test]
fn serializer_failure_wipes_partial_output() {
    let _exclusive = EXCLUSIVE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let plaintext = Zeroizing::new(SECRET.repeat(4096));
    assert!(freed_secrets(|| serde_json::to_vec(&Fails(&plaintext, false)).unwrap_err()) > 0);
    assert_eq!(
        freed_secrets(|| secret::to_vec(&Fails(&plaintext, false)).unwrap_err()),
        0
    );
}

#[test]
fn serializer_unwind_wipes_partial_output() {
    let _exclusive = EXCLUSIVE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let plaintext = Zeroizing::new(SECRET.repeat(4096));
    assert!(
        freed_secrets(|| std::panic::catch_unwind(|| serde_json::to_vec(&Fails(&plaintext, true))))
            > 0
    );
    assert_eq!(
        freed_secrets(|| std::panic::catch_unwind(|| secret::to_vec(&Fails(&plaintext, true)))),
        0
    );
}

struct SecretDer;
impl start_core::util::serde::der64::DerEncoding for SecretDer {
    fn to_der<E: serde::ser::Error>(&self) -> Result<Vec<u8>, E> {
        Ok(SECRET.as_bytes().to_vec())
    }

    fn from_der<E: serde::de::Error>(bytes: &[u8]) -> Result<Self, E> {
        if bytes == SECRET.as_bytes() {
            Ok(Self)
        } else {
            Err(E::custom("invalid DER test value"))
        }
    }
}

#[test]
fn der_temporaries_are_wiped_for_canonical_legacy_and_invalid_input() {
    use start_core::util::serde::Der64;

    let _exclusive = EXCLUSIVE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let value = Der64(SecretDer);
    assert_eq!(freed_secrets(|| drop(secret::to_vec(&value).unwrap())), 0);
    let canonical = Zeroizing::new(serde_json::to_vec(&value).unwrap());
    assert_eq!(
        freed_secrets(|| serde_json::from_slice::<Der64<SecretDer>>(&canonical).unwrap()),
        0
    );
    let owned = serde_json::Value::String(value.to_string());
    assert_eq!(
        freed_secrets(|| serde_json::from_value::<Der64<SecretDer>>(owned).unwrap()),
        0
    );
    let legacy = Zeroizing::new(
        der::pem::encode_string("PRIVATE KEY", der::pem::LineEnding::LF, SECRET.as_bytes())
            .unwrap(),
    );
    assert_eq!(
        freed_secrets(|| legacy.parse::<Der64<SecretDer>>().unwrap()),
        0
    );
    let invalid = Zeroizing::new(format!("{}!", value));
    assert_eq!(
        freed_secrets(|| invalid.parse::<Der64<SecretDer>>().err().unwrap()),
        0
    );
}

struct SecretPem;
impl start_core::util::serde::PemEncoding for SecretPem {
    fn to_pem<E: serde::ser::Error>(&self) -> Result<String, E> {
        Ok(SECRET.to_owned())
    }

    fn from_pem<E: serde::de::Error>(value: &str) -> Result<Self, E> {
        if value == SECRET {
            Ok(Self)
        } else {
            Err(E::custom("invalid PEM test value"))
        }
    }
}

#[test]
fn pem_adapter_wipes_owned_encoding_and_decoding_temporaries() {
    use start_core::util::serde::Pem;

    let _exclusive = EXCLUSIVE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(
        freed_secrets(|| drop(secret::to_vec(&Pem(SecretPem)).unwrap())),
        0
    );
    let owned = serde_json::Value::String(SECRET.to_owned());
    assert_eq!(
        freed_secrets(|| serde_json::from_value::<Pem<SecretPem>>(owned).unwrap()),
        0
    );
}
