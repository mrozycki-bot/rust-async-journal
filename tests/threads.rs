//! Streams that are moved between threads (PLAN.md 5.8). The fork case is in
//! `tests/fork.rs`, because it needs `unsafe`.

#[macro_use]
mod common;

use std::time::Duration;

use async_journal::Journal;
use common::{
    is_pending, later_standard, message_of, move_into, msgs, standard_dir, standard_where, take,
    FIRST_USEC,
};

const NEW: [&str; 4] = ["new-0", "new-1", "new-2", "new-3"];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the test container; run just test"]
async fn a_follow_stream_moved_into_spawn_on_a_multi_thread_runtime_works() {
    let dir = standard_dir("thr", 5, FIRST_USEC);
    let stream = Journal::open_directory(dir.path())
        .unwrap()
        .follow(message_of);
    // The task reads what is there, waits (so its watch is made on a worker thread), and then
    // reads what is moved in.
    let task = tokio::spawn(async move {
        let mut stream = stream;
        take(&mut stream, 9).await
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    move_into(&later_standard("new", 4), dir.path(), "late.journal");
    let read = task.await.unwrap();
    let mut expected = standard_where("thr", 5, |_| true);
    expected.extend(msgs(&NEW));
    assert_eq!(read, expected);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the test container; run just test"]
async fn a_follow_stream_can_be_polled_on_one_thread_and_then_on_another() {
    let dir = standard_dir("hop", 3, FIRST_USEC);
    let mut stream = Journal::open_directory(dir.path())
        .unwrap()
        .follow(message_of);
    // First leg: a runtime worker reads the backlog and starts waiting, so the watch exists.
    let first_leg = tokio::spawn(async move {
        let read = take(&mut stream, 3).await;
        assert!(is_pending(&mut stream, Duration::from_millis(100)).await);
        (stream, read)
    });
    let (mut stream, read) = first_leg.await.unwrap();
    assert_eq!(read, standard_where("hop", 3, |_| true));

    // Second leg: a plain OS thread drives the same stream through the runtime's handle.
    move_into(&later_standard("new", 4), dir.path(), "late.journal");
    let handle = tokio::runtime::Handle::current();
    let second_leg = std::thread::spawn(move || handle.block_on(take(&mut stream, 4)));
    let read = tokio::task::spawn_blocking(move || second_leg.join().unwrap())
        .await
        .unwrap();
    assert_eq!(read, msgs(&NEW));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the test container; run just test"]
async fn an_entries_stream_moved_into_spawn_reads_the_whole_fixture() {
    let dir = standard_dir("ent", 50, FIRST_USEC);
    let stream = Journal::open_directory(dir.path())
        .unwrap()
        .entries(message_of);
    let read = tokio::spawn(async move {
        use futures::StreamExt;
        stream.map(Result::unwrap).collect::<Vec<_>>().await
    })
    .await
    .unwrap();
    assert_eq!(read, standard_where("ent", 50, |_| true));
}
