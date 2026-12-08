//! Async access to the systemd journal, through libsystemd.
//!
//! Building this crate needs the libsystemd development files (`libsystemd-dev` on Debian
//! and Ubuntu) and Linux.
//!
//! A [`Journal`] is opened with [`Journal::open_system`] (the live journal) or
//! [`Journal::open_directory`] (a directory of backup journal files), filtered with
//! [`Filter`], positioned with [`SeekTo`], and turned into a `futures::Stream` with
//! [`Journal::entries`]. The stream hands a borrowed [`EntryRef`] to a closure you give it,
//! and the closure returns an owned value of your own type. The library makes no copies of
//! journal data; copying is up to the closure.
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
// Part of the bindings is not used by the read path: what the `Follow` stream of phase 3
// needs (the journal watch, `process`, `events`, `timeout_usec`, the monotonic clock), and
// the flags and calls that only the tests of the bindings use (`RUNTIME_ONLY`,
// `CURRENT_USER`, `OS_ROOT`, `set_data_threshold`). The compiler reports those as unused;
// each is declared once, in one place, and checked against the C header by the tests in
// `src/sys/tests.rs`.
#[allow(dead_code, unused_imports)]
mod sys;

pub use entry::{EntryRef, FieldRef};
pub use error::{Error, Result};
pub use field_name::FieldName;
pub use filter::{Filter, Priority};
pub use journal::{Journal, Namespace};
pub use seek::{BootId, SeekTo};
pub use stream::Entries;

/// Support for the [`field_name!`] macro. Not public API.
#[doc(hidden)]
pub use field_name::__private;
