use std::cell::RefCell;
use std::fs::File;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;

use imbl::shared_ptr::SharedPointer;
use imbl::{GenericOrdMap, GenericVector};

use super::{ArenaK, ArenaStr, Segments, SEGMENT_SIZE};

#[test]
fn file_backing_requires_the_ext_filesystem_type() {
    assert!(super::check_backing_type(libc::EXT4_SUPER_MAGIC as libc::c_long).is_ok());
    for fs_type in [
        libc::BTRFS_SUPER_MAGIC,
        libc::OVERLAYFS_SUPER_MAGIC,
        libc::TMPFS_MAGIC,
        0,
    ] {
        let error = super::check_backing_type(fs_type as libc::c_long).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::Unsupported);
    }
}

#[test]
fn tmpfs_scratch_is_rejected_before_backing_is_published() {
    let dir = tempfile::tempdir_in("/dev/shm").unwrap();
    assert_eq!(
        super::open_backing(dir.path()).unwrap_err().kind(),
        std::io::ErrorKind::Unsupported
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn empty_directory_does_not_select_the_working_directory() {
    assert_eq!(
        super::open_backing(std::path::Path::new(""))
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::InvalidInput
    );
}

#[test]
fn filesystem_inspection_failure_rejects_backing() {
    assert_eq!(
        super::check_backing_file(-1).unwrap_err().raw_os_error(),
        Some(libc::EBADF)
    );
}

#[test]
fn falls_back_when_storage_cannot_be_reserved() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let mut source = Segments::File {
        file: File::open(file.path()).unwrap(),
        len: 0,
    };
    let base = source.map(SEGMENT_SIZE).unwrap();
    assert_eq!(source.backing_len(), 0);
    unsafe {
        base.as_ptr().write(7);
        base.as_ptr().add(SEGMENT_SIZE - 1).write(11);
        assert_eq!(base.as_ptr().read(), 7);
        assert_eq!(base.as_ptr().add(SEGMENT_SIZE - 1).read(), 11);
        assert_eq!(libc::munmap(base.as_ptr().cast(), SEGMENT_SIZE), 0);
    }
}

#[test]
fn file_segments_reserve_their_space_before_use() {
    use std::os::unix::fs::MetadataExt;

    let file = tempfile::tempfile().unwrap();
    let mut len = 0;
    let base = super::map_file(&file, &mut len, SEGMENT_SIZE).unwrap();
    let metadata = file.metadata().unwrap();
    assert_eq!(len, SEGMENT_SIZE);
    assert_eq!(metadata.len(), SEGMENT_SIZE as u64);
    assert!(metadata.blocks() * 512 >= SEGMENT_SIZE as u64);
    assert_eq!(
        unsafe { libc::munmap(base.as_ptr().cast(), SEGMENT_SIZE) },
        0
    );
}

#[test]
fn cannot_initialize_file_backing_after_anonymous_use() {
    let _value = ArenaStr::from("anonymous");
    let dir = tempfile::tempdir().unwrap();
    assert!(super::init(dir.path()).is_err());
    assert_eq!(super::backing_len(), 0);
}

#[test]
fn copy_on_write_keeps_the_replacement_if_the_previous_drop_panics() {
    type Pointer = SharedPointer<Node, ArenaK>;
    struct Node {
        snapshot: Rc<RefCell<Option<Pointer>>>,
        panic_on_drop: bool,
    }
    impl Clone for Node {
        fn clone(&self) -> Self {
            drop(self.snapshot.borrow_mut().take());
            Self {
                snapshot: self.snapshot.clone(),
                panic_on_drop: false,
            }
        }
    }
    impl Drop for Node {
        fn drop(&mut self) {
            assert!(!self.panic_on_drop);
        }
    }

    let snapshot = Rc::new(RefCell::new(None));
    let mut node = Pointer::new(Node {
        snapshot: snapshot.clone(),
        panic_on_drop: true,
    });
    *snapshot.borrow_mut() = Some(node.clone());
    let result = catch_unwind(AssertUnwindSafe(|| {
        let _ = Pointer::make_mut(&mut node);
    }));
    assert!(result.is_err());
    assert_eq!(Pointer::strong_count(&node), 1);
    assert!(!node.panic_on_drop);
    assert!(Pointer::get_mut(&mut node).is_some());
    drop(node);
}

#[test]
fn shared_nodes_preserve_alignment_and_drop_once() {
    #[derive(Clone)]
    #[repr(align(4096))]
    struct Node(Rc<std::cell::Cell<usize>>);

    impl Drop for Node {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    type Pointer = SharedPointer<Node, ArenaK>;
    let drops = Rc::new(std::cell::Cell::new(0));
    let mut node = Pointer::from(Box::new(Node(drops.clone())));
    assert_eq!(Pointer::as_ptr(&node).addr() % 4096, 0);
    let snapshot = node.clone();
    assert!(Pointer::get_mut(&mut node).is_none());
    let mut node = Pointer::try_unwrap(node).err().unwrap();
    Pointer::make_mut(&mut node);
    assert!(!Pointer::ptr_eq(&node, &snapshot));
    drop(snapshot);
    assert_eq!(drops.get(), 1);
    let value = Pointer::try_unwrap(node).ok().unwrap();
    assert_eq!(drops.get(), 1);
    drop(value);
    assert_eq!(drops.get(), 2);
}

#[test]
fn strings_round_trip_and_share_one_allocation() {
    let a = ArenaStr::from("hello, arena");
    let b = a.clone();
    assert!(ArenaStr::ptr_eq(&a, &b));
    assert_eq!(&*b, "hello, arena");
    assert_eq!(ArenaStr::from(""), ArenaStr::from(String::new()));
    let long = "x".repeat(1 << 20);
    assert_eq!(ArenaStr::from(long.as_str()).len(), long.len());
}

#[test]
fn shared_nodes_copy_on_write() {
    let mut map: GenericOrdMap<u32, ArenaStr, ArenaK> = GenericOrdMap::new();
    for i in 0..10_000 {
        map.insert(i, ArenaStr::from(i.to_string()));
    }
    let snapshot = map.clone();
    for (_, v) in map.iter_mut() {
        *v = ArenaStr::from(format!("{v}!"));
    }
    assert_eq!(&*snapshot[&42], "42");
    assert_eq!(&*map[&42], "42!");
    drop(snapshot);
    let vector: GenericVector<u64, ArenaK> = (0..100_000).collect();
    let mut copy = vector.clone();
    copy.set(5, 7);
    assert_eq!((vector[5], copy[5]), (5, 7));
}

#[test]
fn concurrent_writers_agree_on_their_own_values() {
    let threads: Vec<_> = (0..8u32)
        .map(|t| {
            std::thread::spawn(move || {
                let mut map: GenericOrdMap<u32, ArenaStr, ArenaK> = GenericOrdMap::new();
                for round in 0..50 {
                    for i in 0..1_000 {
                        map.insert(i, ArenaStr::from(format!("{t}-{round}-{i}")));
                    }
                    let kept = map.clone();
                    for i in (0..1_000).step_by(3) {
                        map.remove(&i);
                    }
                    assert_eq!(&*kept[&999], format!("{t}-{round}-999"));
                }
                map.len()
            })
        })
        .collect();
    for t in threads {
        assert_eq!(t.join().unwrap(), 666);
    }
}
