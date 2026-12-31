//! Wire types for update parameters whose omission and `null` carry meaning.
//!
//! [`Patch`] is a partial-update field: an omitted key keeps the stored value,
//! `null` clears it and a value replaces it. [`Nullable`] is a required field
//! that accepts `null`. Both deserialize through `deserialize_newtype_struct`, so
//! serde's missing-field handling reports an omitted key as an error instead of
//! reading it as `null`.

use std::fmt;
use std::marker::PhantomData;

use serde::de::{Deserialize, Deserializer, Visitor};
use serde::ser::{Error as _, Serialize, Serializer};

/// A partial-update field.
///
/// Fields must carry `#[serde(default, skip_serializing_if = "Patch::is_keep")]`.
/// Without `default`, an omitted key is a "missing field" error; serializing
/// `Keep` is an error rather than a `null`. TypeScript generation rejects a field
/// missing either attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Patch<T> {
    Keep,
    Set(T),
    Clear,
}

impl<T> Default for Patch<T> {
    fn default() -> Self {
        Patch::Keep
    }
}

impl<T> Patch<T> {
    pub fn is_keep(&self) -> bool {
        matches!(self, Patch::Keep)
    }

    /// The stored value after this update.
    pub fn apply(self, current: Option<T>) -> Option<T> {
        match self {
            Patch::Keep => current,
            Patch::Set(value) => Some(value),
            Patch::Clear => None,
        }
    }

    /// `None` to keep; otherwise the replacement, `None` for a clear.
    pub fn into_update(self) -> Option<Option<T>> {
        match self {
            Patch::Keep => None,
            Patch::Set(value) => Some(Some(value)),
            Patch::Clear => Some(None),
        }
    }

    pub fn as_ref(&self) -> Patch<&T> {
        match self {
            Patch::Keep => Patch::Keep,
            Patch::Set(value) => Patch::Set(value),
            Patch::Clear => Patch::Clear,
        }
    }

    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Patch<U> {
        match self {
            Patch::Keep => Patch::Keep,
            Patch::Set(value) => Patch::Set(f(value)),
            Patch::Clear => Patch::Clear,
        }
    }
}

impl<T> From<Option<Option<T>>> for Patch<T> {
    fn from(update: Option<Option<T>>) -> Self {
        match update {
            None => Patch::Keep,
            Some(Some(value)) => Patch::Set(value),
            Some(None) => Patch::Clear,
        }
    }
}

impl<T: Serialize> Serialize for Patch<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Patch::Keep => Err(S::Error::custom(
                "Patch::Keep must be skipped with `skip_serializing_if = \"Patch::is_keep\"`",
            )),
            Patch::Set(value) => serializer.serialize_some(value),
            Patch::Clear => serializer.serialize_none(),
        }
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Patch<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct PatchVisitor<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for PatchVisitor<T> {
            type Value = Patch<T>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a value or null")
            }
            fn visit_newtype_struct<D: Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> Result<Self::Value, D::Error> {
                Ok(match Option::<T>::deserialize(deserializer)? {
                    Some(value) => Patch::Set(value),
                    None => Patch::Clear,
                })
            }
        }
        deserializer.deserialize_newtype_struct("Patch", PatchVisitor(PhantomData))
    }
}

/// A required field that accepts `null`.
///
/// An omitted key is a "missing field" error, with no field attributes needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Nullable<T>(pub Option<T>);

impl<T> Default for Nullable<T> {
    fn default() -> Self {
        Nullable(None)
    }
}

impl<T> Nullable<T> {
    pub fn into_inner(self) -> Option<T> {
        self.0
    }
}

impl<T> From<Option<T>> for Nullable<T> {
    fn from(value: Option<T>) -> Self {
        Nullable(value)
    }
}

impl<T> From<Nullable<T>> for Option<T> {
    fn from(value: Nullable<T>) -> Self {
        value.0
    }
}

impl<T> std::ops::Deref for Nullable<T> {
    type Target = Option<T>;
    fn deref(&self) -> &Option<T> {
        &self.0
    }
}

impl<T> std::ops::DerefMut for Nullable<T> {
    fn deref_mut(&mut self) -> &mut Option<T> {
        &mut self.0
    }
}

impl<T: Serialize> Serialize for Nullable<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Nullable<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct NullableVisitor<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for NullableVisitor<T> {
            type Value = Nullable<T>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a value or null")
            }
            fn visit_newtype_struct<D: Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> Result<Self::Value, D::Error> {
                Ok(Nullable(Option::<T>::deserialize(deserializer)?))
            }
        }
        deserializer.deserialize_newtype_struct("Nullable", NullableVisitor(PhantomData))
    }
}

#[cfg(feature = "ts")]
mod ts {
    use super::{Nullable, Patch};
    use crate::ts::{TSVisitor, TS};

    impl<T: TS> TS for Patch<T> {
        const IS_PATCH: bool = true;
        fn visit_ts(visitor: &mut TSVisitor) {
            let inner = visitor.capture(|visitor| visitor.append_type::<T>());
            visitor.push(inner.nullable());
        }
    }

    impl<T: TS> TS for Nullable<T> {
        fn visit_ts(visitor: &mut TSVisitor) {
            let inner = visitor.capture(|visitor| visitor.append_type::<T>());
            visitor.push(inner.nullable());
        }
    }
}
