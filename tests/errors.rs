//! Errors from the closure, and what happens when it panics (PLAN.md 5.5).

#[macro_use]
mod common;

use std::panic::{catch_unwind, AssertUnwindSafe};

use async_journal::{Error, FieldName, Journal};
use common::{
    damage_data_object, message_of, messages, standard_where, systemd_version, with_timeout,
    FixtureBuilder, FIRST_USEC,
};
use futures::StreamExt;

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn a_closure_error_on_every_other_entry_alternates_with_the_entries_and_loses_none() {
    let dir = common::standard_dir("e", 10, FIRST_USEC);
    let journal = Journal::open_directory(dir.path()).unwrap();
    let items = with_timeout(
        journal
            .entries(|entry| {
                let message = message_of(entry)?;
                if message.ends_with(['1', '3', '5', '7', '9']) {
                    Err(Error::Sys {
                        call: "closure",
                        errno: libc::EIO,
                    })
                } else {
                    Ok(message)
                }
            })
            .collect::<Vec<_>>(),
    )
    .await;
    assert_eq!(items.len(), 10, "no entry lost: {items:?}");
    for (i, item) in items.iter().enumerate() {
        if i % 2 == 0 {
            assert_eq!(item, &Ok(format!("e-{i}")), "item {i}");
        } else {
            assert_eq!(
                item,
                &Err(Error::Sys {
                    call: "closure",
                    errno: libc::EIO
                }),
                "item {i}"
            );
        }
    }
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn an_error_in_the_closure_never_ends_the_stream() {
    // Even when the closure fails on every entry, every entry is still delivered.
    let dir = common::standard_dir("all", 20, FIRST_USEC);
    let journal = Journal::open_directory(dir.path()).unwrap();
    let items = with_timeout(
        journal
            .entries(|_| {
                Err::<(), _>(Error::Sys {
                    call: "closure",
                    errno: libc::EIO,
                })
            })
            .collect::<Vec<_>>(),
    )
    .await;
    assert_eq!(items.len(), 20);
    assert!(items.iter().all(Result::is_err));
}

/// What the closure of the next test read from each entry of a file with a damaged field.
type Read = async_journal::Result<Option<String>>;

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn a_failed_field_read_in_the_closure_is_passed_through_unchanged() {
    // Entry 5 has a damaged MESSAGE data object. libsystemd reports it only on 245, as
    // `-EBADMSG` from `sd_journal_get_data`; from 255 on the field is just missing
    // (DESIGN.md 6.4). Every entry is still delivered.
    let dir = tempfile::tempdir().unwrap();
    FixtureBuilder::standard("e", 10, FIRST_USEC).write(dir.path(), "test.journal");
    damage_data_object(&dir.path().join("test.journal"), b"MESSAGE=e-5");
    let journal = Journal::open_directory(dir.path()).unwrap();
    let items: Vec<Read> = with_timeout(
        journal
            .entries(|entry| {
                Ok(entry
                    .field(FieldName::MESSAGE)?
                    .map(|f| String::from_utf8_lossy(f.value()).into_owned()))
            })
            .collect::<Vec<_>>(),
    )
    .await;
    assert_eq!(items.len(), 10, "{items:?}");
    for (i, item) in items.iter().enumerate() {
        let expected: Read = if i != 5 {
            Ok(Some(format!("e-{i}")))
        } else if systemd_version() <= 245 {
            Err(Error::Sys {
                call: "sd_journal_get_data",
                errno: libc::EBADMSG,
            })
        } else {
            Ok(None)
        };
        assert_eq!(item, &expected, "entry {i}");
    }
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn a_panic_in_the_closure_reaches_the_caller_and_dropping_the_stream_is_safe() {
    let dir = common::standard_dir("p", 10, FIRST_USEC);
    let journal = Journal::open_directory(dir.path()).unwrap();
    let mut seen = 0_u32;
    let mut stream = journal.entries(|entry| {
        seen += 1;
        if seen == 4 {
            panic!("the closure panics on its fourth entry");
        }
        message_of(entry)
    });
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        futures::executor::block_on(async {
            while let Some(item) = stream.next().await {
                item.unwrap();
            }
        })
    }));
    let payload = outcome.expect_err("the panic must reach the caller");
    assert_eq!(
        payload.downcast_ref::<&str>(),
        Some(&"the closure panics on its fourth entry")
    );
    // Dropping the stream, which closes the journal, must not crash...
    drop(stream);
    // ... and the process can open and read the same folder again.
    let journal = Journal::open_directory(dir.path()).unwrap();
    assert_eq!(messages(journal).await, standard_where("p", 10, |_| true));
}
