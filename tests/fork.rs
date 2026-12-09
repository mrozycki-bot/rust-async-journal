//! A journal used in a forked child process (PLAN.md 5.8, DESIGN.md 6.15): libsystemd
//! returns `-ECHILD` from every call on a handle that was opened by another process, which
//! the library passes on as an error, and the error rule (A10) then ends the streams.

// This is the one test file that calls `fork()`, `waitpid()` and `_exit()`, which are
// `unsafe` functions of the libc crate: there is no safe way to fork in Rust's standard
// library, and the point of the test is what happens in the child. Every `unsafe` block
// below says why it is sound.
#![allow(unsafe_code)]

#[macro_use]
mod common;

use std::mem::ManuallyDrop;
use std::pin::Pin;
use std::task::{Context, Poll};

use async_journal::{Error, Journal, SeekTo};
use common::{message_of, run_child, standard_dir, standard_where, FIRST_USEC};
use futures::{Stream, StreamExt};

fn echild(call: &'static str) -> Error {
    Error::Sys {
        call,
        errno: libc::ECHILD,
    }
}

/// What the forked child checks. It returns 0 if everything was as expected, or the number
/// of the check that failed, so the parent can tell which. It does not panic and does not
/// print: after `fork()` only the calling thread exists in the child. The journals are
/// kept in `ManuallyDrop`, so nothing is dropped (closed) in the child.
fn checks_in_the_child(seek: Journal, entries: Journal, follow: Journal) -> i32 {
    let mut seek = ManuallyDrop::new(seek);
    if seek.seek(SeekTo::Head) != Err(echild("sd_journal_seek_head")) {
        return 1;
    }

    // A waker that does nothing: the streams are not expected to wait.
    let waker = futures::task::noop_waker();
    let mut cx = Context::from_waker(&waker);

    // `Err(ECHILD)`, `Err(ECHILD)`, then the end.
    let mut stream = ManuallyDrop::new(entries.entries(|_| Ok(())));
    for check in [2, 3] {
        match Pin::new(&mut *stream).poll_next(&mut cx) {
            Poll::Ready(Some(Err(error))) if error == echild("sd_journal_next") => {}
            _ => return check,
        }
    }
    if !matches!(Pin::new(&mut *stream).poll_next(&mut cx), Poll::Ready(None)) {
        return 4;
    }

    // The same for `follow()`: the error comes from `sd_journal_next`, before it would
    // have to wait, so it needs no Tokio runtime.
    let mut stream = ManuallyDrop::new(follow.follow(|_| Ok(())));
    for check in [5, 6] {
        match Pin::new(&mut *stream).poll_next(&mut cx) {
            Poll::Ready(Some(Err(error))) if error == echild("sd_journal_next") => {}
            _ => return check,
        }
    }
    if !matches!(Pin::new(&mut *stream).poll_next(&mut cx), Poll::Ready(None)) {
        return 7;
    }
    0
}

/// Runs in a child process of the test below, so the process has few threads when it forks
/// (`run_child` starts it with one test thread).
#[test]
fn child_process_forks_and_uses_the_journals_in_the_grandchild() {
    child_only!();
    let dir = standard_dir("fork", 3, FIRST_USEC);
    let open = || Journal::open_directory(dir.path()).unwrap();
    let (seek, entries, follow) = (open(), open(), open());

    // SAFETY: `fork` has no preconditions. The grandchild runs `checks_in_the_child`, which
    // makes no allocation of its own that matters (glibc's allocator is safe to use in the
    // child of `fork`) and takes no lock that another thread could hold, then leaves
    // through `_exit`, so no destructor or atexit handler runs in the child.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork failed: {}", std::io::Error::last_os_error());
    if pid == 0 {
        let code = checks_in_the_child(seek, entries, follow);
        // SAFETY: `_exit` ends the process at once and is always sound to call.
        unsafe { libc::_exit(code) }
    }

    let mut status = 0;
    // SAFETY: `pid` is the child just forked, and `status` is a valid, writable int.
    let waited = unsafe { libc::waitpid(pid, &mut status, 0) };
    assert_eq!(waited, pid, "waitpid: {}", std::io::Error::last_os_error());
    assert!(
        libc::WIFEXITED(status),
        "the forked child was killed by signal {}",
        libc::WTERMSIG(status)
    );
    assert_eq!(
        libc::WEXITSTATUS(status),
        0,
        "check number {} failed in the forked child (see checks_in_the_child)",
        libc::WEXITSTATUS(status)
    );

    // The parent's handles are unaffected by what the child did (DESIGN.md 6.15).
    let mut seek = seek;
    seek.seek(SeekTo::Head).unwrap();
    for journal in [seek, entries] {
        // An `entries()` stream over a folder of files never waits, so it needs no timeout.
        let read = futures::executor::block_on(journal.entries(message_of).collect::<Vec<_>>());
        let read: Vec<String> = read.into_iter().map(Result::unwrap).collect();
        assert_eq!(read, standard_where("fork", 3, |_| true));
    }
    drop(follow);
}

#[test]
#[ignore = "needs the test container; run just test"]
fn a_forked_child_gets_echild_from_every_call_and_its_streams_end() {
    let output = run_child(
        "child_process_forks_and_uses_the_journals_in_the_grandchild",
        &[],
        None,
    );
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
