//! Cooperative scheduling and running without Tokio (PLAN.md 5.7).

#[macro_use]
mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use async_journal::{Error, Journal};
use common::{message_of, standard_dir, standard_where, with_long_timeout, FIRST_USEC};
use futures::stream::FusedStream;
use futures::{FutureExt, StreamExt};

const COUNT: u64 = 1_000;

/// Reads `dir` in a task, and returns how many entries it had read the first time it saw
/// `flag` set (`None`: never), and the total.
async fn read_and_watch(
    dir: std::path::PathBuf,
    flag: Arc<AtomicBool>,
    unconstrained: bool,
) -> (Option<u64>, u64) {
    let read = async move {
        let mut stream = Journal::open_directory(dir).unwrap().entries(|_| Ok(()));
        let mut count = 0_u64;
        let mut seen_at = None;
        while let Some(item) = stream.next().await {
            item.unwrap();
            count += 1;
            if seen_at.is_none() && flag.load(Ordering::SeqCst) {
                seen_at = Some(count);
            }
        }
        (seen_at, count)
    };
    if unconstrained {
        tokio::task::unconstrained(read).await
    } else {
        read.await
    }
}

/// Runs the reader and a second task that sets a flag, on the one thread of a
/// current-thread runtime. The reader is spawned first, so it runs first.
async fn run_reader_and_setter(unconstrained: bool) -> (Option<u64>, u64) {
    let dir = standard_dir("coop", COUNT, FIRST_USEC);
    let flag = Arc::new(AtomicBool::new(false));
    let reader = tokio::spawn(read_and_watch(
        dir.path().to_owned(),
        Arc::clone(&flag),
        unconstrained,
    ));
    let setter = tokio::spawn(async move { flag.store(true, Ordering::SeqCst) });
    setter.await.unwrap();
    with_long_timeout(reader).await.unwrap()
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs the test container; run just test"]
async fn a_long_read_lets_other_tasks_run() {
    let (seen_at, total) = run_reader_and_setter(false).await;
    assert_eq!(total, COUNT);
    let seen_at = seen_at.expect("the reader saw the flag while it was still reading");
    assert!(
        seen_at < COUNT,
        "the flag was seen after {seen_at} of {COUNT} entries"
    );
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs the test container; run just test"]
async fn the_same_read_without_the_budget_runs_to_the_end_first() {
    // The control: inside `unconstrained` the stream never yields, so the other task runs
    // only after all entries were read. This shows the yielding above comes from the library.
    let (seen_at, total) = run_reader_and_setter(true).await;
    assert_eq!(total, COUNT);
    assert_eq!(
        seen_at, None,
        "the flag was set while the unconstrained read was running"
    );
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "needs the test container; run just test"]
async fn dropping_a_next_that_is_pending_because_of_the_budget_loses_no_entry() {
    // Cancel-safety under coop (PLAN.md 5.7): `now_or_never` polls once; when the budget is
    // used up the future is pending and is dropped, and `yield_now` gives a fresh budget.
    let dir = standard_dir("cancel", COUNT, FIRST_USEC);
    let path = dir.path().to_owned();
    let task = tokio::spawn(async move {
        let mut stream = Journal::open_directory(path).unwrap().entries(message_of);
        let mut read = Vec::new();
        let mut dropped_pending = 0_u32;
        loop {
            match stream.next().now_or_never() {
                Some(Some(item)) => read.push(item.unwrap()),
                Some(None) => break,
                None => {
                    dropped_pending += 1;
                    tokio::task::yield_now().await;
                }
            }
        }
        (read, dropped_pending)
    });
    let (read, dropped_pending) = with_long_timeout(task).await.unwrap();
    assert!(dropped_pending >= 1, "the budget never ran out");
    assert_eq!(read, standard_where("cancel", COUNT, |_| true));
}

#[test]
#[ignore = "needs the test container; run just test"]
fn a_stream_is_read_completely_by_an_executor_that_is_not_tokio() {
    // No Tokio runtime exists in this test (PLAN.md A5): `entries()` needs none.
    assert!(tokio::runtime::Handle::try_current().is_err());
    let dir = standard_dir("block-on", 300, FIRST_USEC);
    let stream = Journal::open_directory(dir.path())
        .unwrap()
        .entries(message_of);
    let read: Vec<_> = futures::executor::block_on(stream.collect::<Vec<_>>());
    let read: Vec<String> = read.into_iter().map(Result::unwrap).collect();
    assert_eq!(read, standard_where("block-on", 300, |_| true));
}

#[test]
fn follow_polled_without_a_tokio_runtime_gives_two_errors_and_ends() {
    // PLAN.md A5 and A10, on an empty folder: the stream has to wait at once, which needs
    // the reactor of a Tokio runtime. With none, it yields `InvalidArgument` instead of
    // panicking, and the error rule ends it after the second one.
    assert!(tokio::runtime::Handle::try_current().is_err());
    let dir = tempfile::tempdir().unwrap();
    let mut stream = Journal::open_directory(dir.path())
        .unwrap()
        .follow(message_of);
    futures::executor::block_on(async {
        for poll in 1..=2 {
            let item = stream.next().await;
            assert!(!stream.is_terminated() || poll == 2, "after error {poll}");
            match item {
                Some(Err(Error::InvalidArgument {
                    what: "runtime", ..
                })) => {}
                other => panic!("poll {poll}: {other:?}"),
            }
        }
        assert!(stream.is_terminated());
        assert!(stream.next().await.is_none());
        assert!(stream.next().await.is_none());
    });
}

#[test]
#[ignore = "needs the test container; run just test"]
fn follow_without_a_tokio_runtime_still_returns_the_entries_that_are_there() {
    // It only needs the reactor when it has to wait: a backlog is read by any executor.
    let dir = standard_dir("backlog", 5, FIRST_USEC);
    let mut stream = Journal::open_directory(dir.path())
        .unwrap()
        .follow(message_of);
    let first_five: Vec<_> = futures::executor::block_on(async {
        let mut out = Vec::new();
        for _ in 0..5 {
            out.push(stream.next().await.unwrap().unwrap());
        }
        out
    });
    assert_eq!(first_five, standard_where("backlog", 5, |_| true));
    // The sixth poll has to wait, and there is no runtime to wait in.
    let sixth = futures::executor::block_on(stream.next());
    assert!(
        matches!(
            sixth,
            Some(Err(Error::InvalidArgument {
                what: "runtime",
                ..
            }))
        ),
        "{sixth:?}"
    );
}
