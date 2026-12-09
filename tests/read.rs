//! Reading entries from fixtures (PLAN.md 5.2).

#[macro_use]
mod common;

use std::collections::BTreeMap;

use async_journal::{field_name, FieldName, Journal, SeekTo};
use common::{
    compression_of, messages, msgs, read_messages, standard_dir, standard_where, systemd_version,
    with_long_timeout, with_timeout, Compress, FixtureBuilder, FIRST_USEC, STANDARD_BOOT,
};
use futures::stream::FusedStream;
use futures::StreamExt;

/// Reads every entry through `f`, failing on an error item.
async fn collect<T, F>(journal: Journal, f: F) -> Vec<T>
where
    F: FnMut(&mut async_journal::EntryRef<'_>) -> async_journal::Result<T>,
{
    with_timeout(async {
        journal
            .entries(f)
            .map(|item| item.expect("reading an entry"))
            .collect::<Vec<_>>()
            .await
    })
    .await
}

/// What the first test collects about each entry.
#[derive(Debug, PartialEq, Eq)]
struct Row {
    message: String,
    priority: String,
    unit: String,
    realtime_usec: u64,
    monotonic_usec: u64,
    boot_id: String,
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn every_entry_comes_back_in_order_with_its_fields_and_times() {
    let dir = standard_dir("row", 10, FIRST_USEC);
    let journal = Journal::open_directory(dir.path()).unwrap();
    let rows = collect(journal, |entry| {
        let text = |value: Option<async_journal::FieldRef<'_>>| {
            value
                .map(|v| String::from_utf8(v.value().to_vec()).unwrap())
                .unwrap_or_default()
        };
        let message = text(entry.field(FieldName::MESSAGE)?);
        let priority = text(entry.field(FieldName::PRIORITY)?);
        let unit = text(entry.field(FieldName::SYSTEMD_UNIT)?);
        let realtime_usec = entry.realtime_usec()?;
        let (monotonic_usec, boot) = entry.monotonic_usec()?;
        Ok(Row {
            message,
            priority,
            unit,
            realtime_usec,
            monotonic_usec,
            boot_id: boot.to_string(),
        })
    })
    .await;
    let expected: Vec<Row> = (0..10_u64)
        .map(|i| Row {
            message: format!("row-{i}"),
            priority: (i % 8).to_string(),
            unit: if i % 2 == 0 { "a.service" } else { "b.service" }.to_owned(),
            realtime_usec: FIRST_USEC + i * 1_000_000,
            monotonic_usec: 1_000_000 + i * 1_000_000,
            boot_id: STANDARD_BOOT.to_owned(),
        })
        .collect();
    assert_eq!(rows, expected);
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn values_that_are_binary_empty_or_contain_equals_or_newlines_come_back_byte_for_byte() {
    let values: [(&str, &[u8]); 6] = [
        ("BIN", &[0xff, 0xfe, 0x00, 0x41, b'\n', 0x80]),
        ("EMPTY", b""),
        ("EQUALS", b"a=b==c="),
        ("NEWLINES", b"line one\nline two\n\n"),
        ("UTF8", "zażółć gęślą jaźń".as_bytes()),
        ("ONLYNUL", &[0, 0, 0]),
    ];
    let dir = tempfile::tempdir().unwrap();
    let mut fields: Vec<(&str, &[u8])> = vec![
        ("__REALTIME_TIMESTAMP", b"1000000000000000"),
        ("_BOOT_ID", STANDARD_BOOT.as_bytes()),
        ("MESSAGE", b"binary"),
    ];
    fields.extend(values);
    FixtureBuilder::new()
        .entry(&fields)
        .write(dir.path(), "binary.journal");
    let journal = Journal::open_directory(dir.path()).unwrap();
    let read = collect(journal, |entry| {
        let mut read = Vec::new();
        for (name, _) in values {
            let name = FieldName::new(name)?;
            let value = entry
                .field(name)?
                .map(|f| (f.value().to_vec(), f.may_be_truncated()));
            read.push(value);
        }
        Ok(read)
    })
    .await;
    let expected: Vec<Option<(Vec<u8>, bool)>> = values
        .iter()
        .map(|(_, value)| Some((value.to_vec(), false)))
        .collect();
    assert_eq!(read, [expected]);
}

/// The sizes of check V19: the length of the whole `NAME=value` data of the field `BIG`.
const LARGE_SIZES: [usize; 6] = [1024, 65_535, 65_536, 65_537, 102_400, 1_048_576];

/// libsystemd's default data threshold, the same on every version (DESIGN.md 6.17).
const THRESHOLD: usize = 65_536;

fn large_value(data_len: usize) -> Vec<u8> {
    // Without the `BIG=` prefix. The same pattern as verification/v19_large.c: it compresses
    // well, and a value cut anywhere is a prefix that differs from other prefixes.
    (0..data_len - 4)
        .map(|i| b'a' + u8::try_from((i * 7 + i / 1000) % 26).unwrap())
        .collect()
}

/// What one entry of the large-value fixture gave through each way of reading `BIG`.
#[derive(Debug)]
struct LargeRead {
    field: Option<(Vec<u8>, bool)>,
    enumerated: Option<(Vec<u8>, bool)>,
    whole: Option<(Vec<u8>, bool)>,
    field_again: Option<(Vec<u8>, bool)>,
}

/// PLAN.md 5.2, large values (A11): a fixture written the way `compress` says, read with the
/// default threshold.
async fn check_large_values(compress: Compress) {
    let dir = tempfile::tempdir().unwrap();
    let mut builder = FixtureBuilder::new();
    for (i, size) in LARGE_SIZES.into_iter().enumerate() {
        builder = builder.entry(&[
            (
                "__REALTIME_TIMESTAMP",
                (FIRST_USEC + i as u64 * 1_000_000).to_string().as_bytes(),
            ),
            ("_BOOT_ID", STANDARD_BOOT.as_bytes()),
            ("MESSAGE", format!("size-{size}").as_bytes()),
            ("BIG", &large_value(size)),
        ]);
    }
    builder.write_compressed(dir.path(), "large.journal", compress);
    let algorithms = compression_of(&dir.path().join("large.journal"));
    let version = systemd_version();
    match compress {
        Compress::No => assert!(algorithms.is_empty(), "{algorithms:?}"),
        // systemd 245 writes LZ4 whatever it is asked for (DESIGN.md 6.17).
        Compress::Default | Compress::Algorithm(_) if version <= 245 => {
            assert_eq!(algorithms, ["LZ4"]);
        }
        Compress::Default => assert_eq!(algorithms.len(), 1, "{algorithms:?}"),
        Compress::Algorithm(wanted) => assert_eq!(algorithms, [wanted]),
    }

    let journal = Journal::open_directory(dir.path()).unwrap();
    let reads = with_long_timeout(async {
        journal
            .entries(|entry| {
                let big = field_name!("BIG");
                let copy =
                    |f: async_journal::FieldRef<'_>| (f.value().to_vec(), f.may_be_truncated());
                let field = entry.field(big)?.map(copy);
                let mut enumerated = None;
                entry.for_each_field(|name, value| {
                    if name.as_bytes() == b"BIG" {
                        enumerated = Some(copy(value));
                    }
                })?;
                let whole = entry.field_whole(big)?.map(copy);
                // The threshold was put back: this read is cut like the first one.
                let field_again = entry.field(big)?.map(copy);
                Ok(LargeRead {
                    field,
                    enumerated,
                    whole,
                    field_again,
                })
            })
            .map(|item| item.expect("reading an entry"))
            .collect::<Vec<_>>()
            .await
    })
    .await;
    assert_eq!(reads.len(), LARGE_SIZES.len());

    // The one case libsystemd cuts a value: XZ on 245, at exactly the threshold
    // (DESIGN.md 6.17). The test image of 245 cannot write XZ, so this is covered
    // across versions by `just verify` (V19, cross-xz).
    let cuts = algorithms.contains(&"XZ") && version <= 245;
    for (size, read) in LARGE_SIZES.into_iter().zip(&reads) {
        let whole_value = large_value(size);
        let may_be_truncated = size >= THRESHOLD;
        let expected_len = if cuts && size > THRESHOLD {
            THRESHOLD - 4
        } else {
            size - 4
        };
        let expected = (whole_value[..expected_len].to_vec(), may_be_truncated);
        assert_eq!(read.field.as_ref(), Some(&expected), "field(), size {size}");
        assert_eq!(
            read.enumerated.as_ref(),
            Some(&expected),
            "for_each_field, size {size}"
        );
        assert_eq!(
            read.field_again.as_ref(),
            Some(&expected),
            "field() after field_whole(), size {size}"
        );
        assert_eq!(
            read.whole.as_ref(),
            Some(&(whole_value, false)),
            "field_whole(), size {size}"
        );
    }
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn large_values_in_an_uncompressed_fixture_are_whole_and_report_possible_truncation() {
    check_large_values(Compress::No).await;
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn large_values_in_a_fixture_with_the_default_compression() {
    check_large_values(Compress::Default).await;
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn large_values_in_an_lz4_fixture() {
    check_large_values(Compress::Algorithm("LZ4")).await;
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn large_values_in_an_xz_fixture() {
    check_large_values(Compress::Algorithm("XZ")).await;
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn large_values_in_a_zstd_fixture() {
    check_large_values(Compress::Algorithm("ZSTD")).await;
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn a_repeated_field_gives_its_first_value_and_for_each_field_gives_every_value_in_order() {
    let dir = tempfile::tempdir().unwrap();
    FixtureBuilder::new()
        .entry(&[
            ("__REALTIME_TIMESTAMP", b"1000000000000000"),
            ("_BOOT_ID", STANDARD_BOOT.as_bytes()),
            ("MESSAGE", b"repeated"),
            ("DUP", b"first"),
            ("OTHER", b"other"),
            ("DUP", b"second"),
            ("DUP", b"third"),
        ])
        .write(dir.path(), "dup.journal");
    let journal = Journal::open_directory(dir.path()).unwrap();
    let read = collect(journal, |entry| {
        let first = entry.field(field_name!("DUP"))?.map(|f| f.value().to_vec());
        let mut all: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        entry.for_each_field(|name, value| {
            all.push((name.as_bytes().to_vec(), value.value().to_vec()));
        })?;
        Ok((first, all))
    })
    .await;
    let [(first, all)] = <[_; 1]>::try_from(read).unwrap();
    assert_eq!(first, Some(b"first".to_vec()));
    let dups: Vec<&[u8]> = all
        .iter()
        .filter(|(name, _)| name == b"DUP")
        .map(|(_, value)| value.as_slice())
        .collect();
    assert_eq!(dups, [&b"first"[..], b"second", b"third"]);
    let others: BTreeMap<&[u8], &[u8]> = all
        .iter()
        .filter(|(name, _)| name != b"DUP")
        .map(|(name, value)| (name.as_slice(), value.as_slice()))
        .collect();
    let expected: BTreeMap<&[u8], &[u8]> = BTreeMap::from([
        (&b"_BOOT_ID"[..], STANDARD_BOOT.as_bytes()),
        (b"MESSAGE", b"repeated"),
        (b"OTHER", b"other"),
    ]);
    assert_eq!(others, expected);
    assert_eq!(all.len(), 6, "{all:?}");
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn a_missing_field_is_none() {
    let dir = standard_dir("missing", 3, FIRST_USEC);
    let journal = Journal::open_directory(dir.path()).unwrap();
    let read = collect(journal, |entry| {
        Ok((
            entry.field(field_name!("MISSING"))?.is_none(),
            entry.field_whole(field_name!("MISSING"))?.is_none(),
        ))
    })
    .await;
    assert_eq!(read, [(true, true); 3]);
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn for_each_field_passes_exactly_the_names_of_the_entry_and_they_can_be_used_again() {
    let dir = standard_dir("names", 4, FIRST_USEC);
    let journal = Journal::open_directory(dir.path()).unwrap();
    let read = collect(journal, |entry| {
        // The names and the first value of each, copied inside the callback.
        let mut seen: Vec<(String, Vec<u8>)> = Vec::new();
        entry.for_each_field(|name, value| {
            let name = String::from_utf8(name.as_bytes().to_vec()).unwrap();
            if !seen.iter().any(|(n, _)| *n == name) {
                seen.push((name, value.value().to_vec()));
            }
        })?;
        // Rebuilt after the callback, each name gives `field()` the first value seen.
        let mut again = Vec::new();
        for (name, _) in &seen {
            let rebuilt = FieldName::new(name)?;
            again.push(entry.field(rebuilt)?.map(|f| f.value().to_vec()));
        }
        Ok((seen, again))
    })
    .await;
    assert_eq!(read.len(), 4);
    for (i, (seen, again)) in read.into_iter().enumerate() {
        let names: Vec<&str> = {
            let mut names: Vec<&str> = seen.iter().map(|(n, _)| n.as_str()).collect();
            names.sort_unstable();
            names
        };
        assert_eq!(
            names,
            ["MESSAGE", "PRIORITY", "_BOOT_ID", "_SYSTEMD_UNIT"],
            "entry {i}"
        );
        let values: Vec<Option<Vec<u8>>> = seen.iter().map(|(_, v)| Some(v.clone())).collect();
        assert_eq!(again, values, "entry {i}");
        let message = seen.iter().find(|(n, _)| n == "MESSAGE").unwrap();
        assert_eq!(message.1, format!("names-{i}").into_bytes());
    }
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn the_cursor_of_an_entry_seeks_to_that_entry() {
    let dir = standard_dir("cur", 10, FIRST_USEC);
    let cursors = collect(Journal::open_directory(dir.path()).unwrap(), |entry| {
        entry.cursor()
    })
    .await;
    assert_eq!(cursors.len(), 10);
    for i in [0_usize, 4, 9] {
        let mut journal = Journal::open_directory(dir.path()).unwrap();
        journal.seek(SeekTo::Cursor(cursors[i].clone())).unwrap();
        assert_eq!(
            messages(journal).await,
            standard_where("cur", 10, |n| n >= i as u64),
            "cursor of entry {i}"
        );
    }
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn two_files_with_interleaved_timestamps_are_merged_in_time_order() {
    let dir = tempfile::tempdir().unwrap();
    FixtureBuilder::standard("x", 5, FIRST_USEC).write(dir.path(), "x.journal");
    FixtureBuilder::standard_at("y", 5, FIRST_USEC + 500_000, 1_500_000)
        .write(dir.path(), "y.journal");
    let journal = Journal::open_directory(dir.path()).unwrap();
    assert_eq!(
        messages(journal).await,
        msgs(&["x-0", "y-0", "x-1", "y-1", "x-2", "y-2", "x-3", "y-3", "x-4", "y-4"])
    );
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn machine_id_folders_are_read_but_namespace_folders_only_when_opened_directly() {
    // DESIGN.md 6.1.
    let machine_id = "00112233445566778899aabbccddeeff";
    let root = tempfile::tempdir().unwrap();
    let default = root.path().join(machine_id);
    let namespace = root.path().join(format!("{machine_id}.ns1"));
    std::fs::create_dir(&default).unwrap();
    std::fs::create_dir(&namespace).unwrap();
    FixtureBuilder::standard("default", 3, FIRST_USEC).write(&default, "system.journal");
    FixtureBuilder::standard("ns1", 3, FIRST_USEC + 500_000).write(&namespace, "system.journal");

    let parent = Journal::open_directory(root.path()).unwrap();
    assert_eq!(
        messages(parent).await,
        standard_where("default", 3, |_| true)
    );
    let direct = Journal::open_directory(&namespace).unwrap();
    assert_eq!(messages(direct).await, standard_where("ns1", 3, |_| true));
}

#[tokio::test]
async fn an_empty_folder_ends_at_once_and_stays_ended() {
    let dir = tempfile::tempdir().unwrap();
    let mut stream = Journal::open_directory(dir.path())
        .unwrap()
        .entries(|_| Ok(()));
    assert!(!stream.is_terminated());
    assert!(with_timeout(stream.next()).await.is_none());
    assert!(stream.is_terminated());
    for _ in 0..3 {
        assert!(with_timeout(stream.next()).await.is_none());
    }
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn a_stream_that_has_ended_stays_ended_even_if_the_file_grows() {
    let dir = standard_dir("grow", 3, FIRST_USEC);
    let mut stream = Journal::open_directory(dir.path())
        .unwrap()
        .entries(|_| Ok(()));
    for _ in 0..3 {
        assert!(with_timeout(stream.next()).await.unwrap().is_ok());
    }
    assert!(with_timeout(stream.next()).await.is_none());
    FixtureBuilder::standard("more", 3, FIRST_USEC + 10_000_000).write(dir.path(), "more.journal");
    assert!(with_timeout(stream.next()).await.is_none());
    assert!(stream.is_terminated());
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn a_fixture_of_ten_thousand_entries_is_read_completely() {
    let dir = standard_dir("big", 10_000, FIRST_USEC);
    let journal = Journal::open_directory(dir.path()).unwrap();
    let read = with_long_timeout(read_messages(journal)).await;
    assert_eq!(read, standard_where("big", 10_000, |_| true));
}
