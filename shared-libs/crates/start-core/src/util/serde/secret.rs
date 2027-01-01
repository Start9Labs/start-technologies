use std::io::{self, Write};

use serde::{Deserialize, Serialize};
use serde_json::de::{SliceRead, ZeroizingScratch};
use zeroize::Zeroizing;

#[derive(Default)]
struct SecretWriter(Zeroizing<Vec<u8>>);

impl Write for SecretWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let required = self
            .0
            .len()
            .checked_add(bytes.len())
            .ok_or(io::ErrorKind::OutOfMemory)?;
        if required > self.0.capacity() {
            let capacity = required.max(self.0.capacity().saturating_mul(2)).max(128);
            let mut grown = Zeroizing::new(Vec::with_capacity(capacity));
            grown.extend_from_slice(&self.0);
            self.0 = grown;
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Wipes the output allocation on drop and every replaced allocation during growth.
/// Values and serializer-owned temporaries retain their own memory policy.
pub(crate) fn to_vec<T: Serialize>(value: &T) -> serde_json::Result<Zeroizing<Vec<u8>>> {
    let mut writer = SecretWriter::default();
    serde_json::to_writer(&mut writer, value)?;
    Ok(writer.0)
}

/// Drops zeroizing parser scratch before returning, including on parse failure.
/// Input, output, visitor temporaries and error text retain their own memory policy.
pub(crate) fn from_slice<'de, T: Deserialize<'de>>(bytes: &'de [u8]) -> serde_json::Result<T> {
    let mut deserializer = deserializer(bytes);
    let value = T::deserialize(&mut deserializer)?;
    deserializer.end()?;
    Ok(value)
}

fn deserializer(bytes: &[u8]) -> serde_json::Deserializer<SliceRead<'_>, ZeroizingScratch> {
    serde_json::Deserializer::with_scratch(SliceRead::new(bytes), ZeroizingScratch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_json_keeps_native_bytes_through_output_growth() {
        let value = Zeroizing::new("secret\\\"\n\tκλειδί".repeat(4096));
        let encoded = to_vec(&value).unwrap();
        assert_eq!(*encoded, serde_json::to_vec(&value).unwrap());
        let decoded: Zeroizing<String> = from_slice(&encoded).unwrap();
        assert_eq!(*decoded, *value);
        let _: serde_json::Deserializer<_, ZeroizingScratch> = deserializer(&encoded);
    }

    #[test]
    fn secret_json_rejects_incomplete_or_trailing_input() {
        for bytes in [
            &br#""secret\n"#[..],
            &br#""secret\q""#[..],
            &br#""secret\n" null"#[..],
        ] {
            assert!(from_slice::<Zeroizing<String>>(bytes).is_err());
        }
        assert_eq!(
            &*from_slice::<Zeroizing<String>>(br#""secret\n" "#).unwrap(),
            "secret\n"
        );
    }

    #[test]
    fn secret_writer_preserves_bytes_across_every_growth() {
        let mut writer = SecretWriter::default();
        for i in 0..4096 {
            writer.write_all(&[i as u8]).unwrap();
        }
        assert_eq!(writer.0.len(), 4096);
        assert!(
            writer
                .0
                .iter()
                .enumerate()
                .all(|(i, byte)| *byte == i as u8)
        );
    }

    #[test]
    fn secret_json_propagates_serializer_failure_and_unwind() {
        struct Fails(bool);
        impl Serialize for Fails {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                use serde::ser::SerializeSeq;
                let mut seq = serializer.serialize_seq(Some(2))?;
                seq.serialize_element(&"secret".repeat(4096))?;
                if self.0 {
                    panic!("serializer failure");
                }
                Err(serde::ser::Error::custom("serializer failure"))
            }
        }
        assert!(to_vec(&Fails(false)).is_err());
        assert!(std::panic::catch_unwind(|| to_vec(&Fails(true))).is_err());
    }
}
