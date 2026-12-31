#![allow(dead_code)]

#[cfg(feature = "ts")]
mod common;

use rpc_toolkit::{Nullable, Patch};
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize, PartialEq, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
struct Update {
    #[serde(default, skip_serializing_if = "Patch::is_keep")]
    display_name: Patch<String>,
    port: Nullable<u16>,
}

#[derive(Debug, Deserialize, Serialize, visit_rs::VisitFields)]
struct Unmarked {
    name: Patch<String>,
}

#[derive(Debug, Deserialize, Serialize, visit_rs::VisitFields)]
struct Unskipped {
    #[serde(default)]
    name: Patch<String>,
}

#[test]
fn patch_distinguishes_omitted_null_and_value() {
    let decode = |json: &str| serde_json::from_str::<Update>(json).unwrap().display_name;
    assert_eq!(decode(r#"{"port":1}"#), Patch::Keep);
    assert_eq!(decode(r#"{"displayName":null,"port":1}"#), Patch::Clear);
    assert_eq!(
        decode(r#"{"displayName":"a","port":1}"#),
        Patch::Set("a".to_owned())
    );
    let via_value = |json: &str| {
        imbl_value::from_value::<Update>(serde_json::from_str(json).unwrap())
            .unwrap()
            .display_name
    };
    assert_eq!(via_value(r#"{"port":1}"#), Patch::Keep);
    assert_eq!(via_value(r#"{"displayName":null,"port":1}"#), Patch::Clear);
}

#[test]
fn patch_without_default_rejects_an_omitted_key() {
    let error = serde_json::from_str::<Unmarked>("{}").unwrap_err();
    assert!(error.to_string().contains("missing field"), "{}", error);
    assert!(imbl_value::from_value::<Unmarked>(imbl_value::json!({})).is_err());
}

#[test]
fn patch_round_trips_and_refuses_to_serialize_keep() {
    for json in [
        r#"{"port":null}"#,
        r#"{"displayName":null,"port":null}"#,
        r#"{"displayName":"a","port":2}"#,
    ] {
        let update: Update = serde_json::from_str(json).unwrap();
        assert_eq!(serde_json::to_string(&update).unwrap(), json);
    }
    let unskipped = Unskipped { name: Patch::Keep };
    assert!(serde_json::to_string(&unskipped).is_err());
}

#[test]
fn nullable_requires_its_key_and_accepts_null() {
    let error = serde_json::from_str::<Update>("{}").unwrap_err();
    assert!(error.to_string().contains("missing field"), "{}", error);
    assert_eq!(
        serde_json::from_str::<Update>(r#"{"port":null}"#)
            .unwrap()
            .port,
        Nullable(None)
    );
    assert_eq!(
        imbl_value::from_value::<Update>(imbl_value::json!({ "port": 4445 }))
            .unwrap()
            .port,
        Nullable(Some(4445))
    );
}

#[test]
fn patch_applies_to_stored_values() {
    assert_eq!(Patch::<u8>::Keep.apply(Some(1)), Some(1));
    assert_eq!(Patch::Set(2).apply(Some(1)), Some(2));
    assert_eq!(Patch::<u8>::Clear.apply(Some(1)), None);
}

#[cfg(feature = "ts")]
mod ts {
    use rpc_toolkit::ts::TSVisitor;

    use super::*;

    rpc_toolkit::reflect_ts!(Update);
    rpc_toolkit::reflect_ts!(Unmarked);
    rpc_toolkit::reflect_ts!(Unskipped);

    #[test]
    fn patch_is_optional_and_nullable_is_required() {
        let mut visitor = TSVisitor::new();
        rpc_toolkit::ts::visit_shape::<Update>(&mut visitor);
        assert_eq!(
            visitor.ts,
            "object({ \"displayName\": z.string().nullable().optional(), \"port\": z.int().nullable() })"
        );
    }

    #[test]
    fn patch_fields_require_default_and_keep_skipping() {
        for rejection in [
            common::rejection::<Unmarked>(),
            common::rejection::<Unskipped>(),
        ] {
            assert!(
                rejection.contains("Patch field name requires"),
                "{}",
                rejection
            );
        }
    }
}
