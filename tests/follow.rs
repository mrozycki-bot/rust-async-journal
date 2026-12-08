//! `follow()` on a live journald and on folders (PLAN.md 5.9). Every test is live, so every
//! test needs the test container: entries are sent to the container's journald with a
//! `TEST_ID` of their own, and read back through a filter on that field, so tests that run
//! at the same time never see each other's entries.
//!
//! libsystemd can hold back the last entry of a burst that is read while journald is still
//! appending it, when a match is set (a `TEST_ID` filter here), until another entry is
//! appended to the same file (DESIGN.md 6.19). `Follow` works around that by seeking again
//! after a wake-up that found nothing. `an_entry_libsystemd_holds_back_...` makes that state
//! on purpose and is the deterministic regression test: it fails on every systemd version
//! without the workaround. The two tests that read a burst while it is written
//! (`five_hundred_...` and `dropping_next_...`) and the one that polls the stream right after
//! sending (`tail_then_follow_...`) are exposed to the race by chance, so they expect the last
//! entry of the burst to arrive by itself, with no closing entry; the `a_quiet_wake_up_...`
//! tests check that the re-seek neither repeats nor loses an entry.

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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the test container; run just test"]
async fn five_hundred_entries_arrive_in_order_none_missing_none_twice() {
    let writer = LiveWriter::new(None);
    let mut stream = journal_of(&writer).follow(message_of);
    let reader = tokio::spawn(async move {
        let read = with_long_timeout(take(&mut stream, 500)).await;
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
    let (read, nothing_more) = reader.await.unwrap();
    assert_eq!(read, numbered("live", 0..500));
    assert!(nothing_more, "an entry arrived after the 500th");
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
        while read.len() < COUNT as usize {
            match tokio::time::timeout(Duration::from_millis(5), stream.next()).await {
                Ok(item) => read.push(item.expect("the stream does not end").unwrap()),
                Err(_) => dropped += 1,
            }
        }
    };
    let sending = async { sender.await.unwrap() };
    with_long_timeout(async { tokio::join!(reading, sending) }).await;
    assert_eq!(read, numbered("cancel", 0..COUNT), "seed {seed}");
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

/// One entry of a file made by `entry_file`: the message, the `_SYSTEMD_UNIT`, and the
/// seconds after `FIRST_USEC` (in realtime; the monotonic time moves along with it).
type Spec = (&'static str, &'static str, u64);

fn entry_file(specs: &[Spec]) -> common::FixtureBuilder {
    let mut builder = common::FixtureBuilder::new();
    for &(message, unit, seconds) in specs {
        builder = builder.entry(&[
            (
                "__REALTIME_TIMESTAMP",
                (common::FIRST_USEC + seconds * 1_000_000)
                    .to_string()
                    .as_bytes(),
            ),
            (
                "__MONOTONIC_TIMESTAMP",
                ((1 + seconds) * 1_000_000).to_string().as_bytes(),
            ),
            ("_BOOT_ID", common::STANDARD_BOOT.as_bytes()),
            ("MESSAGE", message.as_bytes()),
            ("_SYSTEMD_UNIT", unit.as_bytes()),
        ]);
    }
    builder
}

/// Where the stream of a `QuietWakeUp` starts.
enum Start {
    /// No `seek`.
    Default,
    Tail,
    Realtime(u64),
    /// The cursor of the entry of the base file with this message.
    CursorOf(&'static str),
    Monotonic(u64),
}

/// A followed folder with the standard 6-entry file `s-0` to `s-5` (even entries
/// `a.service`, odd ones `b.service`, one second apart) in it, read through a filter on
/// `unit`. A wake-up that finds nothing happens: a file with one entry of the other unit is
/// moved in (`noise`). `Follow` seeks again then (the workaround for libsystemd's held-back
/// entry, see the top of this file). Neither that wake-up nor the seek may deliver an entry
/// twice, deliver one from before the start, or lose one: the stream first returns
/// `initial`, then nothing, and after a file with `later` is moved in, exactly `expected`.
struct QuietWakeUp {
    start: Start,
    unit: &'static str,
    initial: &'static [&'static str],
    later: &'static [Spec],
    expected: &'static [&'static str],
    /// Delete the base file before the quiet wake-up: the entry the stream is at is gone.
    delete_base: bool,
}

impl QuietWakeUp {
    async fn run(self) {
        let dir = common::standard_dir("s", 6, common::FIRST_USEC);
        let mut journal = Journal::open_directory(dir.path()).unwrap();
        journal
            .add_filter(async_journal::Filter::new().unit(self.unit))
            .unwrap();
        let seek = match self.start {
            Start::Default => None,
            Start::Tail => Some(SeekTo::Tail),
            Start::Realtime(seconds) => {
                Some(SeekTo::Realtime(common::FIRST_USEC + seconds * 1_000_000))
            }
            Start::CursorOf(message) => {
                let found = Journal::open_directory(dir.path())
                    .unwrap()
                    .entries(|entry| Ok((message_of(entry)?, entry.cursor()?)))
                    .map(Result::unwrap)
                    .collect::<Vec<_>>()
                    .await;
                let (_, cursor) = found
                    .into_iter()
                    .find(|(found, _)| found == message)
                    .expect("the entry is in the base file");
                Some(SeekTo::Cursor(cursor))
            }
            Start::Monotonic(seconds) => Some(SeekTo::Monotonic {
                boot_id: common::boot_id(common::STANDARD_BOOT),
                usec: (1 + seconds) * 1_000_000,
            }),
        };
        if let Some(seek) = seek {
            journal.seek(seek).unwrap();
        }
        let mut stream = journal.follow(message_of);
        assert_eq!(
            take(&mut stream, self.initial.len()).await,
            common::msgs(self.initial)
        );
        assert!(is_pending(&mut stream, Duration::from_millis(300)).await);

        if self.delete_base {
            std::fs::remove_file(dir.path().join("test.journal")).unwrap();
        }
        let other = if self.unit == "a.service" {
            "b.service"
        } else {
            "a.service"
        };
        common::move_into(
            &entry_file(&[("noise", other, 1000)]),
            dir.path(),
            "noise.journal",
        );
        assert!(
            is_pending(&mut stream, Duration::from_millis(500)).await,
            "the wake-up that found nothing delivered an entry"
        );

        common::move_into(&entry_file(self.later), dir.path(), "later.journal");
        assert_eq!(
            take(&mut stream, self.expected.len()).await,
            common::msgs(self.expected)
        );
        assert!(
            is_pending(&mut stream, Duration::from_millis(300)).await,
            "an entry arrived twice or from before the start"
        );
    }
}

/// The entries of the file that is moved in last: one before second 100, and one after.
const OLD_AND_NEW: &[Spec] = &[("old-0", "b.service", 50), ("new-0", "b.service", 2000)];
const NEW_B: &[Spec] = &[("new-0", "b.service", 2000)];

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn a_quiet_wake_up_repeats_nothing_after_entries_read_from_the_head() {
    QuietWakeUp {
        start: Start::Default,
        unit: "b.service",
        initial: &["s-1", "s-3", "s-5"],
        later: NEW_B,
        expected: &["new-0"],
        delete_base: false,
    }
    .run()
    .await;
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn a_quiet_wake_up_repeats_nothing_after_entries_read_from_a_realtime() {
    QuietWakeUp {
        start: Start::Realtime(3),
        unit: "b.service",
        initial: &["s-3", "s-5"],
        later: NEW_B,
        expected: &["new-0"],
        delete_base: false,
    }
    .run()
    .await;
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn a_quiet_wake_up_repeats_nothing_after_entries_read_from_a_cursor() {
    QuietWakeUp {
        start: Start::CursorOf("s-3"),
        unit: "b.service",
        initial: &["s-3", "s-5"],
        later: NEW_B,
        expected: &["new-0"],
        delete_base: false,
    }
    .run()
    .await;
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn a_quiet_wake_up_repeats_nothing_after_entries_read_from_a_monotonic_time() {
    QuietWakeUp {
        start: Start::Monotonic(3),
        unit: "b.service",
        initial: &["s-3", "s-5"],
        later: NEW_B,
        expected: &["new-0"],
        delete_base: false,
    }
    .run()
    .await;
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn a_quiet_wake_up_after_a_tail_seek_does_not_return_the_entry_the_seek_stopped_at() {
    // The last matching entry at the start is s-5: it must not be delivered by the re-seek.
    QuietWakeUp {
        start: Start::Tail,
        unit: "b.service",
        initial: &[],
        later: NEW_B,
        expected: &["new-0"],
        delete_base: false,
    }
    .run()
    .await;
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn a_quiet_wake_up_before_any_entry_keeps_the_realtime_start() {
    // Nothing is delivered before the wake-up: the re-seek repeats the seek to second 100,
    // so `old-0` (second 50) stays out and the entries of the base file are not read again.
    QuietWakeUp {
        start: Start::Realtime(100),
        unit: "b.service",
        initial: &[],
        later: OLD_AND_NEW,
        expected: &["new-0"],
        delete_base: false,
    }
    .run()
    .await;
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn a_quiet_wake_up_before_any_entry_keeps_a_monotonic_start_past_the_end_of_the_boot() {
    // The seek is "right after s-5", the boot's last entry, which the filter excludes.
    QuietWakeUp {
        start: Start::Monotonic(100),
        unit: "a.service",
        initial: &[],
        later: &[("new-0", "a.service", 2000)],
        expected: &["new-0"],
        delete_base: false,
    }
    .run()
    .await;
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn a_quiet_wake_up_before_any_entry_keeps_the_head_start() {
    QuietWakeUp {
        start: Start::Default,
        unit: "c.service",
        initial: &[],
        later: &[("c-0", "c.service", 1500), ("c-1", "c.service", 1501)],
        expected: &["c-0", "c-1"],
        delete_base: false,
    }
    .run()
    .await;
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn a_quiet_wake_up_after_the_last_entry_read_was_deleted_neither_fails_nor_repeats() {
    // The re-seek goes to the cursor of s-5, whose file no longer exists.
    QuietWakeUp {
        start: Start::Default,
        unit: "b.service",
        initial: &["s-1", "s-3", "s-5"],
        later: NEW_B,
        expected: &["new-0"],
        delete_base: true,
    }
    .run()
    .await;
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn an_entry_libsystemd_holds_back_is_delivered_after_the_next_wake_up() {
    // Makes the state of the libsystemd race (DESIGN.md 6.19) on purpose, so that this
    // regression test does not depend on timing. The race: with a match set, a reader looks
    // at the file after journald has counted the newest entry in the file's header but
    // before it has linked the entry into the entry list of the data `_SYSTEMD_UNIT=...`. The
    // reader finds no matching entry, remembers the header's entry count, and returns "no
    // more entries" for as long as that count does not change.
    //
    // Here the file is made as it is in that moment: the count of the data object
    // `_SYSTEMD_UNIT=b.service` is one too low, so its last entry (s-5) is not reachable
    // through the match. The stream reads s-1 and s-3 and finds nothing more. Then the count
    // is put right, in place, as journald does a moment later, which wakes the stream.
    // Without the re-seek it would return nothing, as libsystemd's cache says nothing
    // changed; with it, it returns s-5.
    use std::os::unix::fs::FileExt;

    let dir = common::standard_dir("s", 6, common::FIRST_USEC);
    let path = dir.path().join("test.journal");
    let file = common::Corrupt::from_file(&path);
    let count_at = file.data_object_n_entries_offset(b"_SYSTEMD_UNIT=b.service");
    let count = file.u64_at(count_at);
    assert_eq!(count, 3, "the data object of b.service has 3 entries");
    let writer = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    writer
        .write_all_at(&(count - 1).to_le_bytes(), count_at as u64)
        .unwrap();

    let mut journal = Journal::open_directory(dir.path()).unwrap();
    journal
        .add_filter(async_journal::Filter::new().unit("b.service"))
        .unwrap();
    let mut stream = journal.follow(message_of);
    assert_eq!(take(&mut stream, 2).await, common::msgs(&["s-1", "s-3"]));
    assert!(is_pending(&mut stream, Duration::from_millis(300)).await);

    writer
        .write_all_at(&count.to_le_bytes(), count_at as u64)
        .unwrap();
    assert_eq!(take(&mut stream, 1).await, common::msgs(&["s-5"]));
    assert!(is_pending(&mut stream, Duration::from_millis(300)).await);
}
