//! Reading while journald rotates its files (PLAN.md 5.10). Every test has a journald
//! namespace of its own (`rot1`, `rot2`, `rot3`), because each one rotates or deletes files,
//! and tests of one binary run at the same time.
//!
//! `follow_reads_every_entry_in_order_through_twenty_rotations` reads while journald writes
//! and rotates, as PLAN.md 5.10 words it. That includes the final append of every batch, when
//! libsystemd can hold the last entry back (a match is set, as here) until something else is
//! appended to the file (DESIGN.md 6.19); `Follow` works around that, and this test is exposed
//! to it by chance (`an_entry_libsystemd_holds_back_...` in `tests/follow.rs` is the
//! deterministic regression test). The tests that rotate or delete files at definite points send a
//! batch, wait until journald has written all of it (a fresh reader sees it), and then read.

#[macro_use]
mod common;

use std::time::Duration;

use async_journal::{Journal, Namespace};
use common::{
    archived_files, is_pending, message_of, rotate, take_long, wait_until_message_is_written,
    wait_until_written, with_long_timeout, LiveWriter,
};

fn journal_of(namespace: &str, writer: &LiveWriter) -> Journal {
    let mut journal = Journal::open_system(Namespace::Named(namespace.to_owned())).unwrap();
    journal.add_filter(writer.filter()).unwrap();
    journal
}

fn numbered(tag: &str, range: std::ops::Range<u32>) -> Vec<String> {
    range.map(|i| format!("{tag}-{i}")).collect()
}

/// Rotates without blocking the runtime's threads.
async fn rotate_in_background(namespace: &'static str) {
    tokio::task::spawn_blocking(move || rotate(namespace))
        .await
        .unwrap();
}

/// Sends the entries `<tag>-<i>` for the `i` in `range`.
fn send(writer: &LiveWriter, tag: &str, range: std::ops::Range<u32>) {
    for i in range {
        writer.send_message(&format!("{tag}-{i}"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the test container; run just test"]
async fn follow_reads_every_entry_in_order_through_twenty_rotations() {
    const COUNT: u32 = 2_000;
    let writer = LiveWriter::new(Some("rot1"));
    let mut stream = journal_of("rot1", &writer).follow(message_of);
    let reader = tokio::spawn(async move {
        let read = take_long(&mut stream, COUNT as usize).await;
        // Nothing more follows: no entry twice.
        let more = is_pending(&mut stream, Duration::from_millis(300)).await;
        (read, more)
    });

    let archived_before = archived_files("rot1");
    // The stream reads while the entries are sent and the files rotated.
    for i in 0..COUNT {
        writer.send_message(&format!("rot-{i}"));
        if i % 100 == 99 {
            rotate_in_background("rot1").await;
        }
    }
    let (read, nothing_more) = reader.await.unwrap();
    assert_eq!(read, numbered("rot", 0..COUNT));
    assert!(nothing_more, "an entry arrived after the last one");

    // The premise: the 20 rotations made at least 20 new archived files (`rotate` waits for
    // each one), so the stream crossed that many files. Not exactly 20: journald also
    // rotates by itself when the clock jumps backwards ("Time jumped backwards, rotating." in
    // its log), which the virtual machine under Docker does now and then (found with a
    // debug-level journald log; for-owner-review.md, note 62). Such a rotation is one more
    // file for the stream to cross, and changes nothing else.
    let created: Vec<_> = archived_files("rot1")
        .into_iter()
        .filter(|file| !archived_before.contains(file))
        .collect();
    assert!(
        created.len() >= 20,
        "archived files created by the rotations: {created:#?}"
    );
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn entries_from_the_head_come_from_the_archived_and_the_active_files() {
    const BATCH: u32 = 50;
    let writer = LiveWriter::new(Some("rot2"));
    let open = || journal_of("rot2", &writer);
    // Four batches, each one written completely (journald has put it in the active file)
    // before the rotation that archives it, so the entries are spread over three archived
    // files and the active one.
    for batch in 0..4 {
        send(&writer, "spread", batch * BATCH..(batch + 1) * BATCH);
        wait_until_written(open, ((batch + 1) * BATCH) as usize).await;
        if batch < 3 {
            with_long_timeout(rotate_in_background("rot2")).await;
        }
    }
    let all = wait_until_written(open, (4 * BATCH) as usize).await;
    assert_eq!(all, numbered("spread", 0..4 * BATCH));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the test container; run just test"]
async fn deleting_archived_files_while_following_does_not_stop_the_stream() {
    const BATCH: u32 = 20;
    let writer = LiveWriter::new(Some("rot3"));
    let open = || journal_of("rot3", &writer);
    let mut stream = open().follow(message_of);
    let last = |tag: &str| format!("{tag}-{}", BATCH - 1);

    // The entries of the archived files that are read before the files are deleted.
    send(&writer, "before", 0..BATCH);
    wait_until_message_is_written(open, &last("before")).await;
    assert_eq!(
        take_long(&mut stream, BATCH as usize).await,
        numbered("before", 0..BATCH)
    );
    rotate_in_background("rot3").await;
    send(&writer, "archived", 0..BATCH);
    wait_until_message_is_written(open, &last("archived")).await;
    assert_eq!(
        take_long(&mut stream, BATCH as usize).await,
        numbered("archived", 0..BATCH)
    );
    delete_archived_files();
    // Entries written afterwards still arrive, in order, once each.
    send(&writer, "after", 0..BATCH);
    wait_until_message_is_written(open, &last("after")).await;
    assert_eq!(
        take_long(&mut stream, BATCH as usize).await,
        numbered("after", 0..BATCH)
    );

    // Deleted before the stream has read what is in them: what was in the deleted files may
    // be lost (libsystemd learns of the deletion when the stream next waits), but nothing
    // else is: no error, no entry twice or out of order, and everything written afterwards
    // arrives.
    send(&writer, "lost", 0..BATCH);
    wait_until_message_is_written(open, &last("lost")).await;
    rotate_in_background("rot3").await;
    delete_archived_files();
    send(&writer, "later", 0..BATCH);
    wait_until_message_is_written(open, &last("later")).await;
    let mut read = Vec::new();
    with_long_timeout(async {
        use futures::StreamExt;
        while !read.contains(&last("later")) {
            read.push(stream.next().await.expect("the stream ended").unwrap());
        }
    })
    .await;
    let expected: Vec<String> = numbered("lost", 0..BATCH)
        .into_iter()
        .chain(numbered("later", 0..BATCH))
        .collect();
    let mut remaining = expected.iter();
    for message in &read {
        assert!(
            remaining.any(|expected| expected == message),
            "{message} is twice or out of order in {read:?}"
        );
    }
    assert!(
        numbered("later", 0..BATCH)
            .iter()
            .all(|message| read.contains(message)),
        "an entry written after the deletion is missing from {read:?}"
    );
    assert!(is_pending(&mut stream, Duration::from_millis(300)).await);
}

/// Deletes every archived file of the namespace `rot3`.
fn delete_archived_files() {
    let files = archived_files("rot3");
    assert!(!files.is_empty(), "there is nothing to delete");
    for file in files {
        std::fs::remove_file(&file).unwrap_or_else(|error| panic!("{}: {error}", file.display()));
    }
}
