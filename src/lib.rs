//! Async access to the systemd journal, through libsystemd.
//!
//! A [`Journal`] is opened with [`Journal::open_system`] (the live journal) or
//! [`Journal::open_directory`] (a directory of backup journal files), filtered with
//! [`Filter`], positioned with [`SeekTo`], and turned into a `futures::Stream` with
//! [`Journal::entries`] (reads to the current end of the data and ends) or
//! [`Journal::follow`] (keeps waiting for new entries, through rotations). The stream hands a
//! borrowed [`EntryRef`] to a closure you give it, and the closure returns an owned value of
//! your own type. The library makes no copies of journal data; copying is up to the closure.
//!
//! # Requirements
//!
//! - Linux. The crate is empty on other systems.
//! - libsystemd 245 or later (the first version with journal namespaces); the crate is tested
//!   against 245, 255 and 261. **Building** the crate needs its development files, because it
//!   links to `libsystemd`: `libsystemd-dev` on Debian and Ubuntu, `systemd-devel` on Fedora
//!   and RHEL.
//! - Rust 1.74 or later.
//! - [`Journal::follow`] needs Tokio (the crate depends on 1.53.3 or later) and a runtime
//!   with its IO and time drivers; see [Runtime](#runtime). [`Journal::entries`] needs no
//!   runtime.
//!
//! # Example
//!
//! Follow the warnings and errors of two services, from a point in time onwards, as a stream
//! of owned values:
//!
//! ```no_run
//! use async_journal::{field_name, FieldName, Filter, Journal, Namespace, Priority, SeekTo};
//! use futures::StreamExt;
//!
//! struct Line {
//!     realtime_usec: u64,
//!     priority: Option<u8>,
//!     pid: Option<u32>,
//!     message: String,
//! }
//!
//! #[tokio::main]
//! async fn main() -> async_journal::Result<()> {
//!     // For backups: Journal::open_directory("/backup/journal")?
//!     let mut journal = Journal::open_system(Namespace::Default)?;
//!
//!     journal.add_filter(
//!         Filter::new()
//!             .unit("nginx.service")
//!             .unit("postgresql.service")
//!             .priority_at_most(Priority::Warning),
//!     )?;
//!     journal.seek(SeekTo::Realtime(1_765_000_000_000_000))?;
//!
//!     let mut lines = journal.follow(|entry| {
//!         let realtime_usec = entry.realtime_usec()?;
//!         let priority = entry
//!             .field(FieldName::PRIORITY)?
//!             .and_then(|f| std::str::from_utf8(f.value()).ok()?.parse().ok());
//!         let pid = entry
//!             .field(field_name!("_PID"))? // checked at compile time
//!             .and_then(|f| std::str::from_utf8(f.value()).ok()?.parse().ok());
//!         let message = entry
//!             .field(FieldName::MESSAGE)?
//!             .map(|f| String::from_utf8_lossy(f.value()).into_owned()) // explicit copy
//!             .unwrap_or_default();
//!         Ok(Line { realtime_usec, priority, pid, message })
//!     });
//!
//!     while let Some(line) = lines.next().await {
//!         let line = line?;
//!         println!("{} [{:?}] {:?} {}", line.realtime_usec, line.priority, line.pid, line.message);
//!     }
//!     Ok(())
//! }
//! ```
//!
//! The repository's `examples/` folder has two complete programs: `follow` (a `follow()`
//! stream over the system journal or a directory) and `entries` (an `entries()` read of a
//! directory of backup files). [`Journal::open_directory`] has an example that reads a
//! directory of fixture files.
//!
//! # Field names
//!
//! Field names are [`FieldName`]s. Write names in code with the [`field_name!`] macro,
//! which checks them at compile time, or use the constants on `FieldName`. A name known only
//! at run time goes through [`FieldName::new`], which checks it then. The rule is that of
//! journald: 1 to 64 bytes of `A`-`Z`, `0`-`9` and `_`, not starting with a digit or with
//! two underscores.
//!
//! # Filters
//!
//! A [`Filter`] holds exact `FIELD=value` matches: matches on the same field are ORed,
//! matches on different fields are ANDed. There is no exclusion, regular expression, prefix
//! or range matching. [`Filter::unit`] is an exact match on `_SYSTEMD_UNIT`, not
//! `journalctl -u`; [`Filter::priority_at_most`] is `PRIORITY=0` OR ... OR `PRIORITY=n`.
//!
//! **Calling [`Journal::add_filter`] more than once combines the matches as if they were one
//! `Filter`**: `add_filter(unit(a))` followed by `add_filter(unit(b))` selects `a` OR `b`,
//! and `add_filter(unit(a))` followed by `add_filter(priority_at_most(p))` selects `a` AND
//! priority at most `p`. A filter can be added before or after [`Journal::seek`].
//!
//! # Seeking
//!
//! A new `Journal` starts at its first entry. [`Journal::seek`] changes that; the last call
//! wins.
//!
//! - [`SeekTo::Head`]: the first entry.
//! - [`SeekTo::Realtime`]: the first entry at or after a wall-clock time, in microseconds
//!   since the Unix epoch, and onwards, across boots. After the last entry, nothing is
//!   returned.
//! - [`SeekTo::Monotonic`]: the first entry of the given boot at or after a
//!   `CLOCK_MONOTONIC` time, then onwards in time, **into later boots too** (add a
//!   `_BOOT_ID` filter to read one boot only). If the boot has no entry at or after that
//!   time, reading starts right after the boot's last entry, so the first entry may be from a
//!   later boot; if the boot has no entries at all, the stream starts empty, like
//!   [`SeekTo::Tail`]. The library resolves this itself, because libsystemd's own monotonic
//!   seek behaves differently on each version at the edges.
//! - [`SeekTo::Tail`]: "from now on". Only entries that arrive after the stream is **first
//!   polled** are returned, so with [`Journal::entries`] the stream is empty. The position is
//!   fixed at the first poll, after all filters are in place, so adding a filter after
//!   `seek(Tail)` works as expected.
//! - [`SeekTo::Cursor`]: the entry with this cursor, which is read first. Cursors come from
//!   [`EntryRef::cursor`]; they are opaque strings. A malformed cursor is an error, and the
//!   position stays where it was. A well-formed cursor that no entry has (for example one
//!   from another journal) is not an error: reading starts at the position in time that the
//!   cursor names, which is exact only if the realtime and monotonic times of the journal
//!   being read agree with those of the journal the cursor came from.
//!
//! [`SeekTo::Tail`] and [`SeekTo::Monotonic`] are finished at the first poll. If `seek`
//! fails, the earlier position is kept.
//!
//! # Runtime
//!
//! [`Journal::entries`] needs no async runtime: its stream can be polled by any executor
//! (for example `futures::executor::block_on`). It does take part in Tokio's cooperative
//! scheduling when it runs inside a Tokio task, so reading a large backlog does not starve
//! other tasks.
//!
//! [`Journal::follow`] needs a Tokio runtime with the **IO and time drivers enabled**
//! (`#[tokio::main]` and `enable_all()` do that; with the builder, `enable_io()` and
//! `enable_time()`), because it waits for new entries on a file descriptor that it registers
//! with Tokio's reactor. (The time driver is used only when libsystemd asks for a wake-up at
//! a deadline, which it does for journal files on a network file system; build the runtime
//! with it anyway.) Polled with no Tokio runtime at all, it yields
//! `Err(`[`Error::InvalidArgument`]`)` when it first has to wait, instead of panicking; a
//! runtime built without the drivers cannot be detected, and panics inside Tokio. The stream
//! holds one more file descriptor than `entries()` does once it has had to wait (see
//! [`Journal::follow`]).
//!
//! Both streams are `Unpin`, implement `FusedStream`, and are cancel-safe: dropping a pending
//! `next()` (for example through `tokio::time::timeout`) never loses an entry.
//!
//! # Errors
//!
//! The functions that open a journal, add a filter or seek return the error of the libsystemd
//! call that failed. Every error that libsystemd reports while a stream reads is returned as
//! an `Err` item of the stream ([`Error::Sys`], with the failed call and the `errno`).
//! **The stream continues after an error only if the read position moved**: a read error
//! (from reading the next entry, waiting for changes, the tail or monotonic step that
//! finishes a seek, the re-seek of `follow()`, or creating the file watch) that happens
//! again at the same position, with no entry in between, is yielded and then ends the stream
//! (`FusedStream::is_terminated` becomes `true`). So a loop that
//! prints errors and goes on cannot spin forever, for example in a child process after
//! `fork()` (where libsystemd fails every call with `ECHILD`: do not use a `Journal` after a
//! fork) or without a Tokio runtime. Errors that your closure returns, including failed field
//! reads, are passed on as items and never end the stream.
//!
//! The library is written not to panic on what libsystemd returns: damaged data gives errors
//! or missing fields (the corruption and fuzz tests check this), not a panic.
//!
//! # Large values
//!
//! Depending on the systemd version and the compression of the file, libsystemd can return a
//! compressed field value cut short at its data threshold (64 KiB by default), without any
//! error. Of the versions checked (245, 255 and 261) this happens only on systemd 245 reading
//! XZ-compressed data; uncompressed data and LZ4 are returned whole on 245, and everything is
//! whole on 255 and 261 (245 cannot write ZSTD). journald compresses large fields by default.
//!
//! libsystemd does not say whether a field is compressed, so each value carries a flag:
//! [`FieldRef::may_be_truncated`] is `false` when the value is certainly complete, and `true`
//! when its data is at least as long as the threshold, which means "possibly cut" (a long
//! uncompressed value reports `true` too). [`EntryRef::field_whole`] reads the value whole,
//! however long: it sets the threshold to 0 for that one read and puts it back. Use it on
//! fields that matter when `may_be_truncated()` is `true`, and copy the result if you need to
//! keep it.
//!
//! # Permissions
//!
//! The library does not check or obtain access to the journal; that is up to the application
//! and whoever runs it. [`Journal::open_system`] reads only the system journal files. Without
//! root, or membership in the `systemd-journal` (or `adm`) group, it still succeeds, with no
//! error, but returns **no entries at all**, not even the calling user's own, because those
//! are in the user's own journal file, which it leaves out. With the `systemd-journal` group
//! it returns the system journal's entries, but still not entries from per-user journal
//! files. [`Journal::open_directory`] needs only read access to the folder.
//!
//! # Limits of libsystemd
//!
//! These come from libsystemd, which this library does not parse around.
//!
//! - **Corrupted data is partly hidden.** libsystemd never reports a damaged entry from its
//!   read call: it skips the entry, and with a filter active it may silently stop reading
//!   that file early, so matching entries after the damage are lost without an error. A
//!   damaged field is an error from [`EntryRef::field`] and [`EntryRef::for_each_field`] on
//!   systemd 245 (fields stored after it are unreadable too), but on later versions it looks
//!   like a field that is not there: `field()` gives `Ok(None)` and `for_each_field` leaves
//!   it out. The timestamps and the cursor of the entry still read fine.
//! - **A file truncated while it is being read can kill the process with `SIGBUS`**
//!   (observed on systemd 245 and 261; on 255 the reader just finds no more entries).
//!   libsystemd maps the files and does not handle this, and neither can this library. Files
//!   that were already truncated when they were opened are fine: they return no entries.
//! - **systemd 245 crashes with `SIGSEGV`** on a journal file whose header field
//!   `data_hash_table_size` is damaged to `u64::MAX` (or `0xFF…F0`), as soon as a filter is
//!   used. It is the one crash from damaged data that is known: the corruption tests and a fuzz
//!   run of 20 000 cases on each of 245, 255 and 261 found no other crash, and no panic. 255
//!   and 261 do not crash on it. If a process must not die because of a damaged file read
//!   with libsystemd 245, read such files in a child process.
//! - **Namespaces.** [`Journal::open_directory`] reads the machine-ID subfolders of a folder
//!   but not the namespace subfolders (`<machine-id>.<namespace>/`); to read a backed-up
//!   namespace, open that folder itself.
//! - **A held-back entry.** With a filter set, libsystemd can fail to return the newest
//!   entry of a file while journald is still appending it. [`Journal::follow`] works around
//!   this (see its documentation for what it costs); [`Journal::entries`] does not, so
//!   on a journal that is being written it may end before the newest entry.
//!
//! # Resources
//!
//! Each [`Journal`] owns one inotify instance, also when only `entries()` is used (for
//! example to read backups), because libsystemd's file descriptor is requested when the
//! journal is opened. Linux limits inotify instances per user
//! (`fs.inotify.max_user_instances`, often 128): a program that opens many `Journal`s at
//! once can reach it, and `open_system` and `open_directory` then return the error. A
//! [`Journal::follow`] stream holds one more file descriptor, a duplicate of the same one,
//! once it has had to wait; that does not count against the inotify limit. All of them are
//! closed when the stream (or the `Journal`) is dropped.
//!
//! # Threads
//!
//! A `Journal` is `Send` but not `Sync`. The streams consume it, so they are `'static` and can
//! be moved into `tokio::spawn` when the closure is `Send`.

#![cfg(target_os = "linux")]
// `clippy::arithmetic_side_effects` is denied here and not in Cargo.toml's [lints], because
// clippy has no test exemption for it and the tests use plain arithmetic. It applies to the
// library only; each `mod tests` in `src/` allows it (CONTRIBUTING.md section 3).
#![deny(clippy::arithmetic_side_effects)]
// Rustdoc does not report warnings in doc tests unless asked to (CONTRIBUTING.md section 2).
#![doc(test(attr(deny(warnings))))]

mod entry;
mod error;
mod field_name;
mod filter;
mod journal;
mod seek;
mod stream;
mod sys;

pub use entry::{EntryRef, FieldRef};
pub use error::{Error, Result};
pub use field_name::FieldName;
pub use filter::{Filter, Priority};
pub use journal::{Journal, Namespace};
pub use seek::{BootId, SeekTo};
pub use stream::{Entries, Follow};

/// Support for the [`field_name!`] macro. Not public API.
#[doc(hidden)]
pub use field_name::__private;
