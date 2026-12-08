//! Helpers shared by the integration tests (PLAN.md section 3.5).
//!
//! Phase 1 had the basics: the fixture builder, the child-process runner and the timeout
//! wrapper. Phase 2 adds what the read-path tests share: reading a whole stream, the
//! two-boot fixture, compressed fixtures and one damaged-data helper (the start of
//! `Corrupt`). Phase 3 adds `LiveWriter` (entries sent to a running journald) and the helpers
//! that move a new file into a followed folder. Part B adds `rotate()` and the helpers for the
//! namespace folders.
//!
//! Every test file that uses these includes them with `#[macro_use] mod common;`.

// Each integration test file is a crate of its own and uses only some of these helpers,
// macros and re-exports; the compiler would report the others as unused in that crate.
#![allow(dead_code, unused_macros, unused_imports)]

use std::future::Future;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use async_journal::{BootId, FieldName, Journal};
use futures::StreamExt;

mod live;

pub use live::LiveWriter;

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

/// The user a child process runs as: `name`, with the groups in `groups` and no others
/// (`setpriv --groups=...`, or `--clear-groups` when the list is empty).
#[derive(Debug, Clone, Copy)]
pub struct User<'a> {
    pub name: &'a str,
    pub groups: &'a [&'a str],
}

/// Runs the test `test_name` of the current test binary again, in a child process, and
/// returns what it did. The child gets `ASYNC_JOURNAL_CHILD=1` and `env`; with
/// `as_user`, it runs as that user through `setpriv`, without extra groups.
///
/// The test must start with `child_only!()`. Its output is captured, so a test can print
/// a report for the parent to check.
pub fn run_child(test_name: &str, env: &[(&str, &str)], as_user: Option<&str>) -> Output {
    let user = as_user.map(|name| User { name, groups: &[] });
    child_command(test_name, env, user, &[])
        .output()
        .expect("start the child process")
}

/// The command that [`run_child`] runs: `wrapper` (a program and its arguments, for example
/// `strace` and its options) in front, if it is not empty, then `setpriv` if `user` is
/// given, then this test binary with the arguments that select `test_name`. The caller
/// starts it, and may change its streams.
pub fn child_command(
    test_name: &str,
    env: &[(&str, &str)],
    user: Option<User<'_>>,
    wrapper: &[&str],
) -> Command {
    let exe = std::env::current_exe().expect("the path of the test binary");
    let mut words: Vec<std::ffi::OsString> = wrapper.iter().map(Into::into).collect();
    if let Some(user) = user {
        words.push("setpriv".into());
        words.push(format!("--reuid={}", user.name).into());
        words.push(format!("--regid={}", user.name).into());
        if user.groups.is_empty() {
            words.push("--clear-groups".into());
        } else {
            words.push(format!("--groups={}", user.groups.join(",")).into());
        }
    }
    words.push(exe.into_os_string());
    let mut words = words.into_iter();
    let mut command = Command::new(words.next().expect("at least the test binary"));
    command
        .args(words)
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
    command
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

/// The machine ID of the test container (`/etc/machine-id`, written by `just _start-journald`).
pub fn machine_id() -> String {
    std::fs::read_to_string("/etc/machine-id")
        .expect("read /etc/machine-id")
        .trim()
        .to_owned()
}

/// The folder where the journald instance of the namespace `namespace` keeps its files.
pub fn namespace_dir(namespace: &str) -> std::path::PathBuf {
    std::path::PathBuf::from(format!("/var/log/journal/{}.{namespace}", machine_id()))
}

/// The archived journal files (`system@<...>.journal`) of the namespace, by name.
pub fn archived_files(namespace: &str) -> Vec<std::path::PathBuf> {
    let Ok(entries) = std::fs::read_dir(namespace_dir(namespace)) else {
        return Vec::new();
    };
    let mut files: Vec<_> = entries
        .map(|entry| entry.expect("read the namespace folder").path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("system@") && name.ends_with(".journal"))
        })
        .collect();
    files.sort();
    files
}

/// Rotates the journal of the namespace `namespace` (one of the instances the harness
/// started, `rot1` to `rot3` for the tests that rotate): sends SIGUSR2 to its journald, and
/// waits until a new archived file appears. A file counts as new when its name was not there
/// before: journald's own vacuuming (at most 100 archived files) may delete an old one at the
/// same moment, so the number of files does not always grow. Each destructive test has a
/// namespace of its own (PLAN.md 3.2), so no other rotation can satisfy the wait.
///
/// This blocks the calling thread; from async code, call it through `spawn_blocking`.
pub fn rotate(namespace: &str) {
    let before = archived_files(namespace);
    let pid_file = format!("/run/async-journal-test/{namespace}.pid");
    let pid = std::fs::read_to_string(&pid_file)
        .unwrap_or_else(|error| panic!("read {pid_file} (is journald running?): {error}"));
    let status = Command::new("kill")
        .args(["-USR2", pid.trim()])
        .status()
        .expect("run kill");
    assert!(status.success(), "kill -USR2 {} failed", pid.trim());
    let start = std::time::Instant::now();
    loop {
        if archived_files(namespace)
            .iter()
            .any(|file| !before.contains(file))
        {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "no new archived file in {} within 10 s of the rotation signal",
            namespace_dir(namespace).display()
        );
        std::thread::sleep(Duration::from_millis(10));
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
        Self::standard_at(tag, count, first_usec, 1_000_000)
    }

    /// Like [`standard`](Self::standard), with the monotonic time of entry 0 given. Several
    /// files of one boot (all the standard entries have the same boot ID) need monotonic
    /// times that move with the realtime ones, because libsystemd orders the entries of one
    /// boot by their monotonic time.
    pub fn standard_at(tag: &str, count: u64, first_usec: u64, first_monotonic_usec: u64) -> Self {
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
                    (first_monotonic_usec + i * 1_000_000)
                        .to_string()
                        .as_bytes(),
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

    /// Writes the file `<dir>/<name>` (the name should end in `.journal`), uncompressed.
    pub fn write(&self, dir: &Path, name: &str) {
        self.write_compressed(dir, name, Compress::No);
    }

    /// Writes the file `<dir>/<name>` the way `compress` says. A compressing writer only
    /// compresses fields of 512 bytes or more, and which algorithms it can write depends
    /// on the systemd version: use [`compression_of`] to see what a file really got.
    pub fn write_compressed(&self, dir: &Path, name: &str, compress: Compress) {
        use std::io::Write;
        let mut command = Command::new("/lib/systemd/systemd-journal-remote");
        match compress {
            Compress::No => {
                command.arg("--compress=no");
            }
            Compress::Default => {
                command.arg("--compress=yes");
            }
            Compress::Algorithm(algorithm) => {
                command
                    .arg("--compress=yes")
                    .env("SYSTEMD_JOURNAL_COMPRESS", algorithm);
            }
        }
        let mut remote = command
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

/// How [`FixtureBuilder::write_compressed`] compresses large fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compress {
    /// `--compress=no`.
    No,
    /// `--compress=yes`: the writer's default algorithm.
    Default,
    /// `--compress=yes` with `SYSTEMD_JOURNAL_COMPRESS=<XZ|LZ4|ZSTD>`. Not every systemd
    /// version honours it (245 writes LZ4 whatever is asked).
    Algorithm(&'static str),
}

/// The compression algorithms a journal file uses (`"XZ"`, `"LZ4"`, `"ZSTD"`), read from
/// the `incompatible_flags` of its header (offset 12).
pub fn compression_of(path: &Path) -> Vec<&'static str> {
    let header = std::fs::read(path).expect("read the journal file");
    let flags = u32::from_le_bytes(
        header
            .get(12..16)
            .expect("the header holds the flags")
            .try_into()
            .expect("four bytes"),
    );
    [(1, "XZ"), (2, "LZ4"), (8, "ZSTD")]
        .into_iter()
        .filter(|(bit, _)| flags & bit != 0)
        .map(|(_, name)| name)
        .collect()
}

/// Damages the data object whose payload (`NAME=value`) is exactly `payload`, by
/// overwriting its type byte: libsystemd then finds a damaged object where the entry says
/// the field is (verification/corrupt.c, mode `data`, and DESIGN.md 6.4). The payload must
/// be in exactly one data object of the file.
pub fn damage_data_object(path: &Path, payload: &[u8]) {
    let mut bytes = std::fs::read(path).expect("read the journal file");
    // A data object is a header and five 8-byte fields before the payload (64 bytes), or 72
    // in the compact format of systemd 252 and later.
    let mut hits = Vec::new();
    let first_byte = *payload.first().expect("a payload");
    for start in 72..bytes.len().saturating_sub(payload.len()) {
        // The cheap test first: the file is mostly zero bytes, and this runs under Valgrind too.
        if bytes[start] != first_byte || bytes.get(start..start + payload.len()) != Some(payload) {
            continue;
        }
        for payload_offset in [64_usize, 72] {
            let Some(object) = start.checked_sub(payload_offset) else {
                continue;
            };
            let size = bytes
                .get(object + 8..object + 16)
                .map(|size| u64::from_le_bytes(size.try_into().expect("eight bytes")));
            let is_data_object = bytes.get(object) == Some(&1);
            if object % 8 == 0
                && is_data_object
                && size == Some((payload_offset + payload.len()) as u64)
            {
                hits.push(object);
            }
        }
    }
    assert_eq!(hits.len(), 1, "expected one data object, found {hits:?}");
    bytes[hits[0]] = 0x7f;
    std::fs::write(path, bytes).expect("write the damaged file");
}

/// The boot ID with these 32 hexadecimal digits.
pub fn boot_id(hex: &str) -> BootId {
    assert_eq!(hex.len(), 32, "a boot ID has 32 hexadecimal digits");
    let mut bytes = [0_u8; 16];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).expect("hexadecimal digits");
    }
    BootId::from_bytes(bytes)
}

/// `MESSAGE` of the current entry as text.
pub fn message_of(entry: &mut async_journal::EntryRef<'_>) -> async_journal::Result<String> {
    Ok(entry
        .field(FieldName::MESSAGE)?
        .map(|field| String::from_utf8_lossy(field.value()).into_owned())
        .unwrap_or_default())
}

/// Reads the whole stream of `journal` and returns the `MESSAGE` of every entry. Fails on
/// an error item, checks that the stream stays ended, and runs under [`with_timeout`].
pub async fn messages(journal: Journal) -> Vec<String> {
    with_timeout(read_messages(journal)).await
}

/// [`messages`] without the time limit, for a caller that sets its own.
pub async fn read_messages(journal: Journal) -> Vec<String> {
    let mut stream = journal.entries(message_of);
    let mut out = Vec::new();
    while let Some(item) = stream.next().await {
        out.push(item.expect("reading an entry"));
    }
    assert!(stream.next().await.is_none(), "an ended stream stays ended");
    out
}

/// The next `count` items of `stream`, which must all be `Ok`; fails the test if they take
/// longer than 10 s in all.
pub async fn take<S>(stream: &mut S, count: usize) -> Vec<String>
where
    S: futures::Stream<Item = async_journal::Result<String>> + Unpin,
{
    with_timeout(async {
        let mut out = Vec::new();
        while out.len() < count {
            let item = stream
                .next()
                .await
                .expect("the stream ended while more entries were expected");
            out.push(item.expect("reading an entry"));
        }
        out
    })
    .await
}

/// Like [`take`], with the longer limit (60 s) of the rotation tests.
pub async fn take_long<S>(stream: &mut S, count: usize) -> Vec<String>
where
    S: futures::Stream<Item = async_journal::Result<String>> + Unpin,
{
    with_long_timeout(async {
        let mut out = Vec::new();
        while out.len() < count {
            let item = stream
                .next()
                .await
                .expect("the stream ended while more entries were expected");
            out.push(item.expect("reading an entry"));
        }
        out
    })
    .await
}

/// Waits until a journal made by `open` returns at least `count` entries, which means journald
/// has written them: entries sent to its socket are not on disk yet when the send returns.
/// Returns the `MESSAGE` of every entry that journal returned. Fails the test after 10 s.
pub async fn wait_until_written(open: impl Fn() -> Journal, count: usize) -> Vec<String> {
    with_timeout(async {
        loop {
            let read = read_messages(open()).await;
            if read.len() >= count {
                return read;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
}

/// Waits until a journal made by `open` returns an entry whose `MESSAGE` is `message`: journald
/// has written everything sent before it. Like [`wait_until_written`], for a test that
/// cannot tell how many entries to expect (some may have been deleted). Fails after 10 s.
pub async fn wait_until_message_is_written(open: impl Fn() -> Journal, message: &str) {
    with_timeout(async {
        while !read_messages(open())
            .await
            .iter()
            .any(|read| read == message)
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
}

/// `true` if `stream` gives no item within `wait`. The `next()` future that did not finish
/// is dropped, which is cancel-safe: no entry is lost by it.
pub async fn is_pending<S>(stream: &mut S, wait: Duration) -> bool
where
    S: futures::Stream + Unpin,
{
    tokio::time::timeout(wait, stream.next()).await.is_err()
}

/// A list of messages, as owned strings.
pub fn msgs(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

/// The messages `<tag>-<i>` of [`FixtureBuilder::standard`] for these `i`.
pub fn tagged(tag: &str, indices: impl IntoIterator<Item = u64>) -> Vec<String> {
    indices.into_iter().map(|i| format!("{tag}-{i}")).collect()
}

/// The entries of a [`FixtureBuilder::standard`] fixture (`MESSAGE=<tag>-<i>`) that pass
/// `keep(i)`.
pub fn standard_where(tag: &str, count: u64, keep: impl Fn(u64) -> bool) -> Vec<String> {
    tagged(tag, (0..count).filter(|i| keep(*i)))
}

/// Boot A of the two-boot fixture.
pub const BOOT_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
/// Boot B of the two-boot fixture.
pub const BOOT_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
/// The realtime of `A-0` in the two-boot fixture; `A-i` is `i` seconds later.
pub const BOOT_A_FIRST_USEC: u64 = 1_000_000_000_000_000;
/// The realtime of `B-0` in the two-boot fixture (100 s after `A-0`); `B-i` is `i` seconds later.
pub const BOOT_B_FIRST_USEC: u64 = 1_000_100_000_000_000;

/// The fixture of check V17 and V20 (DESIGN.md 6.12 and 6.18) in `<dir>/two.journal`:
/// boot A with `A-0` to `A-4` (monotonic 1 to 5 s, realtime from [`BOOT_A_FIRST_USEC`]),
/// boot B with `B-0` to `B-4` (monotonic 1 to 5 s, realtime from [`BOOT_B_FIRST_USEC`]).
pub fn two_boot_fixture(dir: &Path) {
    let mut builder = FixtureBuilder::new();
    for (tag, boot, first_usec) in [
        ("A", BOOT_A, BOOT_A_FIRST_USEC),
        ("B", BOOT_B, BOOT_B_FIRST_USEC),
    ] {
        for i in 0..5_u64 {
            builder = builder.entry(&[
                (
                    "__REALTIME_TIMESTAMP",
                    (first_usec + i * 1_000_000).to_string().as_bytes(),
                ),
                (
                    "__MONOTONIC_TIMESTAMP",
                    ((i + 1) * 1_000_000).to_string().as_bytes(),
                ),
                ("_BOOT_ID", boot.as_bytes()),
                ("MESSAGE", format!("{tag}-{i}").as_bytes()),
            ]);
        }
    }
    builder.write(dir, "two.journal");
}

/// A temporary folder with one standard fixture file in it.
pub fn standard_dir(tag: &str, count: u64, first_usec: u64) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("create a temporary folder");
    FixtureBuilder::standard(tag, count, first_usec).write(dir.path(), "test.journal");
    dir
}

/// Writes a file `<dir>/<name>` the way a backup tool would drop one into a followed folder:
/// the file is written somewhere else and then moved in, so it appears complete. `name`
/// should end in `.journal`.
pub fn move_into(builder: &FixtureBuilder, dir: &Path, name: &str) {
    let staging = tempfile::tempdir().expect("create a staging folder");
    builder.write(staging.path(), name);
    std::fs::rename(staging.path().join(name), dir.join(name)).expect("move the file in");
}

/// Entries `<tag>-0` to `<tag>-<count - 1>` of the standard shape, 1000 s after the entries
/// of [`standard_dir`] (in realtime and monotonic time), so that they sort after them: the
/// entries of a file that is added to a followed folder later.
pub fn later_standard(tag: &str, count: u64) -> FixtureBuilder {
    FixtureBuilder::standard_at(
        tag,
        count,
        FIRST_USEC + 1_000_000_000,
        1_000_000_000 + 1_000_000,
    )
}

/// Like [`standard_dir`], for a fixture half a second after the standard one, with monotonic
/// times that move along with the realtime ones: the entries of two such folders interleave
/// in time (as in check V9).
pub fn standard_dir_half_a_second_later(tag: &str, count: u64) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("create a temporary folder");
    FixtureBuilder::standard_at(tag, count, FIRST_USEC + 500_000, 1_500_000)
        .write(dir.path(), "test.journal");
    dir
}

/// The realtime of entry 0 of the standard fixtures used by the integration tests.
pub const FIRST_USEC: u64 = 1_000_000_000_000_000;
