//! Helpers shared by the integration tests (PLAN.md section 3.5).
//!
//! Phase 1 has the basics: the fixture builder, the child-process runner and the timeout
//! wrapper. The corruption helper (`Corrupt`), the live writer (`LiveWriter`) and
//! `rotate()` come with the tests that need them.
//!
//! Every test file that uses these includes them with `#[macro_use] mod common;`.

// Each integration test file is a crate of its own and uses only some of these helpers;
// the compiler would report the others as unused in that crate.
#![allow(dead_code)]

use std::future::Future;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

/// The boot ID of every entry made by [`FixtureBuilder::standard`]; the same as in the
/// `_make-journal` recipe of the justfile.
pub const STANDARD_BOOT: &str = "0123456789abcdef0123456789abcdef";

/// The test image's systemd version (245, 255, 261, ...), from
/// `ASYNC_JOURNAL_SYSTEMD_VERSION`, which `just _ci` sets. Used where DESIGN.md section 6
/// shows results that depend on the version.
pub fn systemd_version() -> u32 {
    let text = std::env::var("ASYNC_JOURNAL_SYSTEMD_VERSION")
        .expect("ASYNC_JOURNAL_SYSTEMD_VERSION is not set: run the tests with `just test`");
    let digits: String = text.chars().take_while(char::is_ascii_digit).collect();
    digits
        .parse()
        .unwrap_or_else(|_| panic!("cannot read a systemd version from {text:?}"))
}

/// For a test that exists only to be run as a child process by [`run_child`]: returns
/// unless `ASYNC_JOURNAL_CHILD` is set. This is the one early return a test may have
/// (CONTRIBUTING.md section 5): the parent test that starts the child checks the child's
/// work. `tests/standards.rs` checks that this macro is the only place that reads the
/// variable.
macro_rules! child_only {
    () => {
        if std::env::var_os("ASYNC_JOURNAL_CHILD").is_none() {
            return;
        }
    };
}

/// Runs the test `test_name` of the current test binary again, in a child process, and
/// returns what it did. The child gets `ASYNC_JOURNAL_CHILD=1` and `env`; with
/// `as_user`, it runs as that user through `setpriv`, without extra groups.
///
/// The test must start with `child_only!()`. Its output is captured, so a test can print
/// a report for the parent to check.
pub fn run_child(test_name: &str, env: &[(&str, &str)], as_user: Option<&str>) -> Output {
    let exe = std::env::current_exe().expect("the path of the test binary");
    let mut command = match as_user {
        Some(user) => {
            let mut command = Command::new("setpriv");
            command
                .arg(format!("--reuid={user}"))
                .arg(format!("--regid={user}"))
                .arg("--clear-groups")
                .arg(&exe);
            command
        }
        None => Command::new(&exe),
    };
    command
        .args([
            "--exact",
            test_name,
            "--include-ignored",
            "--test-threads=1",
            "--nocapture",
        ])
        .env("ASYNC_JOURNAL_CHILD", "1")
        .envs(env.iter().copied())
        .stdin(Stdio::null());
    command.output().expect("start the child process")
}

/// Runs `future`, and fails the test if it takes longer than 10 s, so a hang fails instead
/// of blocking CI.
pub async fn with_timeout<F: Future>(future: F) -> F::Output {
    with_timeout_of(Duration::from_secs(10), future).await
}

/// Like [`with_timeout`], with the longer limit (60 s) of the rotation and fuzz tests.
pub async fn with_long_timeout<F: Future>(future: F) -> F::Output {
    with_timeout_of(Duration::from_secs(60), future).await
}

async fn with_timeout_of<F: Future>(limit: Duration, future: F) -> F::Output {
    match tokio::time::timeout(limit, future).await {
        Ok(output) => output,
        Err(_) => panic!("the test did not finish within {limit:?}"),
    }
}

/// Builds a journal file through `systemd-journal-remote --compress=no`, from entries in
/// the journal export format. Fixture files are made inside each test container, never
/// committed: the file format depends on the systemd version (DESIGN.md 4.8).
#[derive(Debug, Default, Clone)]
pub struct FixtureBuilder {
    entries: Vec<Vec<(String, Vec<u8>)>>,
}

impl FixtureBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// The same entries as the `_make-journal` recipe: entry `i` has `MESSAGE=<tag>-<i>`,
    /// `PRIORITY=<i % 8>`, `_SYSTEMD_UNIT=a.service` (even `i`) or `b.service` (odd `i`),
    /// `_BOOT_ID=`[`STANDARD_BOOT`], realtime `first_usec + i * 1_000_000` and monotonic
    /// `1_000_000 + i * 1_000_000`.
    pub fn standard(tag: &str, count: u64, first_usec: u64) -> Self {
        let mut builder = Self::new();
        for i in 0..count {
            let unit = if i % 2 == 0 { "a.service" } else { "b.service" };
            builder = builder.entry(&[
                (
                    "__REALTIME_TIMESTAMP",
                    (first_usec + i * 1_000_000).to_string().as_bytes(),
                ),
                (
                    "__MONOTONIC_TIMESTAMP",
                    (1_000_000 + i * 1_000_000).to_string().as_bytes(),
                ),
                ("_BOOT_ID", STANDARD_BOOT.as_bytes()),
                ("MESSAGE", format!("{tag}-{i}").as_bytes()),
                ("PRIORITY", (i % 8).to_string().as_bytes()),
                ("_SYSTEMD_UNIT", unit.as_bytes()),
            ]);
        }
        builder
    }

    /// Adds one entry made of the given fields, in order. Values may be any bytes.
    pub fn entry(mut self, fields: &[(&str, &[u8])]) -> Self {
        self.entries.push(
            fields
                .iter()
                .map(|(name, value)| ((*name).to_owned(), value.to_vec()))
                .collect(),
        );
        self
    }

    /// The entries in the export format. A value that is valid UTF-8 without a newline is
    /// written as `NAME=value`; any other value in the binary-safe form: the name, a
    /// newline, the length as 8 bytes little-endian, the bytes, and a newline.
    pub fn export_format(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for entry in &self.entries {
            for (name, value) in entry {
                let plain = std::str::from_utf8(value).is_ok() && !value.contains(&b'\n');
                out.extend_from_slice(name.as_bytes());
                if plain {
                    out.push(b'=');
                } else {
                    out.push(b'\n');
                    out.extend_from_slice(&(value.len() as u64).to_le_bytes());
                }
                out.extend_from_slice(value);
                out.push(b'\n');
            }
            out.push(b'\n');
        }
        out
    }

    /// Writes the file `<dir>/<name>` (the name should end in `.journal`).
    pub fn write(&self, dir: &Path, name: &str) {
        use std::io::Write;
        let mut remote = Command::new("/lib/systemd/systemd-journal-remote")
            .arg("--compress=no")
            .arg(format!("--output={}", dir.join(name).display()))
            .arg("-")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start systemd-journal-remote (it is in the test container)");
        remote
            .stdin
            .take()
            .expect("stdin of systemd-journal-remote")
            .write_all(&self.export_format())
            .expect("write the entries to systemd-journal-remote");
        let status = remote.wait().expect("wait for systemd-journal-remote");
        assert!(status.success(), "systemd-journal-remote failed: {status}");
    }
}
