//! `Journal` and `Namespace`: opening a journal, filters and seeks (DESIGN.md section 3).

use std::ffi::{c_int, CStr, CString};
use std::fmt;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use crate::entry::EntryRef;
use crate::error::{Error, Result};
use crate::filter::Filter;
use crate::seek::{BootId, SeekTo};
use crate::stream::{Entries, Follow};
use crate::sys::{self, RawJournal};

/// Which journald instances [`Journal::open_system`] reads.
///
/// A name given to [`Named`](Namespace::Named) or
/// [`NamedAndDefault`](Namespace::NamedAndDefault) that can never be a namespace (empty,
/// `.`, `..`, or containing `/` or a NUL byte) makes `open_system` return
/// `Err(InvalidArgument)`. Any other name is passed to libsystemd; a namespace that does
/// not exist opens without an error and returns no entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Namespace {
    /// The default journal.
    Default,
    /// Only this namespace (the journald instance `systemd-journald@NAME`).
    Named(String),
    /// This namespace plus the default one (`SD_JOURNAL_INCLUDE_DEFAULT_NAMESPACE`).
    NamedAndDefault(String),
    /// Every namespace (`SD_JOURNAL_ALL_NAMESPACES`).
    All,
}

/// A namespace name as a C string, or `InvalidArgument` if it can never be a namespace:
/// empty, `.`, `..`, or containing `/` or a NUL byte (DESIGN.md 6.7).
fn namespace_name(name: &str) -> Result<CString> {
    let reject = |reason| Err(Error::invalid_argument("namespace", reason));
    if name.is_empty() {
        return reject("is empty");
    }
    if name == "." || name == ".." {
        return reject("is . or ..");
    }
    if name.contains('/') {
        return reject("contains a slash");
    }
    CString::new(name).or_else(|_| reject("contains a NUL byte"))
}

/// The arguments of `sd_journal_open_namespace` for a [`Namespace`]: the name (`None` is a
/// null pointer) and the flags. Every variant reads only the system journal files of this
/// machine: `SD_JOURNAL_LOCAL_ONLY | SD_JOURNAL_SYSTEM`.
fn namespace_arguments(namespace: &Namespace) -> Result<(Option<CString>, c_int)> {
    let base = sys::LOCAL_ONLY | sys::SYSTEM;
    match namespace {
        Namespace::Default => Ok((None, base)),
        Namespace::Named(name) => Ok((Some(namespace_name(name)?), base)),
        Namespace::NamedAndDefault(name) => Ok((
            Some(namespace_name(name)?),
            base | sys::INCLUDE_DEFAULT_NAMESPACE,
        )),
        Namespace::All => Ok((None, base | sys::ALL_NAMESPACES)),
    }
}

/// What a stream still has to do before it reads the first entry (PLAN.md A2 and A12).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingSeek {
    /// Nothing: libsystemd is already positioned.
    Nothing,
    /// `seek(Tail)` called `sd_journal_seek_tail`; the first poll, after all filters are in
    /// place, moves to the last entry, or to the head if nothing matches yet.
    Tail,
    /// `seek(Monotonic)` only recorded the request; the first poll resolves it to an exact
    /// entry (DESIGN.md 4.3a).
    Monotonic { boot_id: BootId, usec: u64 },
}

/// What looking up a monotonic time found (DESIGN.md 4.3a, steps 1 to 3).
enum MonotonicTarget {
    /// The first entry of the boot at or after the time, by its cursor.
    At(CString),
    /// No entry is left in the boot: the target is just after the boot's last entry, by its
    /// cursor.
    After(CString),
    /// The boot has no entries at all: continue as for `SeekTo::Tail`.
    BootWithoutEntries,
}

/// Where a [`Follow`] stream seeks to when it re-seeks after a wake-up that found nothing
/// (the workaround for a libsystemd race, documented on [`Journal::follow`]). Every value
/// restores the position the stream is at, without delivering an entry twice or losing one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Resume {
    /// Nothing has been delivered or skipped yet, and the stream started at the head
    /// (`SeekTo::Head`, no seek, or a tail seek that found no entry): seek to the head again.
    Head,
    /// Nothing has been delivered yet, and the stream started at this realtime.
    Realtime(u64),
    /// Nothing has been delivered yet, and the stream started at the entry with this cursor,
    /// which is delivered first if it exists.
    At(CString),
    /// Continue after the entry with this cursor: it has been delivered (or, for a tail seek,
    /// is the last entry that existed at the start and must not be). After the re-seek, that
    /// entry is read first if it is still there, and skipped.
    After(CString),
}

/// What finishing the pending seek achieved (PLAN.md 2.4, step 2).
#[derive(Debug)]
pub(crate) struct Started {
    /// The journal is positioned on an entry that has not been delivered yet, which the
    /// caller must deliver before calling `next`.
    pub(crate) positioned: bool,
    /// Where a re-seek has to go as long as nothing is delivered.
    pub(crate) resume: Resume,
}

/// An open journal: the live system journal, or a directory of backup journal files.
///
/// [`entries`](Journal::entries) turns it into a stream that ends at the current end of the
/// journal's data, and [`follow`](Journal::follow) into one that waits for more. A `Journal`
/// is `Send` but not `Sync`: libsystemd allows a handle to be used from any thread, one
/// thread at a time.
///
/// # Access to the journal
///
/// The library does not check or obtain access to the journal; that is the responsibility
/// of the application and whoever runs it. [`open_system`](Journal::open_system) reads only
/// the system journal files. Without root, or membership in the `systemd-journal` (or
/// `adm`) group, it still succeeds, with no error, but returns **no entries at all**, not
/// even the calling user's own: those are in the user's own journal file, which the system
/// journal does not include. With the `systemd-journal` group it returns the system
/// journal's entries, but still not entries from per-user journal files.
///
/// # File descriptors
///
/// Each `Journal` owns one inotify instance (libsystemd's `sd_journal_get_fd` is called
/// when it is opened), also when only `entries()` is used. Linux limits inotify instances
/// per user (`fs.inotify.max_user_instances`, often 128). If the limit is reached,
/// the `open_*` functions return the error. A [`follow`](Journal::follow) stream holds one
/// more file descriptor, a duplicate of that one, once it has had to wait.
///
/// # Damaged files
///
/// libsystemd hides some damage completely: a damaged entry is skipped, and with a filter
/// active libsystemd may stop reading a damaged file early, without any error. A damaged
/// field is an error from `field()` and `for_each_field()` on systemd 245, and looks like a
/// missing field on later versions. The library cannot report what libsystemd does not
/// report.
///
/// Two kinds of damage can kill the process, because they crash libsystemd itself, which
/// this library cannot prevent. A journal file that is truncated *while* it is being read
/// can raise `SIGBUS` (observed on systemd 245 and 261; on 255 the reader finds no more
/// entries). On systemd 245, a file whose header field `data_hash_table_size` is damaged to
/// `u64::MAX` gives `SIGSEGV` once a filter is used (255 and later do not crash). Files that
/// were already truncated when opened return no entries, without a crash. The crate
/// documentation has the details.
pub struct Journal {
    raw: RawJournal,
    /// Every match added with `add_filter`, each `NAME=value`, in order: a monotonic seek
    /// removes the matches for a moment and puts these back.
    matches: Vec<Vec<u8>>,
    pending: PendingSeek,
    /// Where `follow()` re-seeks to while nothing has been delivered, as set by the last
    /// `seek`: the head for a journal that was not seeked. A tail or monotonic seek sets it
    /// when it is finished.
    start: Resume,
    /// libsystemd's data threshold, read when the journal was opened.
    threshold: usize,
}

impl fmt::Debug for Journal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Journal")
            .field("matches", &self.matches.len())
            .field("pending_seek", &self.pending)
            .finish_non_exhaustive()
    }
}

impl Journal {
    /// Wraps a freshly opened handle. Calls `sd_journal_get_fd` right away, so the inotify
    /// watches exist before the first wait; if that fails, the handle is closed (by
    /// dropping it) and the error returned.
    fn from_raw(mut raw: RawJournal) -> Result<Self> {
        raw.fd().map(drop)?;
        let threshold = raw.data_threshold()?;
        Ok(Journal {
            raw,
            matches: Vec::new(),
            pending: PendingSeek::Nothing,
            start: Resume::Head,
            threshold,
        })
    }

    /// Opens the live journal of this machine:
    /// `sd_journal_open_namespace(…, SD_JOURNAL_LOCAL_ONLY | SD_JOURNAL_SYSTEM | <namespace flags>)`.
    ///
    /// See [`Namespace`] for which names are rejected. Opening succeeds without
    /// permission to read the journal, but then no entries are returned; see the
    /// [`Journal`] documentation.
    pub fn open_system(ns: Namespace) -> Result<Self> {
        let (name, flags) = namespace_arguments(&ns)?;
        Self::from_raw(RawJournal::open_namespace(name.as_deref(), flags)?)
    }

    /// Opens a directory of backup journal files: `sd_journal_open_directory(path, 0)`.
    ///
    /// Reads the journal files (`*.journal`, `*.journal~`) in `path` and in machine-ID
    /// subfolders, but not in namespace subfolders (`<machine-id>.<namespace>/`). To read a
    /// backed-up namespace, pass the namespace folder itself. A folder without journal
    /// files, or with only damaged ones, opens and returns no entries. A path that does not
    /// exist, is not a folder or cannot be read is an error:
    ///
    /// ```
    /// use async_journal::Journal;
    ///
    /// let error = Journal::open_directory("/this/folder/does/not/exist").unwrap_err();
    /// assert_eq!(error.errno(), Some(2)); // ENOENT
    /// ```
    ///
    /// # Example
    ///
    /// The hidden lines write a small journal file with `systemd-journal-remote`, as the
    /// integration tests do.
    ///
    // This example is `no_run` (it is compiled, never run) because it needs
    // `systemd-journal-remote`, which exists only in the test container; run by a plain
    // `cargo test --doc` elsewhere it would fail, and a doc test cannot carry the one
    // allowed `#[ignore]` reason (`tests/standards.rs`, rule 7, rejects a doc test marked
    // `ignore`). The same read is run for real by `tests/read.rs` and `tests/filter.rs`.
    /// ```no_run
    /// use async_journal::{FieldName, Filter, Journal, Priority};
    /// use futures::StreamExt;
    ///
    /// # use std::io::Write;
    /// # let dir = tempfile::tempdir().unwrap();
    /// # let mut remote = std::process::Command::new("/lib/systemd/systemd-journal-remote")
    /// #     .arg("--compress=no")
    /// #     .arg(format!("--output={}", dir.path().join("backup.journal").display()))
    /// #     .arg("-")
    /// #     .stdin(std::process::Stdio::piped())
    /// #     .stdout(std::process::Stdio::null())
    /// #     .stderr(std::process::Stdio::null())
    /// #     .spawn()
    /// #     .unwrap();
    /// # let mut export = Vec::new();
    /// # for (i, (priority, message)) in [(6, "started"), (3, "disk full"), (4, "slow"), (7, "debug")]
    /// #     .into_iter()
    /// #     .enumerate()
    /// # {
    /// #     write!(
    /// #         export,
    /// #         "__REALTIME_TIMESTAMP={}\n_BOOT_ID=0123456789abcdef0123456789abcdef\nPRIORITY={priority}\nMESSAGE={message}\n\n",
    /// #         1_000_000_000_000_000_u64 + i as u64 * 1_000_000
    /// #     )
    /// #     .unwrap();
    /// # }
    /// # remote.stdin.take().unwrap().write_all(&export).unwrap();
    /// # assert!(remote.wait().unwrap().success());
    /// let mut journal = Journal::open_directory(dir.path())?;
    /// journal.add_filter(Filter::new().priority_at_most(Priority::Warning))?;
    ///
    /// let messages = futures::executor::block_on(
    ///     journal
    ///         .entries(|entry| {
    ///             Ok(entry
    ///                 .field(FieldName::MESSAGE)?
    ///                 .map(|f| String::from_utf8_lossy(f.value()).into_owned())
    ///                 .unwrap_or_default())
    ///         })
    ///         .collect::<Vec<_>>(),
    /// );
    /// let messages: Vec<String> = messages.into_iter().collect::<Result<_, _>>()?;
    /// assert_eq!(messages, ["disk full", "slow"]);
    /// # Ok::<(), async_journal::Error>(())
    /// ```
    pub fn open_directory(path: impl AsRef<Path>) -> Result<Self> {
        let path = CString::new(path.as_ref().as_os_str().as_bytes())
            .map_err(|_| Error::invalid_argument("path", "contains a NUL byte"))?;
        Self::from_raw(RawJournal::open_directory(&path, 0)?)
    }

    /// Adds the matches of `filter`.
    ///
    /// Calling this twice combines the matches as if they were one [`Filter`]:
    /// `add_filter(unit(a))` followed by `add_filter(unit(b))` means `a OR b`.
    ///
    /// If libsystemd rejects a match (an unusual name taken from an entry, or `ENOMEM`)
    /// after earlier matches were added, `Err` is returned, the journal's filters are
    /// unspecified from then on, and the `Journal` should be dropped.
    pub fn add_filter(&mut self, filter: Filter) -> Result<()> {
        for text in filter.into_matches() {
            self.raw.add_match(&text)?;
            self.matches.push(text);
        }
        Ok(())
    }

    /// Sets where the stream starts reading. Calling it twice is the same as calling it
    /// once with the second value; it can be called before or after
    /// [`add_filter`](Journal::add_filter).
    ///
    /// [`SeekTo::Tail`] and [`SeekTo::Monotonic`] are finished when the stream is first
    /// polled, after all filters are in place. If the seek fails, the earlier position is
    /// kept.
    pub fn seek(&mut self, to: SeekTo) -> Result<()> {
        let (pending, start) = match to {
            SeekTo::Head => {
                self.raw.seek_head()?;
                (PendingSeek::Nothing, Resume::Head)
            }
            // Finished, and `start` set again, when the stream first runs.
            SeekTo::Tail => {
                self.raw.seek_tail()?;
                (PendingSeek::Tail, Resume::Head)
            }
            SeekTo::Realtime(usec) => {
                self.raw.seek_realtime_usec(usec)?;
                (PendingSeek::Nothing, Resume::Realtime(usec))
            }
            SeekTo::Monotonic { boot_id, usec } => {
                (PendingSeek::Monotonic { boot_id, usec }, Resume::Head)
            }
            SeekTo::Cursor(cursor) => {
                let cursor = CString::new(cursor)
                    .map_err(|_| Error::invalid_argument("cursor", "contains a NUL byte"))?;
                self.raw.seek_cursor(&cursor)?;
                (PendingSeek::Nothing, Resume::At(cursor))
            }
        };
        self.pending = pending;
        self.start = start;
        Ok(())
    }

    /// A stream of the entries from the current position to the current end of the
    /// journal's data, each turned into a value of your type by `f`.
    ///
    /// `f` gets a borrowed [`EntryRef`] and returns an owned value, or an error, which the
    /// stream passes on as an item. The stream ends when no more entries are available. It
    /// needs no Tokio runtime and can be polled by any executor.
    ///
    /// The stream consumes the `Journal`, so it is `'static` and can be passed to
    /// `tokio::spawn` if `f` is `Send`. It is `Unpin` whatever `f` is, and implements
    /// `FusedStream`: once it has ended it keeps returning `None`.
    ///
    /// # Errors
    ///
    /// Every error libsystemd reports is returned as an `Err` item, and the stream
    /// continues with the next entry, as long as the read position moved. If a read error
    /// happens again at the same position, with no entry in between, it is yielded and the
    /// stream ends. Errors from `f`, including failed field reads, never end the stream.
    ///
    /// # Cooperative scheduling
    ///
    /// The stream takes part in Tokio's per-task budget, so reading a large backlog does
    /// not starve other tasks on the same thread; outside a Tokio runtime this has no
    /// effect.
    pub fn entries<T, F>(self, f: F) -> Entries<F>
    where
        F: FnMut(&mut EntryRef<'_>) -> Result<T>,
    {
        Entries::new(self, f)
    }

    /// Like [`entries`](Journal::entries), but the stream never ends on its own: when no
    /// more entries are available it waits for new ones, and goes on through rotations of
    /// the journal files. Entries that are added later, to a file that is being written or
    /// by a new file that appears in the folder, arrive as they are written.
    ///
    /// It is cancel-safe in the same way: `next()` can be dropped while it waits (for
    /// example by `tokio::time::timeout`), and no entry is lost. The stream ends only when
    /// it is dropped, or, with an `Err` item, after the second of two identical read errors
    /// at the same position (see "Errors" below). `FusedStream::is_terminated` is `false`
    /// until then.
    ///
    /// Where reading starts is decided by [`seek`](Journal::seek): from the first entry if
    /// there was no `seek`, and with [`SeekTo::Tail`] from "now", meaning the end of the
    /// data at the moment of the first poll, after all filters are in place.
    ///
    /// # Runtime
    ///
    /// The stream must be polled inside a Tokio runtime that has the **IO driver and the
    /// time driver enabled**: `#[tokio::main]` and `#[tokio::test]` do that, and so does a
    /// runtime built with `enable_all()`; with the builder it needs `enable_io()` and
    /// `enable_time()`. The IO driver is needed whenever the stream has to wait. The time
    /// driver is needed only when libsystemd asks for a wake-up at a deadline, which it does
    /// only for journal files on a network file system.
    ///
    /// Polled with no Tokio runtime at all, the stream does not panic: when it first has
    /// to wait it yields `Err(`[`Error::InvalidArgument`]`)`, and ends after the second one.
    /// A runtime that was built without `enable_io()` or `enable_time()` cannot be detected
    /// without panicking inside Tokio, so that requirement can only be documented here.
    ///
    /// This example polls a `follow()` stream of an empty folder with an executor that is not
    /// Tokio: the first time the stream has to wait it gives the error twice, and then it
    /// ends, because of the error rule (see "Errors" below).
    ///
    /// ```
    /// use async_journal::{Error, Journal};
    /// use futures::stream::FusedStream;
    /// use futures::{executor::block_on, StreamExt};
    ///
    /// let dir = tempfile::tempdir().unwrap();
    /// let mut stream = Journal::open_directory(dir.path())?.follow(|entry| entry.realtime_usec());
    /// block_on(async {
    ///     for _ in 0..2 {
    ///         let item = stream.next().await;
    ///         assert!(matches!(
    ///             item,
    ///             Some(Err(Error::InvalidArgument { what: "runtime", .. }))
    ///         ));
    ///     }
    ///     assert!(stream.next().await.is_none());
    /// });
    /// assert!(stream.is_terminated());
    /// # Ok::<(), Error>(())
    /// ```
    ///
    /// # File descriptors
    ///
    /// Besides the inotify instance that every `Journal` owns (see the [`Journal`]
    /// documentation), a `follow()` stream holds one more file descriptor from the first
    /// time it has to wait: a duplicate of libsystemd's inotify fd, which it registers with
    /// Tokio's reactor. Both refer to the same inotify instance, so it does not count
    /// against `fs.inotify.max_user_instances`, but it does count against the process's
    /// limit of open files. A stream that never has to wait never creates it. It is closed
    /// when the stream is dropped.
    ///
    /// # A libsystemd race that the stream works around
    ///
    /// With a filter set, libsystemd can fail to return an entry that is already in the
    /// journal file. If a reader calls `sd_journal_next` while journald is still appending an
    /// entry, it can get "no more entries" for it, and then keeps getting that until
    /// *another* entry is appended to the same file. The entry is then returned first, so
    /// the order is kept, but on a quiet system the last entry of a burst can stay hidden for
    /// a long time. A freshly opened `Journal` sees it at once, and `sd_journal_process` does
    /// not help; without a filter it does not happen. It was seen with libsystemd 245, 255
    /// and 261, and the cause is in how libsystemd caches the number of entries of a file
    /// (DESIGN.md 6.19).
    ///
    /// The stream works around this, but only if the journal has a filter (at least one
    /// match added with [`add_filter`](Journal::add_filter)); without one the race cannot
    /// happen, and the stream does none of the following. Before it waits, it remembers the
    /// cursor of the last entry it delivered. Whenever it has been woken (the journal's fd
    /// became readable, or libsystemd's deadline passed) and `sd_journal_process` has run,
    /// and the first read then finds nothing, it seeks to that cursor, reads the entry it
    /// delivered before (and skips it, so nothing is delivered twice) and reads once more,
    /// which finds an entry that was held back. If it has delivered nothing yet, it repeats
    /// the seek that started it instead (a tail seek, or a monotonic seek that ended after
    /// the last entry of its boot, are remembered as "after that entry"). This is done at
    /// most once per wake-up, never in a loop, so an idle stream does not spin.
    ///
    /// The cost, for a stream with a filter, is one `sd_journal_get_cursor` per wait that
    /// followed at least one entry, and one seek and a read per wake-up that finds nothing.
    /// Such a stream on a busy journal is woken by every entry that other readers want,
    /// matching or not, and pays for the seek each time (libsystemd looks the position up in
    /// every journal file). A stream without a filter pays nothing.
    /// [`entries`](Journal::entries) cannot work around it, since it does not wait, so on a
    /// journal that is being written it may end before the newest entry.
    ///
    /// # Errors
    ///
    /// As for [`entries`](Journal::entries): every error libsystemd reports is an `Err`
    /// item, and the stream goes on as long as the read position moved. This includes
    /// errors from waiting (`sd_journal_process`, creating the watch) and from the seek
    /// described above. A read error that happens again at the same position, with no entry
    /// in between, is yielded and then ends the stream. Errors from `f` never end it.
    ///
    /// # Cooperative scheduling
    ///
    /// Like `entries()`, it takes part in Tokio's per-task budget.
    pub fn follow<T, F>(self, f: F) -> Follow<F>
    where
        F: FnMut(&mut EntryRef<'_>) -> Result<T>,
    {
        Follow::new(self, f)
    }

    /// The libsystemd handle, for the parts of a stream that wait for changes.
    pub(crate) fn raw_mut(&mut self) -> &mut RawJournal {
        &mut self.raw
    }

    /// An `EntryRef` for the entry libsystemd is positioned on.
    pub(crate) fn entry(&mut self) -> EntryRef<'_> {
        EntryRef::new(&mut self.raw, self.threshold)
    }

    /// `sd_journal_next`.
    pub(crate) fn next(&mut self) -> Result<bool> {
        self.raw.next()
    }

    /// The read position, for the error rule (DESIGN.md D12): the cursor of the current
    /// entry, or `None` if there is no current entry or it cannot be read.
    pub(crate) fn position(&self) -> Option<CString> {
        self.raw.cursor().ok()
    }

    /// The cursor of the entry libsystemd is positioned on.
    pub(crate) fn current_cursor(&self) -> Result<CString> {
        self.raw.cursor()
    }

    /// `sd_journal_test_cursor`: is the current entry the one with this cursor?
    pub(crate) fn test_cursor(&mut self, cursor: &CStr) -> Result<bool> {
        self.raw.test_cursor(cursor)
    }

    /// Whether the caller added at least one match with `add_filter`. The temporary
    /// `_BOOT_ID` match of a monotonic seek is not counted: it is gone before the stream
    /// reads.
    pub(crate) fn has_filter(&self) -> bool {
        !self.matches.is_empty()
    }

    /// Seeks again to `resume`, the position `Follow` re-seeks to after a wake-up that
    /// found nothing. A seek that fails leaves the position as it was.
    pub(crate) fn reseek(&mut self, resume: &Resume) -> Result<()> {
        match resume {
            Resume::Head => self.raw.seek_head(),
            Resume::Realtime(usec) => self.raw.seek_realtime_usec(*usec),
            Resume::At(cursor) | Resume::After(cursor) => self.raw.seek_cursor(cursor),
        }
    }

    /// Finishes the seek that `seek` only started, now that all filters are in place.
    /// Says whether the journal is then positioned on an entry that has not been delivered
    /// yet, which the caller must deliver before calling `next`, and where a re-seek goes.
    ///
    /// If it fails, the seek stays pending, so the next call tries again.
    pub(crate) fn finish_pending_seek(&mut self) -> Result<Started> {
        let started = match self.pending {
            PendingSeek::Nothing => Started {
                positioned: false,
                resume: self.start.clone(),
            },
            PendingSeek::Tail => Started {
                positioned: false,
                resume: self.step_to_tail()?,
            },
            PendingSeek::Monotonic { boot_id, usec } => self.resolve_monotonic(boot_id, usec)?,
        };
        self.pending = PendingSeek::Nothing;
        Ok(started)
    }

    /// The tail step (PLAN.md A2), after `sd_journal_seek_tail` and with all filters in
    /// place: `sd_journal_previous`, or `sd_journal_seek_head` if nothing matches yet, so
    /// that every entry added later is returned on every libsystemd version (DESIGN.md 6.5).
    ///
    /// Returns where a re-seek goes: after the entry `previous` landed on, which must not be
    /// delivered, or the head if there is none.
    fn step_to_tail(&mut self) -> Result<Resume> {
        if self.raw.previous()? {
            Ok(Resume::After(self.raw.cursor()?))
        } else {
            self.raw.seek_head()?;
            Ok(Resume::Head)
        }
    }

    /// Removes every match, then adds the caller's matches again.
    fn restore_matches(&mut self) -> Result<()> {
        self.raw.flush_matches();
        for text in &self.matches {
            self.raw.add_match(text)?;
        }
        Ok(())
    }

    /// Resolves `SeekTo::Monotonic` to an exact entry (DESIGN.md 4.3a).
    fn resolve_monotonic(&mut self, boot_id: BootId, usec: u64) -> Result<Started> {
        // The caller's filters are put back whatever the lookup did.
        let target = self.look_up_monotonic(boot_id, usec);
        let restored = self.restore_matches();
        let target = target?;
        restored?;
        match target {
            MonotonicTarget::At(cursor) => {
                self.raw.seek_cursor(&cursor)?;
                Ok(Started {
                    positioned: false,
                    resume: Resume::At(cursor),
                })
            }
            MonotonicTarget::After(last) => {
                // The first entry after the boot's last one. `seek_cursor` and `next` land
                // on the last entry itself if the caller's filter lets it through: that
                // one is skipped, and only that one. If the filter excludes it, `next`
                // already landed on the first matching entry after it, which is delivered.
                self.raw.seek_cursor(&last)?;
                let positioned = if self.raw.next()? {
                    !self.raw.test_cursor(&last)?
                } else {
                    false
                };
                Ok(Started {
                    positioned,
                    resume: Resume::After(last),
                })
            }
            MonotonicTarget::BootWithoutEntries => {
                self.raw.seek_tail()?;
                Ok(Started {
                    positioned: false,
                    resume: self.step_to_tail()?,
                })
            }
        }
    }

    /// Steps 1 to 3 of DESIGN.md 4.3a, with only the match `_BOOT_ID=<boot>` in place: the
    /// first entry of the boot at or after the time, else the boot's last entry, else
    /// nothing. The caller restores the filters afterwards.
    fn look_up_monotonic(&mut self, boot_id: BootId, usec: u64) -> Result<MonotonicTarget> {
        self.raw.flush_matches();
        self.raw
            .add_match(format!("_BOOT_ID={}", boot_id.to_hex()).as_bytes())?;
        self.raw.seek_monotonic_usec(boot_id.to_sys(), usec)?;
        // Every entry belongs to the boot because of the match. libsystemd's own seek may
        // land before the time (255 jumps to the head when the time is past the boot's
        // end), so entries before it are skipped.
        while self.raw.next()? {
            let (at, entry_boot) = self.raw.monotonic_usec()?;
            if BootId::from(entry_boot) == boot_id && at >= usec {
                return Ok(MonotonicTarget::At(self.raw.cursor()?));
            }
        }
        self.raw.seek_tail()?;
        if self.raw.previous()? {
            Ok(MonotonicTarget::After(self.raw.cursor()?))
        } else {
            Ok(MonotonicTarget::BootWithoutEntries)
        }
    }
}

#[cfg(test)]
// Tests use plain arithmetic; clippy has no test exemption for this lint, so the library
// denies it in src/lib.rs and the test modules allow it (CONTRIBUTING.md section 3).
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;

    const SYSTEM: c_int = sys::LOCAL_ONLY | sys::SYSTEM;

    fn name(text: &str) -> Option<CString> {
        Some(CString::new(text).unwrap())
    }

    #[test]
    fn each_namespace_variant_maps_to_its_name_and_flags() {
        assert_eq!(namespace_arguments(&Namespace::Default), Ok((None, SYSTEM)));
        assert_eq!(
            namespace_arguments(&Namespace::Named("ns1".to_owned())),
            Ok((name("ns1"), SYSTEM))
        );
        assert_eq!(
            namespace_arguments(&Namespace::NamedAndDefault("ns1".to_owned())),
            Ok((name("ns1"), SYSTEM | sys::INCLUDE_DEFAULT_NAMESPACE))
        );
        assert_eq!(
            namespace_arguments(&Namespace::All),
            Ok((None, SYSTEM | sys::ALL_NAMESPACES))
        );
    }

    #[test]
    fn the_flags_are_the_bits_of_the_header() {
        // LOCAL_ONLY | SYSTEM, and the two namespace flags, as in <systemd/sd-journal.h>.
        assert_eq!(SYSTEM, 1 | 4);
        assert_eq!(sys::ALL_NAMESPACES, 1 << 5);
        assert_eq!(sys::INCLUDE_DEFAULT_NAMESPACE, 1 << 6);
    }

    #[test]
    fn names_that_can_never_be_a_namespace_are_rejected() {
        for bad in ["", ".", "..", "a/b", "/", "ns/", "/ns", "a\0b", "\0"] {
            for variant in [
                Namespace::Named(bad.to_owned()),
                Namespace::NamedAndDefault(bad.to_owned()),
            ] {
                assert!(
                    matches!(
                        namespace_arguments(&variant),
                        Err(Error::InvalidArgument {
                            what: "namespace",
                            ..
                        })
                    ),
                    "{variant:?}"
                );
            }
        }
    }

    #[test]
    fn the_error_names_the_reason() {
        let reason = |text: &str| match namespace_name(text) {
            Err(Error::InvalidArgument { reason, .. }) => reason,
            other => panic!("{other:?}"),
        };
        assert_eq!(reason(""), "is empty");
        assert_eq!(reason("."), "is . or ..");
        assert_eq!(reason(".."), "is . or ..");
        assert_eq!(reason("a/b"), "contains a slash");
        assert_eq!(reason("a\0b"), "contains a NUL byte");
    }

    #[test]
    fn other_names_are_passed_through() {
        for good in [
            "ns1", "a.b", "..x", "x..", ".x", "a-b_c", " ", "ä", "...", "NS",
        ] {
            for variant in [
                Namespace::Named(good.to_owned()),
                Namespace::NamedAndDefault(good.to_owned()),
            ] {
                let (passed, _) = namespace_arguments(&variant).unwrap();
                assert_eq!(passed, name(good), "{variant:?}");
            }
        }
    }

    #[test]
    fn open_directory_rejects_a_path_with_a_nul_byte_without_calling_libsystemd() {
        let path = std::ffi::OsStr::from_bytes(b"/tmp/a\0b");
        assert_eq!(
            Journal::open_directory(path).unwrap_err(),
            Error::invalid_argument("path", "contains a NUL byte")
        );
    }

    #[test]
    fn open_directory_of_a_missing_path_is_enoent() {
        assert_eq!(
            Journal::open_directory("/nonexistent/async-journal-test").unwrap_err(),
            Error::sys("sd_journal_open_directory", libc::ENOENT)
        );
    }

    #[test]
    fn open_directory_of_a_regular_file_is_enotdir() {
        let file = tempfile::NamedTempFile::new().unwrap();
        assert_eq!(
            Journal::open_directory(file.path()).unwrap_err(),
            Error::sys("sd_journal_open_directory", libc::ENOTDIR)
        );
    }

    #[test]
    fn an_empty_directory_opens_with_the_default_threshold_and_no_pending_work() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::open_directory(dir.path()).unwrap();
        assert_eq!(journal.threshold, 64 * 1024);
        assert_eq!(journal.pending, PendingSeek::Nothing);
        assert!(journal.matches.is_empty());
    }

    #[test]
    fn seek_with_a_nul_byte_in_the_cursor_is_rejected_and_keeps_the_old_seek() {
        let dir = tempfile::tempdir().unwrap();
        let mut journal = Journal::open_directory(dir.path()).unwrap();
        journal.seek(SeekTo::Tail).unwrap();
        assert_eq!(
            journal.seek(SeekTo::Cursor("a\0b".to_owned())),
            Err(Error::invalid_argument("cursor", "contains a NUL byte"))
        );
        assert_eq!(journal.pending, PendingSeek::Tail);
    }

    #[test]
    fn a_malformed_cursor_is_einval_and_keeps_the_old_seek() {
        let dir = tempfile::tempdir().unwrap();
        let mut journal = Journal::open_directory(dir.path()).unwrap();
        journal.seek(SeekTo::Tail).unwrap();
        assert_eq!(
            journal.seek(SeekTo::Cursor("garbage".to_owned())),
            Err(Error::sys("sd_journal_seek_cursor", libc::EINVAL))
        );
        assert_eq!(journal.pending, PendingSeek::Tail);
    }

    #[test]
    fn each_kind_of_seek_sets_or_clears_the_pending_step() {
        let dir = tempfile::tempdir().unwrap();
        let mut journal = Journal::open_directory(dir.path()).unwrap();
        let boot_id = BootId::from_bytes([7; 16]);

        journal.seek(SeekTo::Tail).unwrap();
        assert_eq!(journal.pending, PendingSeek::Tail);
        // Any later seek of another kind clears the flag (PLAN.md A2): the last call wins.
        journal.seek(SeekTo::Head).unwrap();
        assert_eq!(journal.pending, PendingSeek::Nothing);

        journal.seek(SeekTo::Tail).unwrap();
        journal.seek(SeekTo::Realtime(5)).unwrap();
        assert_eq!(journal.pending, PendingSeek::Nothing);

        journal
            .seek(SeekTo::Monotonic { boot_id, usec: 9 })
            .unwrap();
        assert_eq!(journal.pending, PendingSeek::Monotonic { boot_id, usec: 9 });
        journal.seek(SeekTo::Tail).unwrap();
        assert_eq!(journal.pending, PendingSeek::Tail);
        journal
            .seek(SeekTo::Monotonic { boot_id, usec: 1 })
            .unwrap();
        assert_eq!(journal.pending, PendingSeek::Monotonic { boot_id, usec: 1 });
    }

    #[test]
    fn each_kind_of_seek_sets_where_a_re_seek_goes() {
        let dir = tempfile::tempdir().unwrap();
        let mut journal = Journal::open_directory(dir.path()).unwrap();
        // A journal that was not seeked is at its head.
        assert_eq!(journal.start, Resume::Head);

        journal.seek(SeekTo::Realtime(7)).unwrap();
        assert_eq!(journal.start, Resume::Realtime(7));
        journal.seek(SeekTo::Head).unwrap();
        assert_eq!(journal.start, Resume::Head);
        let cursor =
            "s=0123456789abcdef0123456789abcdef;i=1;b=0123456789abcdef0123456789abcdef;m=1;t=1;x=1";
        journal.seek(SeekTo::Cursor(cursor.to_owned())).unwrap();
        assert_eq!(journal.start, Resume::At(CString::new(cursor).unwrap()));
        // Tail and monotonic seeks only know it when they are finished (on an empty
        // folder, a tail seek finds no entry and starts at the head).
        journal.seek(SeekTo::Tail).unwrap();
        assert_eq!(journal.start, Resume::Head);
        let started = journal.finish_pending_seek().unwrap();
        assert!(!started.positioned);
        assert_eq!(started.resume, Resume::Head);
        // A seek that fails changes nothing.
        assert!(journal.seek(SeekTo::Cursor("garbage".to_owned())).is_err());
        assert_eq!(journal.start, Resume::Head);
    }

    #[test]
    fn a_re_seek_goes_where_the_resume_position_says() {
        let dir = tempfile::tempdir().unwrap();
        let mut journal = Journal::open_directory(dir.path()).unwrap();
        let cursor = CString::new(
            "s=0123456789abcdef0123456789abcdef;i=1;b=0123456789abcdef0123456789abcdef;m=1;t=1;x=1",
        )
        .unwrap();
        for resume in [
            Resume::Head,
            Resume::Realtime(5),
            Resume::At(cursor.clone()),
            Resume::After(cursor),
        ] {
            assert_eq!(journal.reseek(&resume), Ok(()), "{resume:?}");
            // An empty folder has nothing to find.
            assert_eq!(journal.next(), Ok(false), "{resume:?}");
        }
    }

    #[test]
    fn add_filter_keeps_the_matches_in_order_across_calls() {
        let dir = tempfile::tempdir().unwrap();
        let mut journal = Journal::open_directory(dir.path()).unwrap();
        journal.add_filter(Filter::new().unit("a")).unwrap();
        journal
            .add_filter(
                Filter::new()
                    .unit("b")
                    .priority_at_most(crate::Priority::Alert),
            )
            .unwrap();
        journal.add_filter(Filter::new()).unwrap();
        assert_eq!(
            journal.matches,
            [
                b"_SYSTEMD_UNIT=a".to_vec(),
                b"_SYSTEMD_UNIT=b".to_vec(),
                b"PRIORITY=0".to_vec(),
                b"PRIORITY=1".to_vec(),
            ]
        );
    }

    #[test]
    fn add_filter_rejects_a_bad_name_from_an_entry_with_an_error_and_no_panic() {
        let dir = tempfile::tempdir().unwrap();
        let mut journal = Journal::open_directory(dir.path()).unwrap();
        // libsystemd rejects lowercase names; `from_entry` does not check names.
        let lowercase = crate::FieldName::from_entry(b"lower");
        assert_eq!(
            journal.add_filter(Filter::new().field(lowercase, "x")),
            Err(Error::sys("sd_journal_add_match", libc::EINVAL))
        );
        assert!(journal.matches.is_empty());
    }

    #[test]
    fn a_journal_is_send_and_not_sync() {
        static_assertions::assert_impl_all!(Journal: Send);
        static_assertions::assert_not_impl_any!(Journal: Sync);
    }
}
