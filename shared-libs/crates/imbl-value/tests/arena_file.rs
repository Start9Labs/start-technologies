#![cfg(all(feature = "arena", target_os = "linux"))]

use imbl_value::{ord_json, OrdValue};

#[test]
#[ignore = "requires disposable ext4 scratch storage in TMPDIR"]
fn file_backed_values_survive_writes_snapshots_and_drops() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing");
    assert!(imbl_value::arena::init(&missing).is_err());
    imbl_value::arena::init(dir.path()).unwrap();
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

    let mut value = ord_json!({ "series": [], "name": "arena" });
    let backed = imbl_value::arena::backing_len();
    assert!(backed > 0);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| imbl_value::arena::init(&missing).unwrap());
        }
    });
    assert_eq!(imbl_value::arena::backing_len(), backed);
    let mut snapshots = Vec::new();
    for i in 0..5_000 {
        value["series"]
            .as_array_mut()
            .unwrap()
            .push_front(ord_json!({ "t": i, "label": format!("sample {i}") }));
        if i % 1_000 == 0 {
            snapshots.push(value.clone());
        }
    }
    assert_eq!(value["series"].as_array().unwrap().len(), 5_000);
    assert_eq!(value["series"][0]["label"], OrdValue::from("sample 4999"));
    assert_eq!(snapshots[1]["series"].as_array().unwrap().len(), 1_001);
    drop(snapshots);
    let json = serde_json::to_string(&value).unwrap();
    let back: OrdValue = serde_json::from_str(&json).unwrap();
    assert_eq!(back, value);
}
