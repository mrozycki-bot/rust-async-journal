//! Seeks on fixtures (PLAN.md 5.4): `Head`, `Realtime`, `Monotonic` (the matrix of check V20,
//! DESIGN.md 6.18), `Cursor`, `Tail`, two seeks in a row, and filters before or after the
//! seek (DESIGN.md 6.2); then the cases that use `follow()`, where a file is moved into the
//! folder after the stream has started (A2).

#[macro_use]
mod common;

use async_journal::{field_name, Error, FieldName, Filter, Journal, SeekTo};
use common::{
    boot_id, is_pending, later_standard, message_of, messages, move_into, msgs, standard_dir,
    standard_where, take, two_boot_fixture, with_timeout, BOOT_A, BOOT_A_FIRST_USEC, BOOT_B,
    BOOT_B_FIRST_USEC, FIRST_USEC, STANDARD_BOOT,
};
use futures::StreamExt;
use std::time::Duration;

const ALL_TWO_BOOTS: [&str; 10] = [
    "A-0", "A-1", "A-2", "A-3", "A-4", "B-0", "B-1", "B-2", "B-3", "B-4",
];

fn mono(boot: &str, seconds: f64) -> SeekTo {
    SeekTo::Monotonic {
        boot_id: boot_id(boot),
        // Exact: the values used are multiples of a half second.
        usec: (seconds * 1_000_000.0) as u64,
    }
}

/// Reads the folder with the filters and the seek, in the order `filter_first` says.
async fn read(
    dir: &tempfile::TempDir,
    filters: &[Filter],
    seek: SeekTo,
    filter_first: bool,
) -> Vec<String> {
    let mut journal = Journal::open_directory(dir.path()).unwrap();
    if filter_first {
        for filter in filters {
            journal.add_filter(filter.clone()).unwrap();
        }
    }
    journal.seek(seek).unwrap();
    if !filter_first {
        for filter in filters {
            journal.add_filter(filter.clone()).unwrap();
        }
    }
    messages(journal).await
}

/// `read` in both orders; fails if the two differ (DESIGN.md 6.2).
async fn read_both_ways(dir: &tempfile::TempDir, filters: &[Filter], seek: SeekTo) -> Vec<String> {
    let first = read(dir, filters, seek.clone(), true).await;
    let second = read(dir, filters, seek.clone(), false).await;
    assert_eq!(first, second, "filter before or after {seek:?}");
    first
}

fn message(value: &str) -> Filter {
    Filter::new().field(FieldName::MESSAGE, value)
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn a_fresh_journal_starts_at_the_head_and_seek_head_does_too() {
    let dir = standard_dir("h", 10, FIRST_USEC);
    let all = standard_where("h", 10, |_| true);
    assert_eq!(
        messages(Journal::open_directory(dir.path()).unwrap()).await,
        all
    );
    assert_eq!(read_both_ways(&dir, &[], SeekTo::Head).await, all);
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn realtime_seeks_start_at_the_first_entry_at_or_after_the_time() {
    // DESIGN.md 6.12, on the fixture of check V17.
    let dir = tempfile::tempdir().unwrap();
    two_boot_fixture(dir.path());
    let a = |i: u64| BOOT_A_FIRST_USEC + i * 1_000_000;
    let b = |i: u64| BOOT_B_FIRST_USEC + i * 1_000_000;
    let cases: Vec<(&str, u64, Vec<&str>)> = vec![
        ("exact A-2", a(2), ALL_TWO_BOOTS[2..].to_vec()),
        (
            "between A-2 and A-3",
            a(2) + 500_000,
            ALL_TWO_BOOTS[3..].to_vec(),
        ),
        ("before the first", a(0) - 1_000_000, ALL_TWO_BOOTS.to_vec()),
        ("exact first", a(0), ALL_TWO_BOOTS.to_vec()),
        (
            "between A-4 and B-0",
            a(4) + 500_000,
            ALL_TWO_BOOTS[5..].to_vec(),
        ),
        ("exact B-3", b(3), ALL_TWO_BOOTS[8..].to_vec()),
        ("exact last", b(4), vec!["B-4"]),
        ("just after the last", b(4) + 1, vec![]),
        ("far after the last", b(4) + 1_000_000_000, vec![]),
    ];
    for (what, usec, expected) in cases {
        assert_eq!(
            read_both_ways(&dir, &[], SeekTo::Realtime(usec)).await,
            msgs(&expected),
            "{what}"
        );
    }
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn monotonic_seeks_resolve_to_an_exact_entry_on_every_version() {
    // Check V20, DESIGN.md 6.18; the same on 245, 255 and the newest version.
    let dir = tempfile::tempdir().unwrap();
    two_boot_fixture(dir.path());
    let cases: Vec<(&str, SeekTo, Vec<&str>)> = vec![
        ("A, 3.5 s", mono(BOOT_A, 3.5), ALL_TWO_BOOTS[3..].to_vec()),
        ("A, 0 s", mono(BOOT_A, 0.0), ALL_TWO_BOOTS.to_vec()),
        (
            "A, exactly 3 s",
            mono(BOOT_A, 3.0),
            ALL_TWO_BOOTS[2..].to_vec(),
        ),
        ("B, 0 s", mono(BOOT_B, 0.0), ALL_TWO_BOOTS[5..].to_vec()),
        ("B, 2 s", mono(BOOT_B, 2.0), ALL_TWO_BOOTS[6..].to_vec()),
        (
            "A, 9 s (past A's last)",
            mono(BOOT_A, 9.0),
            ALL_TWO_BOOTS[5..].to_vec(),
        ),
        (
            "A, exactly its last entry (5 s)",
            mono(BOOT_A, 5.0),
            ALL_TWO_BOOTS[4..].to_vec(),
        ),
        ("B, 9 s (past B's last)", mono(BOOT_B, 9.0), vec![]),
        (
            "a boot with no entries",
            mono("cccccccccccccccccccccccccccccccc", 1.0),
            vec![],
        ),
    ];
    for (what, seek, expected) in cases {
        assert_eq!(
            read_both_ways(&dir, &[], seek).await,
            msgs(&expected),
            "{what}"
        );
    }
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn monotonic_seeks_with_a_filter_of_the_caller_lose_no_entry() {
    // The three filter rows of DESIGN.md 6.18, in both orders of filter and seek. The last
    // two are the case where skipping the boot's last entry unconditionally loses B-1.
    let dir = tempfile::tempdir().unwrap();
    two_boot_fixture(dir.path());
    let a4_or_b1 = Filter::new()
        .field(FieldName::MESSAGE, "A-4")
        .field(FieldName::MESSAGE, "B-1");
    assert_eq!(
        read_both_ways(&dir, std::slice::from_ref(&a4_or_b1), mono(BOOT_A, 3.5)).await,
        msgs(&["A-4", "B-1"])
    );
    assert_eq!(
        read_both_ways(&dir, &[message("B-1")], mono(BOOT_A, 9.0)).await,
        msgs(&["B-1"])
    );
    assert_eq!(
        read_both_ways(&dir, &[a4_or_b1], mono(BOOT_A, 9.0)).await,
        msgs(&["B-1"])
    );
    // Further cases of the same kind.
    assert_eq!(
        read_both_ways(&dir, &[message("A-4")], mono(BOOT_A, 9.0)).await,
        Vec::<String>::new()
    );
    assert_eq!(
        read_both_ways(&dir, &[message("B-0")], mono(BOOT_B, 0.0)).await,
        msgs(&["B-0"])
    );
    assert_eq!(
        read_both_ways(&dir, &[message("B-4")], mono(BOOT_B, 9.0)).await,
        Vec::<String>::new()
    );
    assert_eq!(
        read_both_ways(
            &dir,
            &[message("A-0")],
            mono("cccccccccccccccccccccccccccccccc", 1.0)
        )
        .await,
        Vec::<String>::new()
    );
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn a_boot_filter_limits_a_monotonic_seek_to_one_boot() {
    let dir = tempfile::tempdir().unwrap();
    two_boot_fixture(dir.path());
    let only = |boot: &str| Filter::new().field(field_name!("_BOOT_ID"), boot);
    assert_eq!(
        read_both_ways(&dir, &[only(BOOT_A)], mono(BOOT_A, 3.5)).await,
        msgs(&["A-3", "A-4"])
    );
    assert_eq!(
        read_both_ways(&dir, &[only(BOOT_B)], mono(BOOT_A, 3.5)).await,
        msgs(&["B-0", "B-1", "B-2", "B-3", "B-4"])
    );
    assert_eq!(
        read_both_ways(&dir, &[only(BOOT_A)], mono(BOOT_A, 9.0)).await,
        Vec::<String>::new()
    );
    assert_eq!(
        read_both_ways(&dir, &[only(BOOT_B)], mono(BOOT_B, 2.0)).await,
        msgs(&["B-1", "B-2", "B-3", "B-4"])
    );
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn a_boot_without_entries_starts_like_tail_and_gives_nothing_to_entries() {
    // With `follow()` this also returns entries that arrive later (tested below).
    let dir = standard_dir("m", 5, FIRST_USEC);
    assert_eq!(
        read_both_ways(&dir, &[], mono(BOOT_A, 1.0)).await,
        Vec::<String>::new()
    );
    // An empty folder has no boots at all.
    let empty = tempfile::tempdir().unwrap();
    assert_eq!(
        read_both_ways(&empty, &[], mono(BOOT_A, 1.0)).await,
        Vec::<String>::new()
    );
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn a_monotonic_seek_in_a_single_boot_fixture_uses_the_monotonic_times() {
    // Entry i has monotonic time (1 + i) s.
    let dir = standard_dir("s", 10, FIRST_USEC);
    for (seconds, first) in [
        (0.0, 0_u64),
        (1.0, 0),
        (3.5, 3),
        (10.0, 9),
        (10.5, 10),
        (99.0, 10),
    ] {
        assert_eq!(
            read_both_ways(&dir, &[], mono(STANDARD_BOOT, seconds)).await,
            standard_where("s", 10, |i| i >= first),
            "{seconds} s"
        );
    }
}

async fn all_cursors(dir: &tempfile::TempDir) -> Vec<String> {
    let journal = Journal::open_directory(dir.path()).unwrap();
    let stream = journal.entries(|entry| entry.cursor());
    with_timeout(stream.map(|c| c.unwrap()).collect::<Vec<_>>()).await
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn a_cursor_seek_starts_at_that_entry() {
    let dir = standard_dir("c", 10, FIRST_USEC);
    let cursors = all_cursors(&dir).await;
    for i in [0_usize, 1, 5, 9] {
        assert_eq!(
            read_both_ways(&dir, &[], SeekTo::Cursor(cursors[i].clone())).await,
            standard_where("c", 10, |n| n >= i as u64),
            "cursor of entry {i}"
        );
    }
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn a_malformed_cursor_is_an_error_and_the_position_stays_where_it_was() {
    // DESIGN.md 6.12: `-EINVAL`, and libsystemd stays at the head.
    let dir = standard_dir("m", 10, FIRST_USEC);
    for cursor in ["garbage", "", "s=;i=;b=;m=;t=;x="] {
        let mut journal = Journal::open_directory(dir.path()).unwrap();
        let error = journal.seek(SeekTo::Cursor(cursor.to_owned())).unwrap_err();
        assert_eq!(
            error,
            Error::Sys {
                call: "sd_journal_seek_cursor",
                errno: libc::EINVAL
            },
            "cursor {cursor:?}"
        );
        assert_eq!(
            messages(journal).await,
            standard_where("m", 10, |_| true),
            "after the failed seek to {cursor:?}"
        );
    }
    // A cursor with a NUL byte never reaches libsystemd.
    let mut journal = Journal::open_directory(dir.path()).unwrap();
    let error = journal
        .seek(SeekTo::Cursor("s=a\0b".to_owned()))
        .unwrap_err();
    assert!(
        matches!(error, Error::InvalidArgument { what: "cursor", .. }),
        "{error:?}"
    );
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn a_cursor_from_another_journal_starts_at_the_position_in_time_it_names() {
    // DESIGN.md 6.12: b's entries are half a second after a's.
    let a = standard_dir("a", 10, FIRST_USEC);
    let b = common::standard_dir_half_a_second_later("b", 10);
    let cursors = all_cursors(&b).await;
    let cursor = cursors[3].clone();
    assert_eq!(
        read_both_ways(&a, &[], SeekTo::Cursor(cursor)).await,
        standard_where("a", 10, |i| i >= 4)
    );
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn tail_gives_nothing_to_entries_whatever_the_filters_and_their_order() {
    let dir = standard_dir("t", 10, FIRST_USEC);
    let nothing = Vec::<String>::new();
    assert_eq!(read_both_ways(&dir, &[], SeekTo::Tail).await, nothing);
    assert_eq!(
        read_both_ways(&dir, &[Filter::new().unit("b.service")], SeekTo::Tail).await,
        nothing
    );
    assert_eq!(
        read_both_ways(&dir, &[Filter::new().unit("none.service")], SeekTo::Tail).await,
        nothing
    );
    let empty = tempfile::tempdir().unwrap();
    assert_eq!(read_both_ways(&empty, &[], SeekTo::Tail).await, nothing);
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn calling_seek_twice_the_last_call_wins() {
    let dir = standard_dir("w", 10, FIRST_USEC);
    let from = |i: u64| standard_where("w", 10, move |n| n >= i);
    let at = |i: u64| SeekTo::Realtime(FIRST_USEC + i * 1_000_000);
    let cases: Vec<(&str, Vec<SeekTo>, Vec<String>)> = vec![
        ("tail then head", vec![SeekTo::Tail, SeekTo::Head], from(0)),
        ("head then tail", vec![SeekTo::Head, SeekTo::Tail], vec![]),
        ("realtime then realtime", vec![at(2), at(6)], from(6)),
        ("tail then realtime", vec![SeekTo::Tail, at(4)], from(4)),
        ("realtime then tail", vec![at(4), SeekTo::Tail], vec![]),
        (
            "monotonic then head",
            vec![mono(STANDARD_BOOT, 5.5), SeekTo::Head],
            from(0),
        ),
        (
            "head then monotonic",
            vec![SeekTo::Head, mono(STANDARD_BOOT, 5.5)],
            from(5),
        ),
        (
            "monotonic then realtime",
            vec![mono(STANDARD_BOOT, 5.5), at(2)],
            from(2),
        ),
        (
            "tail then monotonic",
            vec![SeekTo::Tail, mono(STANDARD_BOOT, 5.5)],
            from(5),
        ),
        (
            "monotonic then tail",
            vec![mono(STANDARD_BOOT, 5.5), SeekTo::Tail],
            vec![],
        ),
        ("three seeks", vec![at(8), SeekTo::Tail, at(1)], from(1)),
    ];
    for (what, seeks, expected) in cases {
        let mut journal = Journal::open_directory(dir.path()).unwrap();
        for seek in seeks {
            journal.seek(seek).unwrap();
        }
        assert_eq!(messages(journal).await, expected, "{what}");
    }
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn a_seek_that_fails_keeps_the_earlier_one() {
    let dir = tempfile::tempdir().unwrap();
    two_boot_fixture(dir.path());
    let bad = || SeekTo::Cursor("garbage".to_owned());
    let cases: Vec<(&str, SeekTo, Vec<&str>)> = vec![
        (
            "realtime",
            SeekTo::Realtime(BOOT_B_FIRST_USEC),
            ALL_TWO_BOOTS[5..].to_vec(),
        ),
        ("tail", SeekTo::Tail, vec![]),
        ("monotonic", mono(BOOT_A, 3.5), ALL_TWO_BOOTS[3..].to_vec()),
    ];
    for (what, seek, expected) in cases {
        let mut journal = Journal::open_directory(dir.path()).unwrap();
        journal.seek(seek).unwrap();
        assert!(journal.seek(bad()).is_err());
        assert_eq!(messages(journal).await, msgs(&expected), "after {what}");
    }
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn filters_before_or_after_the_seek_give_the_same_result_for_every_seek_kind() {
    // DESIGN.md 6.2: the filter is `_SYSTEMD_UNIT=b.service`, the odd entries.
    let dir = standard_dir("o", 10, FIRST_USEC);
    let cursor = all_cursors(&dir).await[2].clone();
    let odd_from = |first: u64| standard_where("o", 10, move |i| i % 2 == 1 && i >= first);
    let cases: Vec<(&str, SeekTo, Vec<String>)> = vec![
        ("head", SeekTo::Head, odd_from(0)),
        ("tail", SeekTo::Tail, vec![]),
        (
            "realtime",
            SeekTo::Realtime(FIRST_USEC + 2_500_000),
            odd_from(3),
        ),
        ("monotonic", mono(STANDARD_BOOT, 3.5), odd_from(3)),
        ("cursor", SeekTo::Cursor(cursor), odd_from(2)),
    ];
    for (what, seek, expected) in cases {
        assert_eq!(
            read_both_ways(&dir, &[Filter::new().unit("b.service")], seek).await,
            expected,
            "{what}"
        );
    }
}

// ---------------------------------------------------------------------------------------
// With `follow()`: entries that arrive after the stream started (A2, DESIGN.md 6.5).

/// Follows `dir` with the filters and the seek (in the order `filter_first` says), checks
/// that nothing is returned from what is already there, moves in a file with the entries
/// `new-0` to `new-3`, and returns the next `count` messages, after checking that no more
/// arrive.
async fn follow_then_move_in(
    dir: &tempfile::TempDir,
    filters: &[Filter],
    seek: SeekTo,
    filter_first: bool,
    count: usize,
) -> Vec<String> {
    let mut journal = Journal::open_directory(dir.path()).unwrap();
    if filter_first {
        for filter in filters {
            journal.add_filter(filter.clone()).unwrap();
        }
    }
    journal.seek(seek).unwrap();
    if !filter_first {
        for filter in filters {
            journal.add_filter(filter.clone()).unwrap();
        }
    }
    let mut stream = journal.follow(message_of);
    // This first poll finishes the seek, and then waits: the entries that are already
    // there are not returned.
    assert!(
        is_pending(&mut stream, Duration::from_millis(200)).await,
        "the stream returned an entry that was there before it started"
    );
    move_into(&later_standard("new", 4), dir.path(), "late.journal");
    let messages = take(&mut stream, count).await;
    assert!(
        is_pending(&mut stream, Duration::from_millis(200)).await,
        "the stream returned more than the expected entries after {messages:?}"
    );
    assert!(!futures::stream::FusedStream::is_terminated(&stream));
    messages
}

/// `follow_then_move_in` in both orders of filter and seek (DESIGN.md 6.2); fails if the
/// two differ.
async fn follow_both_ways(
    make_dir: impl Fn() -> tempfile::TempDir,
    filters: &[Filter],
    seek: SeekTo,
    count: usize,
) -> Vec<String> {
    let first = follow_then_move_in(&make_dir(), filters, seek.clone(), true, count).await;
    let second = follow_then_move_in(&make_dir(), filters, seek.clone(), false, count).await;
    assert_eq!(first, second, "filter before or after {seek:?}");
    first
}

fn finished_fixture() -> tempfile::TempDir {
    standard_dir("t", 10, FIRST_USEC)
}

fn empty_folder() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn with_follow_tail_returns_nothing_that_was_there_and_all_of_a_file_moved_in_later() {
    // The tail step finishes on the first poll, with no filter: `previous` lands on the
    // last entry, and every entry of the new file comes after it (A2).
    assert_eq!(
        follow_both_ways(finished_fixture, &[], SeekTo::Tail, 4).await,
        msgs(&["new-0", "new-1", "new-2", "new-3"])
    );
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn with_follow_tail_and_a_filter_added_after_the_seek_the_matching_entries_arrive() {
    // `follow_both_ways` adds the filter before and after the seek. The filter matches
    // entries of the existing file, so `previous` lands on the last of those.
    let b = [Filter::new().unit("b.service")];
    assert_eq!(
        follow_both_ways(finished_fixture, &b, SeekTo::Tail, 2).await,
        msgs(&["new-1", "new-3"])
    );
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn with_follow_tail_on_an_empty_folder_every_entry_of_the_first_file_arrives() {
    // `previous` returns 0, so the tail step falls back to the head: without that, 245
    // returns only the last entry and 255 nothing (DESIGN.md 6.5).
    assert_eq!(
        follow_both_ways(empty_folder, &[], SeekTo::Tail, 4).await,
        msgs(&["new-0", "new-1", "new-2", "new-3"])
    );
    let b = [Filter::new().unit("b.service")];
    assert_eq!(
        follow_both_ways(empty_folder, &b, SeekTo::Tail, 2).await,
        msgs(&["new-1", "new-3"])
    );
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn with_follow_tail_and_a_filter_that_matches_nothing_yet_the_first_matches_arrive() {
    // Nothing in the existing file has `MESSAGE=new-1`, so `previous` returns 0 even though
    // the folder has entries; the fallback to the head gives every later match.
    assert_eq!(
        follow_both_ways(finished_fixture, &[message("new-1")], SeekTo::Tail, 1).await,
        msgs(&["new-1"])
    );
    assert_eq!(
        follow_both_ways(empty_folder, &[message("new-1")], SeekTo::Tail, 1).await,
        msgs(&["new-1"])
    );
    // And a filter that never matches: nothing arrives, and the stream does not end.
    assert_eq!(
        follow_both_ways(finished_fixture, &[message("none")], SeekTo::Tail, 0).await,
        Vec::<String>::new()
    );
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn with_follow_a_boot_without_entries_starts_like_tail() {
    // A12: a monotonic seek in a boot that has no entries continues as for `Tail`.
    let nothing_there = mono(BOOT_A, 1.0);
    assert_eq!(
        follow_both_ways(finished_fixture, &[], nothing_there.clone(), 4).await,
        msgs(&["new-0", "new-1", "new-2", "new-3"])
    );
    assert_eq!(
        follow_both_ways(empty_folder, &[], nothing_there.clone(), 4).await,
        msgs(&["new-0", "new-1", "new-2", "new-3"])
    );
    let b = [Filter::new().unit("b.service")];
    assert_eq!(
        follow_both_ways(finished_fixture, &b, nothing_there, 2).await,
        msgs(&["new-1", "new-3"])
    );
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn with_follow_a_seek_to_the_head_reads_what_is_there_and_then_what_arrives() {
    let dir = finished_fixture();
    let mut stream = Journal::open_directory(dir.path())
        .unwrap()
        .follow(message_of);
    assert_eq!(
        take(&mut stream, 10).await,
        standard_where("t", 10, |_| true)
    );
    assert!(is_pending(&mut stream, Duration::from_millis(200)).await);
    move_into(&later_standard("new", 4), dir.path(), "late.journal");
    assert_eq!(
        take(&mut stream, 4).await,
        msgs(&["new-0", "new-1", "new-2", "new-3"])
    );
}
