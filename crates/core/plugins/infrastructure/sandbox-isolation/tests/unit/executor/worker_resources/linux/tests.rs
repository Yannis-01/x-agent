use super::*;

#[test]
fn skips_the_full_process_name_and_rejects_resident_bytes_for_zombies() {
    let fixture = b"32 (a ) \xff b) S 1 2 3 4 5 6 7 8 9 10 23 42 13 14 15 16 17 18 19 20 8 22";
    let live = parse_stat(fixture).unwrap();
    assert_eq!(live.ticks, Some(65));
    assert_eq!(live.resident_pages, Some(8));
    let zombie = fixture
        .iter()
        .map(|byte| if *byte == b'S' { b'Z' } else { *byte })
        .collect::<Vec<_>>();
    assert_eq!(parse_stat(&zombie).unwrap().resident_pages, None);
    assert!(parse_stat(b"32 (malformed) S 1").is_none());
}
