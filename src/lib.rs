//! Async access to the systemd journal, through libsystemd.
//!
//! Building this crate needs the libsystemd development files (`libsystemd-dev` on Debian
//! and Ubuntu) and Linux.

#![cfg(target_os = "linux")]
// `clippy::arithmetic_side_effects` is denied here and not in Cargo.toml's [lints], because
// clippy has no test exemption for it and the tests use plain arithmetic. It applies to the
// library only; each `mod tests` in `src/` allows it (CONTRIBUTING.md section 3).
#![deny(clippy::arithmetic_side_effects)]
// Rustdoc does not report warnings in doc tests unless asked to (CONTRIBUTING.md section 2).
#![doc(test(attr(deny(warnings))))]

mod error;
// The bindings are used by the read path, which comes in the next phase; until then
// nothing outside the module uses them, and the compiler reports them as unused.
#[allow(dead_code, unused_imports)]
mod sys;

pub use error::{Error, Result};
