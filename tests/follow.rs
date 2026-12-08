//! `follow()` on a live journald and on folders (PLAN.md 5.9). Every test is live, so every
//! test needs the test container: entries are sent to the container's journald with a
//! `TEST_ID` of their own, and read back through a filter on that field, so tests that run
//! at the same time never see each other's entries.
//!
//! libsystemd can hold back the last entry of a burst that is read while journald is still
//! appending it, when a match is set (a `TEST_ID` filter here), until another entry is
//! appended to the same file (for-owner-review.md, notes 60 and 65). The two tests that read a
//! burst while it is written therefore close it with one more entry, sent only once journald
//! has written the whole burst (`close_burst`), and expect that entry as well; the test of
//! `SeekTo::Tail` polls its stream only after journald has written the burst. The entries of
//! the burst itself are still asserted exactly, in order.

#[macro_use]
mod common;

use std::io::Write;
use std::process::{Command, Stdio};
use std::time::Duration;

use async_journal::{FieldName, Journal, Namespace, SeekTo};
use common::{
    compression_of, is_pending, message_of, take, with_long_timeout, with_timeout, LiveWriter,
};
use futures::StreamExt;

/// The system journal of the default journald, filtered to what `writer` sends.
fn journal_of(writer: &LiveWriter) -> Journal {
    let mut journal = Journal::open_system(Namespace::Default).unwrap();
    journal.add_filter(writer.filter()).unwrap();
    journal
}

fn numbered(tag: &str, range: std::ops::Range<u32>) -> Vec<String> {
    range.map(|i| format!("{tag}-{i}")).collect()
}

/// Waits until `count` entries of `writer` can be read from the journal: journald has
/// written them by then. Returns their messages.
async fn wait_until_written(writer: &LiveWriter, count: usize) -> Vec<String> {
    with_timeout(async {
        loop {
            let read: Vec<String> = journal_of(writer)
                .entries(message_of)
                .map(Result::unwrap)
                .collect()
                .await;
            if read.len() >= count {
                return read;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
}

/// Closes a burst of `written` entries that is being read while it is written: waits until
/// journald has written all of them, then sends one more entry, `message`. libsystemd can
/// hold back the last entry of a burst until something else is appended (see the top of this
/// file); this entry is that "something", sent when journald is idle, so the reader cannot be
/// looking at the file while it is being appended.
async fn close_burst(writer: &LiveWriter, written: usize, message: &str) {
    wait_until_written(writer, written).await;
    writer.send_message(message);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the test container; run just test"]
async fn five_hundred_entries_arrive_in_order_none_missing_none_twice() {
    let writer = LiveWriter::new(None);
    let mut stream = journal_of(&writer).follow(message_of);
    let reader = tokio::spawn(async move {
        // The 500 entries, then the one that closes the burst.
        let read = with_long_timeout(take(&mut stream, 501)).await;
        // Nothing more follows: no entry twice.
        let more = is_pending(&mut stream, Duration::from_millis(300)).await;
        (read, more)
    });
    for i in 0..500 {
        writer.send_message(&format!("live-{i}"));
        if i % 100 == 99 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
    close_burst(&writer, 500, "live-end").await;
    let (read, nothing_more) = reader.await.unwrap();
    let mut expected = numbered("live", 0..500);
    expected.push("live-end".to_owned());
    assert_eq!(read, expected);
    assert!(nothing_more, "an entry arrived after the closing entry");
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn tail_then_follow_returns_only_what_is_written_afterwards() {
    let writer = LiveWriter::new(None);
    for i in 0..5 {
        writer.send_message(&format!("before-{i}"));
    }
    assert_eq!(
        wait_until_written(&writer, 5).await,
        numbered("before", 0..5)
    );

    let mut journal = journal_of(&writer);
    journal.seek(SeekTo::Tail).unwrap();
    let mut stream = journal.follow(message_of);
    // The first poll finishes the seek. Nothing that was written before it is returned.
    assert!(is_pending(&mut stream, Duration::from_millis(300)).await);
    for i in 0..5 {
        writer.send_message(&format!("after-{i}"));
    }
    // The stream is not polled while this test sends and waits, so it reads the burst only
    // once journald has written all of it (before-0 to before-4 and after-0 to after-4).
    wait_until_written(&writer, 10).await;
    assert_eq!(take(&mut stream, 5).await, numbered("after", 0..5));
    assert!(is_pending(&mut stream, Duration::from_millis(300)).await);
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn follow_with_no_seek_starts_at_the_head() {
    // libsystemd's default position, documented on `follow()`: the first entry.
    let writer = LiveWriter::new(None);
    for i in 0..3 {
        writer.send_message(&format!("head-{i}"));
    }
    wait_until_written(&writer, 3).await;
    let mut stream = journal_of(&writer).follow(message_of);
    assert_eq!(take(&mut stream, 3).await, numbered("head", 0..3));
    writer.send_message("head-3");
    assert_eq!(take(&mut stream, 1).await, numbered("head", 3..4));
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn a_one_mebibyte_message_is_reported_as_possibly_cut_and_read_whole_on_request() {
    // A message of 1 MiB is too large for a datagram, so it goes through the socket in a
    // sealed memfd, as `sd_journal_send` does; journald compresses it.
    let message: Vec<u8> = (0..1024 * 1024_usize)
        .map(|i| b'a' + ((i * 7 + i / 4099) % 26) as u8)
        .collect();
    let writer = LiveWriter::new(None);
    writer.send(&[("MESSAGE", &message)]);
    wait_until_written(&writer, 1).await;

    // The premise: journald compressed the large field, so its file says it uses compression.
    let machine_id = std::fs::read_to_string("/etc/machine-id").unwrap();
    let journal_file = format!("/var/log/journal/{}/system.journal", machine_id.trim());
    assert!(
        !compression_of(std::path::Path::new(&journal_file)).is_empty(),
        "journald did not compress anything in {journal_file}"
    );

    let mut stream = journal_of(&writer).follow(|entry| {
        let default = entry.field(FieldName::MESSAGE)?.map(|field| {
            let value = field.value();
            (value.len(), field.may_be_truncated(), value.to_vec())
        });
        let whole = entry.field_whole(FieldName::MESSAGE)?.map(|field| {
            (
                field.value().len(),
                field.may_be_truncated(),
                field.value().to_vec(),
            )
        });
        Ok((default, whole))
    });
    let (default, whole) = with_long_timeout(stream.next()).await.unwrap().unwrap();
    let (default_len, default_flag, default_value) = default.expect("MESSAGE is there");
    let (whole_len, whole_flag, whole_value) = whole.expect("MESSAGE is there");

    // The data is as long as the threshold or longer, so it may have been cut (A11), and
    // what `field()` returned is a prefix of the real value (systemd 245 cuts XZ only,
    // DESIGN.md 6.17; this one is whatever journald chose, so it is usually whole).
    assert!(default_flag, "field() did not report a possible cut");
    assert!(default_len <= message.len());
    assert_eq!(default_value, message[..default_len]);
    // `field_whole()` returns it byte for byte, and says it is not cut.
    assert!(!whole_flag);
    assert_eq!(whole_len, message.len());
    assert!(
        whole_value == message,
        "field_whole() differs from the message sent"
    );
    // The threshold was put back: a second `field()` on the next entry is cut as before.
    writer.send(&[("MESSAGE", &message)]);
    let (again, _) = with_long_timeout(stream.next()).await.unwrap().unwrap();
    let (_, again_flag, _) = again.expect("MESSAGE is there");
    assert!(again_flag);
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn dropping_next_while_it_waits_never_loses_an_entry() {
    // Cancel-safety while waiting (PLAN.md 5.9): `next()` is dropped by a 5 ms timeout again
    // and again while entries arrive at random intervals.
    const COUNT: u32 = 60;
    let seed = fastrand::u64(..);
    let writer = std::sync::Arc::new(LiveWriter::new(None));
    let mut stream = journal_of(&writer).follow(message_of);
    let sender = {
        let writer = std::sync::Arc::clone(&writer);
        tokio::task::spawn_blocking(move || {
            let mut random = fastrand::Rng::with_seed(seed);
            for i in 0..COUNT {
                std::thread::sleep(Duration::from_millis(random.u64(0..15)));
                writer.send_message(&format!("cancel-{i}"));
            }
        })
    };
    let mut read = Vec::new();
    let mut dropped = 0_u32;
    let reading = async {
        // The entries, then the one that closes the burst.
        while read.len() < COUNT as usize + 1 {
            match tokio::time::timeout(Duration::from_millis(5), stream.next()).await {
                Ok(item) => read.push(item.expect("the stream does not end").unwrap()),
                Err(_) => dropped += 1,
            }
        }
    };
    let closing = async {
        sender.await.unwrap();
        close_burst(&writer, COUNT as usize, "cancel-end").await;
    };
    with_long_timeout(async { tokio::join!(reading, closing) }).await;
    let mut expected = numbered("cancel", 0..COUNT);
    expected.push("cancel-end".to_owned());
    assert_eq!(read, expected, "seed {seed}");
    assert!(dropped > 0, "no `next()` was ever dropped while waiting");
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn follow_on_a_folder_reads_files_moved_in_and_appends_to_a_file() {
    use common::{later_standard, move_into, msgs, standard_dir, standard_where, FIRST_USEC};

    let dir = standard_dir("dir", 3, FIRST_USEC);
    let mut stream = Journal::open_directory(dir.path())
        .unwrap()
        .follow(message_of);
    assert_eq!(
        take(&mut stream, 3).await,
        standard_where("dir", 3, |_| true)
    );

    // A file moved in is read completely.
    move_into(&later_standard("new", 2), dir.path(), "late.journal");
    assert_eq!(take(&mut stream, 2).await, msgs(&["new-0", "new-1"]));

    // Appends to a file that is open for writing wake the reader (DESIGN.md 6.13): entries
    // are written through a `systemd-journal-remote` whose input stays open.
    let mut remote = Command::new("/lib/systemd/systemd-journal-remote")
        .arg("--compress=no")
        .arg(format!(
            "--output={}",
            dir.path().join("live.journal").display()
        ))
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut input = remote.stdin.take().unwrap();
    let boot = common::STANDARD_BOOT;
    // Later in time than every file above.
    let entry = |i: u64| {
        format!(
            "__REALTIME_TIMESTAMP={}\n__MONOTONIC_TIMESTAMP={}\n_BOOT_ID={boot}\nMESSAGE=append-{i}\n\n",
            FIRST_USEC + 5_000_000_000 + i * 1_000_000,
            5_000_000_000 + i * 1_000_000,
        )
    };
    for round in 0..3_u64 {
        input.write_all(entry(round).as_bytes()).unwrap();
        input.flush().unwrap();
        assert_eq!(
            take(&mut stream, 1).await,
            vec![format!("append-{round}")],
            "append {round}"
        );
    }
    drop(input);
    assert!(remote.wait().unwrap().success());
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn the_stream_never_ends_on_its_own() {
    let writer = LiveWriter::new(None);
    writer.send_message("only");
    let mut stream = journal_of(&writer).follow(message_of);
    assert_eq!(take(&mut stream, 1).await, vec!["only".to_owned()]);
    // After the last entry, `next()` stays pending.
    assert!(is_pending(&mut stream, Duration::from_secs(1)).await);
    assert!(!futures::stream::FusedStream::is_terminated(&stream));
    // And the stream still works afterwards.
    writer.send_message("later");
    assert_eq!(take(&mut stream, 1).await, vec!["later".to_owned()]);
}
