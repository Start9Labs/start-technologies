use std::borrow::Borrow;
use std::str::FromStr;

use clap::builder::ValueParserFactory;
use imbl_value::InternedString;
use serde::{Deserialize, Serialize};

use crate::util::FromStrParser;
use crate::{Id, InvalidId};

/// Names a binding within its host.
/// A port range answers to its internal start port, and no enabled binding may take that name.
#[derive(
    Clone,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    visit_rs::VisitFields,
)]
#[serde(try_from = "PortOrId")]
#[visit(
    opaque,
    input_wire = "PortOrId",
    output_wire = "String",
    type_attributes(visit::input_wire, visit::output_wire)
)]
pub struct BindingId(Id);

rpc_toolkit::reflect_ts!(BindingId);

/// A binding ID as earlier SDKs spell it: a number where it is a port.
#[derive(Clone, Debug, Deserialize, Serialize, visit_rs::VisitVariants)]
#[serde(untagged)]
pub enum PortOrId {
    Port(u16),
    Id(String),
}

rpc_toolkit::reflect_ts!(PortOrId);

impl TryFrom<PortOrId> for BindingId {
    type Error = InvalidId;
    fn try_from(value: PortOrId) -> Result<Self, Self::Error> {
        match value {
            PortOrId::Port(port) => Ok(port.into()),
            PortOrId::Id(id) => id.parse(),
        }
    }
}
impl From<&BindingId> for PortOrId {
    fn from(id: &BindingId) -> Self {
        id.as_port()
            .map_or_else(|| Self::Id(id.to_string()), Self::Port)
    }
}
impl From<u16> for BindingId {
    fn from(port: u16) -> Self {
        Self(Id::try_from(InternedString::from_display(&port)).expect("digits are a valid id"))
    }
}
impl FromStr for BindingId {
    type Err = InvalidId;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self(Id::try_from(s)?))
    }
}
impl ValueParserFactory for BindingId {
    type Parser = FromStrParser<Self>;
    fn value_parser() -> Self::Parser {
        FromStrParser::new()
    }
}
impl std::fmt::Display for BindingId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}
impl AsRef<str> for BindingId {
    fn as_ref(&self) -> &str {
        self.0.as_ref()
    }
}
impl Borrow<str> for BindingId {
    fn borrow(&self) -> &str {
        self.0.as_ref()
    }
}
impl BindingId {
    /// The port this ID spells. None for a spelling `From<u16>` never produces.
    pub fn as_port(&self) -> Option<u16> {
        self.0
            .parse()
            .ok()
            .filter(|port: &u16| port.to_string() == *self.0)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use imbl_value::{from_value, json, to_value};

    use super::*;

    #[test]
    fn a_port_and_its_spelling_name_the_same_binding() {
        for wire in [json!(8333), json!("8333")] {
            let id: BindingId = from_value(wire).unwrap();
            assert_eq!(id, BindingId::from(8333));
            assert_eq!(to_value(&id).unwrap(), json!("8333"));
        }
        assert_eq!(
            from_value::<BindingId>(json!("peer")).unwrap(),
            "peer".parse().unwrap()
        );
        for invalid in [
            json!(65536),
            json!(-1),
            json!("a:b"),
            json!(""),
            json!(null),
        ] {
            assert!(
                from_value::<BindingId>(invalid.clone()).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn ids_round_trip_as_map_keys() {
        let map = BTreeMap::from([(BindingId::from(80), 1), ("peer".parse().unwrap(), 2)]);
        let wire = to_value(&map).unwrap();
        assert_eq!(wire, json!({ "80": 1, "peer": 2 }));
        assert_eq!(from_value::<BTreeMap<BindingId, i32>>(wire).unwrap(), map);
    }

    #[test]
    fn only_canonical_spellings_are_ports() {
        assert_eq!(BindingId::from(8333).as_port(), Some(8333));
        for id in ["08333", "65536", "peer"] {
            assert_eq!(id.parse::<BindingId>().unwrap().as_port(), None);
        }
    }
}
