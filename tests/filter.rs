//! Filters on fixtures (PLAN.md 5.3).

#[macro_use]
mod common;

use async_journal::{field_name, FieldName, Filter, Journal, Priority};
use common::{
    messages, standard_dir, standard_where, tagged, with_timeout, FixtureBuilder, FIRST_USEC,
    STANDARD_BOOT,
};
use futures::StreamExt;

/// The standard fixture has 32 entries: unit `a.service` for even `i` and `b.service` for odd
/// `i`, priority `i % 8`, so every unit and priority appears four times.
const COUNT: u64 = 32;

async fn filtered(dir: &tempfile::TempDir, filters: Vec<Filter>) -> Vec<String> {
    let mut journal = Journal::open_directory(dir.path()).unwrap();
    for filter in filters {
        journal.add_filter(filter).unwrap();
    }
    messages(journal).await
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn units_and_priorities_select_exactly_the_expected_entries() {
    let dir = standard_dir("f", COUNT, FIRST_USEC);
    let all = || |_: u64| true;
    assert_eq!(
        filtered(&dir, vec![]).await,
        standard_where("f", COUNT, all())
    );
    assert_eq!(
        filtered(&dir, vec![Filter::new().unit("a.service")]).await,
        standard_where("f", COUNT, |i| i % 2 == 0)
    );
    assert_eq!(
        filtered(&dir, vec![Filter::new().unit("b.service")]).await,
        standard_where("f", COUNT, |i| i % 2 == 1)
    );
    // Two values of one field are ORed.
    assert_eq!(
        filtered(
            &dir,
            vec![Filter::new().unit("a.service").unit("b.service")]
        )
        .await,
        standard_where("f", COUNT, all())
    );
    for (priority, level) in [
        (Priority::Emerg, 0),
        (Priority::Alert, 1),
        (Priority::Crit, 2),
        (Priority::Err, 3),
        (Priority::Warning, 4),
        (Priority::Notice, 5),
        (Priority::Info, 6),
        (Priority::Debug, 7),
    ] {
        assert_eq!(
            filtered(&dir, vec![Filter::new().priority_at_most(priority)]).await,
            standard_where("f", COUNT, |i| i % 8 <= level),
            "priority_at_most({priority:?})"
        );
    }
    // Different fields are ANDed.
    assert_eq!(
        filtered(
            &dir,
            vec![Filter::new()
                .unit("a.service")
                .priority_at_most(Priority::Warning)]
        )
        .await,
        standard_where("f", COUNT, |i| i % 2 == 0 && i % 8 <= 4)
    );
    assert_eq!(
        filtered(
            &dir,
            vec![Filter::new()
                .unit("b.service")
                .priority_at_most(Priority::Crit)]
        )
        .await,
        standard_where("f", COUNT, |i| i % 2 == 1 && i % 8 <= 2)
    );
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn a_field_filter_with_a_value_that_is_not_utf8_matches_only_that_entry() {
    let blobs: [&[u8]; 4] = [
        &[0xff, 0xfe, 0x00, 0x41],
        &[0xff, 0xfe, 0x00, 0x42],
        b"plain",
        &[0xff, 0xfe],
    ];
    let dir = tempfile::tempdir().unwrap();
    let mut builder = FixtureBuilder::new();
    for (i, blob) in blobs.iter().enumerate() {
        builder = builder.entry(&[
            (
                "__REALTIME_TIMESTAMP",
                (FIRST_USEC + i as u64 * 1_000_000).to_string().as_bytes(),
            ),
            ("_BOOT_ID", STANDARD_BOOT.as_bytes()),
            ("MESSAGE", format!("blob-{i}").as_bytes()),
            ("BLOB", blob),
        ]);
    }
    builder.write(dir.path(), "blob.journal");
    for (i, blob) in blobs.iter().enumerate() {
        let mut journal = Journal::open_directory(dir.path()).unwrap();
        journal
            .add_filter(Filter::new().field(field_name!("BLOB"), *blob))
            .unwrap();
        assert_eq!(
            messages(journal).await,
            tagged("blob", [i as u64]),
            "blob {i}"
        );
    }
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn two_add_filter_calls_combine_as_if_they_were_one_filter() {
    // DESIGN.md 6.16: the same field is ORed and different fields are ANDed, across calls.
    let dir = standard_dir("c", COUNT, FIRST_USEC);
    assert_eq!(
        filtered(
            &dir,
            vec![
                Filter::new().unit("a.service"),
                Filter::new().unit("b.service")
            ]
        )
        .await,
        standard_where("c", COUNT, |_| true)
    );
    assert_eq!(
        filtered(
            &dir,
            vec![
                Filter::new().unit("a.service"),
                Filter::new().priority_at_most(Priority::Warning)
            ]
        )
        .await,
        filtered(
            &dir,
            vec![Filter::new()
                .unit("a.service")
                .priority_at_most(Priority::Warning)]
        )
        .await
    );
    assert_eq!(
        filtered(
            &dir,
            vec![
                Filter::new().priority_at_most(Priority::Emerg),
                Filter::new().unit("b.service"),
                Filter::new().priority_at_most(Priority::Crit),
            ]
        )
        .await,
        standard_where("c", COUNT, |i| i % 2 == 1 && i % 8 <= 2)
    );
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn a_filter_that_matches_nothing_gives_an_empty_stream() {
    let dir = standard_dir("n", 10, FIRST_USEC);
    assert_eq!(
        filtered(&dir, vec![Filter::new().unit("missing.service")]).await,
        Vec::<String>::new()
    );
    assert_eq!(
        filtered(
            &dir,
            vec![Filter::new().field(field_name!("NO_SUCH_FIELD"), "x")]
        )
        .await,
        Vec::<String>::new()
    );
    // Both values exist, but never in the same entry.
    assert_eq!(
        filtered(
            &dir,
            vec![
                Filter::new().unit("a.service"),
                Filter::new().field(FieldName::MESSAGE, "n-1")
            ]
        )
        .await,
        Vec::<String>::new()
    );
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn a_filter_built_from_a_name_seen_in_for_each_field_matches_like_field_name() {
    let dir = standard_dir("names", COUNT, FIRST_USEC);
    // Inside the callback, the name from the entry builds a filter on the first value of
    // that field in the first entry; the filters are owned and leave the closure.
    let mut journal = Journal::open_directory(dir.path()).unwrap();
    journal.seek(async_journal::SeekTo::Head).unwrap();
    let from_entry: Vec<(Vec<u8>, Filter)> = with_timeout(async {
        journal
            .entries(|entry| {
                let mut filters = Vec::new();
                entry.for_each_field(|name, value| {
                    filters.push((
                        name.as_bytes().to_vec(),
                        Filter::new().field(name, value.value()),
                    ));
                })?;
                Ok(filters)
            })
            .take(1)
            .map(|item| item.expect("reading an entry"))
            .collect::<Vec<_>>()
            .await
    })
    .await
    .into_iter()
    .flatten()
    .collect();
    assert_eq!(from_entry.len(), 4);
    for (name, filter) in from_entry {
        let by_macro = match name.as_slice() {
            b"MESSAGE" => Filter::new().field(field_name!("MESSAGE"), "names-0"),
            b"PRIORITY" => Filter::new().field(field_name!("PRIORITY"), "0"),
            b"_BOOT_ID" => Filter::new().field(field_name!("_BOOT_ID"), STANDARD_BOOT),
            b"_SYSTEMD_UNIT" => Filter::new().field(field_name!("_SYSTEMD_UNIT"), "a.service"),
            other => panic!("unexpected field {:?}", String::from_utf8_lossy(other)),
        };
        assert_eq!(
            filter,
            by_macro,
            "the same match for {}",
            String::from_utf8_lossy(&name)
        );
        assert_eq!(
            filtered(&dir, vec![filter]).await,
            filtered(&dir, vec![by_macro]).await
        );
    }
}
