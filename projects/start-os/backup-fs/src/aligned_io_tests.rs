use super::*;

#[test]
fn range_reader_reuses_its_open_file_and_switches_to_other_segments() {
    let data = tempfile::tempdir().unwrap();
    let dir = Dir::open(data.path()).unwrap();
    let first = Path::new("first");
    let second = Path::new("second");
    std::fs::write(data.path().join(first), vec![0x31; 8192]).unwrap();
    std::fs::write(data.path().join(second), vec![0x42; 8192]).unwrap();
    let mut reader = RangeReader::default();
    let mut bytes = [0; 16];
    reader.read_exact(&dir, first, 0, &mut bytes).unwrap();
    assert_eq!(bytes, [0x31; 16]);
    std::fs::remove_file(data.path().join(first)).unwrap();
    reader.read_exact(&dir, first, 4096, &mut bytes).unwrap();
    assert_eq!(bytes, [0x31; 16]);
    reader.read_exact(&dir, second, 0, &mut bytes).unwrap();
    assert_eq!(bytes, [0x42; 16]);
}

#[test]
fn range_reader_serves_reverse_and_straddling_reads() {
    let data = tempfile::tempdir().unwrap();
    let dir = Dir::open(data.path()).unwrap();
    let path = Path::new("segment");
    let contents: Vec<u8> = (0..3 * WINDOW + 100).map(|i| (i % 251) as u8).collect();
    std::fs::write(data.path().join(path), &contents).unwrap();
    let mut reader = RangeReader::default();
    for (offset, len) in [
        (2 * WINDOW + 50, 40),
        (WINDOW - 10, 30),
        (10, 20),
        (WINDOW / 2, WINDOW + 7),
        (3 * WINDOW + 60, 40),
    ] {
        let mut bytes = vec![0; len];
        reader
            .read_exact(&dir, path, offset as u64, &mut bytes)
            .unwrap();
        assert_eq!(bytes, contents[offset..offset + len]);
    }
    let mut past = [0; 8];
    assert_eq!(
        reader
            .read_exact(&dir, path, contents.len() as u64 - 4, &mut past)
            .unwrap_err()
            .kind(),
        io::ErrorKind::UnexpectedEof
    );
}
