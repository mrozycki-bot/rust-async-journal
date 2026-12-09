//! The journal watch used by `follow()`: tokio's `AsyncFd` over a duplicate of
//! libsystemd's inotify fd (PLAN.md A9).

use std::ffi::c_int;
use std::os::fd::OwnedFd;
use std::task::{Context, Poll};

use tokio::io::unix::AsyncFd;
use tokio::io::Interest;

use super::{Process, RawJournal};
use crate::error::{Error, Result};

/// Wakes a task when libsystemd's inotify fd has something to read.
///
/// What is registered with the Tokio reactor is a duplicate of the journal's fd, which the
/// `AsyncFd` owns. Tokio requires that a registered fd stays open until the `AsyncFd` is
/// dropped; with a duplicate that holds by construction, whatever order the `Journal` and
/// the watch are dropped in. Both fds refer to the same inotify instance, so
/// `sd_journal_process` drains the queue that this watch reports on.
#[derive(Debug)]
pub struct JournalWatch {
    fd: AsyncFd<OwnedFd>,
}

impl JournalWatch {
    /// Registers a duplicate of `journal`'s fd with the Tokio reactor of the current
    /// runtime.
    ///
    /// Without a Tokio runtime this is an `InvalidArgument` error instead of a panic.
    /// A runtime built without `enable_io()` cannot be detected without panicking; that
    /// requirement is documented on `follow()`.
    pub fn new(journal: &mut RawJournal) -> Result<Self> {
        if tokio::runtime::Handle::try_current().is_err() {
            return Err(Error::invalid_argument(
                "runtime",
                "follow() needs a Tokio runtime with the IO driver enabled",
            ));
        }
        require_readable(journal.events()?)?;
        let duplicate = journal
            .fd()?
            .try_clone_to_owned()
            .map_err(|error| io_error("dup", &error))?;
        // SAFETY: tokio requires that the fd stays open, and refers to the same open file
        // description, until the `AsyncFd` is dropped. `duplicate` is an `OwnedFd` that
        // the `AsyncFd` takes ownership of, and nothing else can close it.
        let fd = unsafe { AsyncFd::register_with_interest(duplicate, Interest::READABLE) }
            .map_err(|error| {
                let (_unregistered_fd, cause) = error.into_parts();
                io_error("AsyncFd::register_with_interest", &cause)
            })?;
        Ok(JournalWatch { fd })
    }

    /// Polls for readiness of the fd. When it is ready, calls `sd_journal_process` on
    /// `journal`, then clears the readiness, and returns what the call found.
    ///
    /// `journal` must be the journal this watch was made from: the duplicate and the
    /// journal's own fd are the same inotify instance only for that journal. Clearing the
    /// readiness only clears what was seen before the call, so an event that arrives after
    /// `sd_journal_process` has drained the queue wakes the task again.
    pub fn poll_wait(
        &self,
        journal: &mut RawJournal,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Process>> {
        let mut guard = match self.fd.poll_read_ready(cx) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(Ok(guard)) => guard,
            // Known test gap (accepted by the owner): no
            // integration test makes `poll_read_ready` fail, because nothing can make the
            // reactor fail on demand. The rule of A10 that handles this error (and an error
            // from `process` below) is tested with other errors, and creating the watch
            // without a runtime is tested through `tests/coop.rs`.
            Poll::Ready(Err(error)) => {
                return Poll::Ready(Err(io_error("AsyncFd::poll_read_ready", &error)))
            }
        };
        // Known test gap (same decision): no test makes `sd_journal_process` fail on a
        // journal that is otherwise working, because libsystemd gives no way to provoke
        // it. A failure goes through the error rule of A10 like any read error.
        let result = journal.process();
        guard.clear_ready();
        Poll::Ready(result)
    }
}

/// Checks the event mask that `sd_journal_get_events` reports: the watch waits for the fd to
/// become readable, so `POLLIN` must be in it (libsystemd reports exactly `POLLIN`).
pub(super) fn require_readable(events: c_int) -> Result<()> {
    if events & c_int::from(libc::POLLIN) == 0 {
        return Err(Error::sys("sd_journal_get_events", libc::EINVAL));
    }
    Ok(())
}

/// An I/O error from tokio or the standard library, as an `Error`.
fn io_error(call: &'static str, error: &std::io::Error) -> Error {
    Error::sys(call, error.raw_os_error().unwrap_or(libc::EIO))
}
