//! Compact JSON encodings shared between clones of a [`Value`].
//!
//! [`Value::shared_json`] encodes a value once; clones of an object keep that encoding until
//! either is mutated. Serializing a [`Value`] then reuses an object's encoding for the compact
//! `serde_json` writers listed in [`writes_compact_json`], and [`to_json_segments`] hands it out
//! as a shared [`Bytes`] segment instead of copying it. Every other serializer, including pretty
//! or custom `serde_json` formatters, CBOR and [`to_value`](crate::to_value), sees the value
//! itself.

use std::cell::RefCell;
use std::io;
use std::sync::Arc;

use bytes::{Bytes, BytesMut};
use serde::Serialize;
use serde_json::value::RawValue;

use crate::{Error, ErrorKind, Value};

impl Value {
    /// Compact JSON of this value, encoded once for an object and every clone made of it
    /// before either is mutated, including clones made before the first call.
    ///
    /// Concurrent first calls on one object block until a single encoding finishes.
    pub fn shared_json(&self) -> Arc<RawValue> {
        let encode = || -> Arc<RawValue> {
            let json = serde_json::to_string(self).expect("a Value encodes as JSON");
            RawValue::from_string(json)
                .expect("serde_json emits valid JSON")
                .into()
        };
        match self {
            Value::Object(map) => map.json().get_or_init(encode).clone(),
            _ => encode(),
        }
    }

    /// The encoding an earlier [`Value::shared_json`] left on this object or a clone of it.
    pub(crate) fn cached_json(&self) -> Option<&Arc<RawValue>> {
        match self {
            Value::Object(map) => map.json().get(),
            _ => None,
        }
    }
}

/// The bytes of a shared encoding, without copying them.
pub fn json_bytes(json: Arc<RawValue>) -> Bytes {
    struct Owner(Arc<RawValue>);
    impl AsRef<[u8]> for Owner {
        fn as_ref(&self) -> &[u8] {
            self.0.get().as_bytes()
        }
    }
    Bytes::from_owner(Owner(json))
}

/// Compact JSON split into owned pieces and the shared encodings it embeds, in order.
pub fn to_json_segments<T>(value: &T) -> Result<Vec<Bytes>, Error>
where
    T: Serialize + ?Sized,
{
    let mut writer = SegmentWriter::default();
    serde_json::to_writer(&mut writer, value).map_err(|source| Error {
        kind: ErrorKind::Serialization,
        source,
    })?;
    Ok(writer.finish())
}

#[derive(Default)]
struct SegmentWriter {
    segments: Vec<Bytes>,
    owned: BytesMut,
}

impl SegmentWriter {
    fn finish(mut self) -> Vec<Bytes> {
        self.flush_owned();
        self.segments
    }

    fn flush_owned(&mut self) {
        if !self.owned.is_empty() {
            self.segments.push(self.owned.split().freeze());
        }
    }
}

thread_local! {
    /// The encoding `Value::serialize` is about to write through a `SegmentWriter`.
    static PENDING: RefCell<Option<Arc<RawValue>>> = const { RefCell::new(None) };
}

impl io::Write for SegmentWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let shared = PENDING.with(|pending| {
            let mut pending = pending.borrow_mut();
            let matches = pending
                .as_ref()
                .is_some_and(|json| std::ptr::eq(json.get().as_bytes(), buf));
            matches.then(|| pending.take()).flatten()
        });
        match shared {
            Some(json) => {
                self.flush_owned();
                self.segments.push(json_bytes(json));
            }
            None => self.owned.extend_from_slice(buf),
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Whether the serializer writes compact JSON verbatim through `serde_json`.
fn writes_compact_json<S: ?Sized>() -> bool {
    let id = typeid::of::<S>();
    id == typeid::of::<&mut serde_json::Serializer<Vec<u8>>>()
        || id == typeid::of::<&mut serde_json::Serializer<&mut Vec<u8>>>()
        || id == typeid::of::<&mut serde_json::Serializer<bytes::buf::Writer<BytesMut>>>()
        || id == typeid::of::<&mut serde_json::Serializer<&mut bytes::buf::Writer<BytesMut>>>()
        || id == typeid::of::<&mut serde_json::Serializer<&mut SegmentWriter>>()
}

/// The value's shared encoding, when it has one and the serializer copies it verbatim.
pub(crate) fn cached_for<S: ?Sized>(value: &Value) -> Option<&Arc<RawValue>> {
    value.cached_json().filter(|_| writes_compact_json::<S>())
}

/// Writes a shared encoding, as its own segment through a `SegmentWriter`.
pub(crate) fn serialize_shared<S>(json: &Arc<RawValue>, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    let segmented =
        typeid::of::<S>() == typeid::of::<&mut serde_json::Serializer<&mut SegmentWriter>>();
    if segmented {
        PENDING.with(|pending| *pending.borrow_mut() = Some(json.clone()));
    }
    let result = json.serialize(serializer);
    if segmented {
        PENDING.with(|pending| pending.borrow_mut().take());
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json;

    fn segment_of(segments: &[Bytes], json: &RawValue) -> bool {
        segments.iter().any(|segment| {
            segment.as_ptr() == json.get().as_ptr() && segment.len() == json.get().len()
        })
    }

    #[test]
    fn clones_share_one_encoding_until_mutated() {
        let value = json!({ "index": { "name": "registry", "list": [1, 2] } });
        let json = value.shared_json();
        let clone = value.clone();
        assert!(Arc::ptr_eq(&json, &clone.shared_json()));

        let mut mutated = clone.clone();
        mutated["index"]["name"] = json!("renamed");
        assert!(mutated.cached_json().is_none());
        assert_eq!(
            serde_json::to_string(&mutated).unwrap(),
            r#"{"index":{"name":"renamed","list":[1,2]}}"#
        );
        assert!(Arc::ptr_eq(&json, &clone.shared_json()));
        assert_eq!(serde_json::to_string(&clone).unwrap(), json.get());
    }

    #[test]
    fn mutating_a_nested_object_clears_its_ancestors() {
        let mut value = json!({ "outer": { "inner": { "n": 1 } } });
        let inner = value["outer"]["inner"].shared_json();
        value.shared_json();
        if let Value::Object(outer) = &mut value {
            if let Some(Value::Object(inner)) = outer
                .get_mut("outer")
                .and_then(|outer| outer.as_object_mut())
                .and_then(|outer| outer.get_mut("inner"))
            {
                inner.insert("n".into(), json!(2));
            }
        }
        assert!(value.cached_json().is_none());
        assert!(value["outer"].cached_json().is_none());
        assert!(value["outer"]["inner"].cached_json().is_none());
        assert_eq!(inner.get(), r#"{"n":1}"#);
        assert_eq!(
            serde_json::to_string(&value).unwrap(),
            r#"{"outer":{"inner":{"n":2}}}"#
        );
    }

    #[test]
    fn envelopes_carry_the_shared_encoding_as_its_own_segment() {
        let payload = json!({ "big": { "nested": [1, 2, 3] } });
        let json = payload.shared_json();
        let first = to_json_segments(&json!({ "id": 1, "result": payload.clone() })).unwrap();
        let second = crate::to_value(&serde_json::json!({ "id": 2 })).unwrap();
        let mut second = second;
        if let Value::Object(map) = &mut second {
            map.insert("result".into(), payload.clone());
        }
        let second = to_json_segments(&second).unwrap();
        for (segments, id) in [(&first, 1), (&second, 2)] {
            assert!(segment_of(segments, &json));
            assert_eq!(
                segments.concat(),
                format!(r#"{{"id":{id},"result":{{"big":{{"nested":[1,2,3]}}}}}}"#).as_bytes()
            );
        }
        let copied = serde_json::to_vec(&json!({ "result": payload })).unwrap();
        assert_eq!(copied, br#"{"result":{"big":{"nested":[1,2,3]}}}"#);
    }

    #[test]
    fn other_serializers_see_the_value() {
        let value = json!({ "a": [1, { "b": true }] });
        value.shared_json();
        assert_eq!(
            serde_json::to_string_pretty(&value).unwrap(),
            serde_json::to_string_pretty(&serde_json::json!({ "a": [1, { "b": true }] })).unwrap()
        );
        assert_eq!(
            serde_json::to_value(&value).unwrap(),
            serde_json::json!({ "a": [1, { "b": true }] })
        );
        assert_eq!(crate::to_value(&value).unwrap(), value);
        let cbor = serde_cbor::to_vec(&value).unwrap();
        let decoded: serde_json::Value = serde_cbor::from_slice(&cbor).unwrap();
        assert_eq!(decoded, serde_json::json!({ "a": [1, { "b": true }] }));

        struct Spaced;
        impl serde_json::ser::Formatter for Spaced {
            fn begin_object_value<W: ?Sized + io::Write>(
                &mut self,
                writer: &mut W,
            ) -> io::Result<()> {
                writer.write_all(b": ")
            }
        }
        let mut custom = Vec::new();
        value
            .serialize(&mut serde_json::Serializer::with_formatter(
                &mut custom,
                Spaced,
            ))
            .unwrap();
        assert_eq!(custom, br#"{"a": [1,{"b": true}]}"#);
    }

    #[test]
    fn scalars_and_arrays_encode_without_a_cache() {
        for value in [json!("text"), json!([1, 2]), json!(null)] {
            let json = value.shared_json();
            assert_eq!(json.get(), serde_json::to_string(&value).unwrap());
            assert!(value.cached_json().is_none());
        }
    }
}
