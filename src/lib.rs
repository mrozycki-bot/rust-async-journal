//! Async access to the systemd journal, through libsystemd.
//!
//! Building this crate needs the libsystemd development files (`libsystemd-dev` on Debian
//! and Ubuntu) and Linux.
//!
//! A [`Journal`] is opened with [`Journal::open_system`] (the live journal) or
//! [`Journal::open_directory`] (a directory of backup journal files), filtered with
//! [`Filter`], positioned with [`SeekTo`], and turned into a `futures::Stream` with
//! [`Journal::entries`] (reads to the current end of the data and ends) or
//! [`Journal::follow`] (keeps waiting for new entries, through rotations). The stream hands a
//! borrowed [`EntryRef`] to a closure you give it, and the closure returns an owned value of
//! your own type. The library makes no copies of journal data; copying is up to the closure.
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
//! # Field names
//!
//! Field names are [`FieldName`]s. Write names in code with the [`field_name!`] macro,
//! which checks them at compile time, or use the constants on `FieldName`.
//!
//! # Runtime
//!
//! [`Journal::entries`] needs no async runtime: its stream can be polled by any executor.
//! It does take part in Tokio's cooperative scheduling when it runs inside a Tokio task, so
//! reading a large backlog does not starve other tasks.
//!
//! [`Journal::follow`] needs a Tokio runtime with the **IO and time drivers enabled**
//! (`#[tokio::main]` and `enable_all()` do that; with the builder, `enable_io()` and
//! `enable_time()`), because it waits for new entries on a file descriptor that it registers
//! with Tokio's reactor. Polled with no Tokio runtime at all, it yields
//! `Err(`[`Error::InvalidArgument`]`)` when it first has to wait, instead of panicking; a
//! runtime built without the drivers cannot be detected, and panics inside Tokio. The stream
//! holds one more file descriptor than `entries()` does once it has had to wait (see
//! [`Journal::follow`]).
//!
//! # Large values
//!
//! libsystemd cuts a compressed field value that is longer than its data threshold (64 KiB
//! by default) short. [`FieldRef::may_be_truncated`] says whether a value may have been cut,
//! and [`EntryRef::field_whole`] reads the whole value.
//!
//! # Permissions
//!
//! The library does not check or obtain access to the journal. See [`Journal`].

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
