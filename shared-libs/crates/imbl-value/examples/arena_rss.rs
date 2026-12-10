//! Measures RSS around a page-out request and validates note payloads on reread.
//!
//! `cargo run -p imbl-value --release --example arena_rss [--features arena] -- <dir> <megabytes>`
//!
//! The scratch directory belongs on a disposable, disk-backed, non-Btrfs filesystem.

#[cfg(target_os = "linux")]
use std::time::Instant;

#[cfg(target_os = "linux")]
use imbl_value::{ord_json, OrdValue};

#[cfg(target_os = "linux")]
const NOTE_BYTES: usize = 900;
#[cfg(target_os = "linux")]
const NOTE_BYTE: u8 = b'x';

#[cfg(target_os = "linux")]
fn status() -> String {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    status
        .lines()
        .filter(|l| {
            l.starts_with("RssAnon") || l.starts_with("RssFile") || l.starts_with("RssShmem")
        })
        .map(|l| l.split_whitespace().skip(1).collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join(" / ")
}

#[cfg(target_os = "linux")]
fn page_out_everything() {
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
    for line in maps.lines() {
        let range = line.split_whitespace().next().unwrap();
        let (start, end) = range.split_once('-').unwrap();
        let start = usize::from_str_radix(start, 16).unwrap();
        let end = usize::from_str_radix(end, 16).unwrap();
        unsafe { libc::madvise(start as *mut _, end - start, libc::MADV_PAGEOUT) };
    }
}

#[cfg(target_os = "linux")]
fn read_notes(db: &OrdValue) -> usize {
    db["packages"]
        .as_object()
        .unwrap()
        .values()
        .map(|value| {
            let notes = std::hint::black_box(value["notes"].as_str().unwrap());
            assert_eq!(notes.len(), NOTE_BYTES);
            assert!(notes.bytes().all(|byte| byte == NOTE_BYTE));
            notes.len()
        })
        .sum()
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("arena_rss requires Linux");
    std::process::exit(1);
}

#[cfg(target_os = "linux")]
fn main() {
    let mut args = std::env::args().skip(1);
    let dir = args.next().expect("scratch directory");
    let megabytes: usize = args.next().expect("megabytes").parse().unwrap();
    #[cfg(feature = "arena")]
    imbl_value::arena::init(std::path::Path::new(&dir)).unwrap();
    #[cfg(not(feature = "arena"))]
    let _ = dir;

    let mut db = ord_json!({ "packages": {} });
    let entries = megabytes * 1024;
    let started = Instant::now();
    for i in 0..entries {
        db["packages"].as_object_mut().unwrap().insert(
            format!("pkg-{i:08}").into(),
            ord_json!({
                "title": format!("Package {i}"),
                "notes": String::from_utf8(vec![NOTE_BYTE; NOTE_BYTES]).unwrap(),
                "versions": [i, i + 1, i + 2],
            }),
        );
    }
    println!("built {entries} entries in {:?}", started.elapsed());
    #[cfg(feature = "arena")]
    {
        let backed = imbl_value::arena::backing_len();
        assert_ne!(backed, 0, "no file-backed arena segments");
        println!("mapped {backed} file-backed arena bytes");
    }
    println!(
        "resident after build      (anon / file / shmem): {}",
        status()
    );
    page_out_everything();
    std::thread::sleep(std::time::Duration::from_secs(2));
    println!(
        "resident after page-out   (anon / file / shmem): {}",
        status()
    );
    let started = Instant::now();
    let total = read_notes(&db);
    println!("read back {total} note bytes in {:?}", started.elapsed());
    println!(
        "resident after read-back  (anon / file / shmem): {}",
        status()
    );
    let _: &OrdValue = &db;
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn reads_every_note_payload() {
        let db = ord_json!({ "packages": {
            "a": { "notes": "x".repeat(900) },
            "b": { "notes": "x".repeat(900) },
        } });
        assert_eq!(read_notes(&db), 1800);
    }

    #[test]
    fn rejects_corrupted_note_bytes() {
        for offset in [0, 450, 899] {
            let mut notes = "x".repeat(900);
            notes.replace_range(offset..offset + 1, "y");
            let db = ord_json!({ "packages": { "a": { "notes": notes } } });
            assert!(std::panic::catch_unwind(|| read_notes(&db)).is_err());
        }
    }

    #[test]
    fn rejects_truncated_note_payloads() {
        let db = ord_json!({ "packages": { "a": { "notes": "x".repeat(899) } } });
        assert!(std::panic::catch_unwind(|| read_notes(&db)).is_err());
    }
}
