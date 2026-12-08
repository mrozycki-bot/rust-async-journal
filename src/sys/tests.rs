//! Tests of the bindings. Most run on any Linux machine with libsystemd; the ones that
//! need a journal file are marked `#[ignore]` and run by `just test`, in the test
//! container, because they build their fixture with `systemd-journal-remote`.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::future::poll_fn;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use super::*;

fn cstr(text: &str) -> CString {
    CString::new(text).unwrap()
}

fn path_cstr(path: &Path) -> CString {
    CString::new(path.to_str().unwrap()).unwrap()
}

/// Writes `count` entries to `<dir>/<name>` through `systemd-journal-remote`, in the same
/// shape as the `_make-journal` recipe in the justfile: `MESSAGE=sys-<i>`, `PRIORITY=<i % 8>`,
/// `_SYSTEMD_UNIT=a.service` (even i) or `b.service` (odd i), boot `BOOT`, realtime
/// `1_000_000_000_000_000 + i * 1_000_000` and monotonic `1_000_000 + i * 1_000_000`.
fn write_fixture(dir: &Path, name: &str, count: u64) {
    let mut input = String::new();
    for i in 0..count {
        let unit = if i % 2 == 0 { "a.service" } else { "b.service" };
        input.push_str(&format!(
            "__REALTIME_TIMESTAMP={}\n__MONOTONIC_TIMESTAMP={}\n_BOOT_ID={BOOT}\nMESSAGE=sys-{i}\nPRIORITY={}\n_SYSTEMD_UNIT={unit}\n\n",
            1_000_000_000_000_000 + i * 1_000_000,
            1_000_000 + i * 1_000_000,
            i % 8,
        ));
    }
    let mut remote = Command::new("/lib/systemd/systemd-journal-remote")
        .arg("--compress=no")
        .arg(format!("--output={}", dir.join(name).display()))
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    remote
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    assert!(remote.wait().unwrap().success());
}

const BOOT: &str = "0123456789abcdef0123456789abcdef";

fn boot_bytes() -> [u8; 16] {
    let mut bytes = [0_u8; 16];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&BOOT[index * 2..index * 2 + 2], 16).unwrap();
    }
    bytes
}

fn open_dir(dir: &Path) -> RawJournal {
    RawJournal::open_directory(&path_cstr(dir), 0).unwrap()
}

#[test]
fn ffi_layout_and_constants_match_the_c_header() {
    // A small C program, built with the system compiler against the same header the
    // crate links with, prints the values the Rust declarations must have.
    let program = r#"
#include <stdalign.h>
#include <stdio.h>
#include <systemd/sd-journal.h>
#define SHOW(x) printf(#x "=%lld\n", (long long) (x))
int main(void) {
    SHOW(sizeof(sd_id128_t));
    SHOW(alignof(sd_id128_t));
    SHOW(SD_JOURNAL_LOCAL_ONLY);
    SHOW(SD_JOURNAL_RUNTIME_ONLY);
    SHOW(SD_JOURNAL_SYSTEM);
    SHOW(SD_JOURNAL_CURRENT_USER);
    SHOW(SD_JOURNAL_OS_ROOT);
    SHOW(SD_JOURNAL_ALL_NAMESPACES);
    SHOW(SD_JOURNAL_INCLUDE_DEFAULT_NAMESPACE);
    SHOW(SD_JOURNAL_NOP);
    SHOW(SD_JOURNAL_APPEND);
    SHOW(SD_JOURNAL_INVALIDATE);
    return 0;
}
"#;
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("layout.c");
    let binary = dir.path().join("layout");
    std::fs::write(&source, program).unwrap();
    let compile = Command::new("cc")
        .args(["-Wall", "-Wextra", "-Werror", "-o"])
        .arg(&binary)
        .arg(&source)
        .output()
        .expect("the system C compiler `cc` is needed to check the layout");
    assert!(
        compile.status.success(),
        "cc failed: {}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let run = Command::new(&binary).output().unwrap();
    assert!(run.status.success());
    let c_values: BTreeMap<String, i64> = String::from_utf8(run.stdout)
        .unwrap()
        .lines()
        .map(|line| {
            let (name, value) = line.split_once('=').unwrap();
            (name.to_owned(), value.parse().unwrap())
        })
        .collect();

    let rust_values: BTreeMap<String, i64> = [
        ("sizeof(sd_id128_t)", std::mem::size_of::<SdId128>() as i64),
        (
            "alignof(sd_id128_t)",
            std::mem::align_of::<SdId128>() as i64,
        ),
        (
            "SD_JOURNAL_LOCAL_ONLY",
            i64::from(ffi::SD_JOURNAL_LOCAL_ONLY),
        ),
        (
            "SD_JOURNAL_RUNTIME_ONLY",
            i64::from(ffi::SD_JOURNAL_RUNTIME_ONLY),
        ),
        ("SD_JOURNAL_SYSTEM", i64::from(ffi::SD_JOURNAL_SYSTEM)),
        (
            "SD_JOURNAL_CURRENT_USER",
            i64::from(ffi::SD_JOURNAL_CURRENT_USER),
        ),
        ("SD_JOURNAL_OS_ROOT", i64::from(ffi::SD_JOURNAL_OS_ROOT)),
        (
            "SD_JOURNAL_ALL_NAMESPACES",
            i64::from(ffi::SD_JOURNAL_ALL_NAMESPACES),
        ),
        (
            "SD_JOURNAL_INCLUDE_DEFAULT_NAMESPACE",
            i64::from(ffi::SD_JOURNAL_INCLUDE_DEFAULT_NAMESPACE),
        ),
        ("SD_JOURNAL_NOP", i64::from(ffi::SD_JOURNAL_NOP)),
        ("SD_JOURNAL_APPEND", i64::from(ffi::SD_JOURNAL_APPEND)),
        (
            "SD_JOURNAL_INVALIDATE",
            i64::from(ffi::SD_JOURNAL_INVALIDATE),
        ),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_owned(), value))
    .collect();

    // The C program prints `sizeof(sd_id128_t)` as `sizeof(sd_id128_t)`: SHOW stringifies
    // its argument, so the names line up with the Rust table.
    assert_eq!(rust_values, c_values);
    assert_eq!(std::mem::size_of::<SdId128>(), 16);
    assert_eq!(std::mem::align_of::<SdId128>(), 8);
}

#[test]
fn the_public_flag_constants_are_the_declared_ones() {
    assert_eq!(LOCAL_ONLY, 1);
    assert_eq!(RUNTIME_ONLY, 2);
    assert_eq!(SYSTEM, 4);
    assert_eq!(CURRENT_USER, 8);
    assert_eq!(OS_ROOT, 16);
    assert_eq!(ALL_NAMESPACES, 32);
    assert_eq!(INCLUDE_DEFAULT_NAMESPACE, 64);
}

#[test]
fn sd_id128_round_trips_its_bytes_and_prints_hex() {
    let bytes = boot_bytes();
    let id = SdId128::from_bytes(bytes);
    assert_eq!(id.to_bytes(), bytes);
    assert_eq!(format!("{id:?}"), BOOT);
    assert_eq!(id, SdId128::from_bytes(bytes));
    assert_ne!(id, SdId128::from_bytes([0; 16]));
}

#[test]
fn boot_id_is_the_kernels_boot_id() {
    let proc_id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap();
    let expected: String = proc_id.trim().chars().filter(|c| *c != '-').collect();
    assert_eq!(format!("{:?}", boot_id().unwrap()), expected);
}

#[test]
fn monotonic_now_moves_forward_and_matches_the_clock() {
    let first = monotonic_now_usec().unwrap();
    std::thread::sleep(Duration::from_millis(20));
    let second = monotonic_now_usec().unwrap();
    assert!(first > 0);
    assert!(second >= first + 20_000, "{first} then {second}");
    // The same clock as CLOCK_MONOTONIC: a reading taken between two direct readings of
    // that clock lies between them. (Not /proc/uptime: that is CLOCK_BOOTTIME, which
    // drifts away from CLOCK_MONOTONIC whenever the machine or its VM suspends.)
    let clock_usec = || {
        let mut now = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `now` is a valid, writable `timespec`.
        let ret = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
        assert_eq!(ret, 0);
        u64::try_from(now.tv_sec).unwrap() * 1_000_000 + u64::try_from(now.tv_nsec).unwrap() / 1_000
    };
    let before = clock_usec();
    let reading = monotonic_now_usec().unwrap();
    let after = clock_usec();
    assert!(
        before <= reading && reading <= after,
        "{before} <= {reading} <= {after}"
    );
}

#[test]
fn slices_from_libsystemd_pointers() {
    let data = *b"MESSAGE=hello";
    let pointer = data.as_ptr().cast::<c_void>();
    // SAFETY: `pointer` is valid for `data.len()` bytes, and `data` outlives the slice.
    let whole = unsafe { slice_from_libsystemd("call", pointer, data.len()) };
    assert_eq!(whole.unwrap(), b"MESSAGE=hello");
    // SAFETY: a null pointer is allowed with any length.
    let empty = unsafe { slice_from_libsystemd("call", std::ptr::null(), 0) };
    assert_eq!(empty.unwrap(), b"");
    // SAFETY: as above.
    let null_with_length = unsafe { slice_from_libsystemd("call", std::ptr::null(), 5) };
    assert_eq!(null_with_length, Err(Error::sys("call", libc::EBADMSG)));
    // SAFETY: the length is rejected before the pointer is used.
    let too_long = unsafe { slice_from_libsystemd("call", pointer, usize::MAX) };
    assert_eq!(too_long, Err(Error::sys("call", libc::EBADMSG)));
}

#[test]
fn process_results_are_mapped() {
    assert_eq!(process_result(0), Process::Nop);
    assert_eq!(process_result(1), Process::Append);
    assert_eq!(process_result(2), Process::Invalidate);
    assert_eq!(process_result(7), Process::Other(7));
}

#[test]
fn open_directory_errors_carry_the_errno() {
    let dir = tempfile::tempdir().unwrap();
    let missing = RawJournal::open_directory(&path_cstr(&dir.path().join("missing")), 0);
    assert_eq!(
        missing.unwrap_err(),
        Error::sys("sd_journal_open_directory", libc::ENOENT)
    );
    let file = dir.path().join("file");
    std::fs::write(&file, b"x").unwrap();
    let not_a_directory = RawJournal::open_directory(&path_cstr(&file), 0);
    assert_eq!(
        not_a_directory.unwrap_err(),
        Error::sys("sd_journal_open_directory", libc::ENOTDIR)
    );
}

#[test]
fn an_empty_directory_is_a_journal_with_no_entries() {
    let dir = tempfile::tempdir().unwrap();
    let mut journal = open_dir(dir.path());
    assert_eq!(journal.next(), Ok(false));
    assert_eq!(journal.previous(), Ok(false));
    assert_eq!(journal.seek_head(), Ok(()));
    assert_eq!(journal.seek_tail(), Ok(()));
    assert_eq!(journal.seek_realtime_usec(1), Ok(()));
    assert_eq!(
        journal.seek_monotonic_usec(SdId128::from_bytes(boot_bytes()), 1),
        Ok(())
    );
    assert_eq!(journal.next(), Ok(false));
    assert!(journal.data_threshold().unwrap() > 0);
    assert_eq!(journal.process(), Ok(Process::Nop));
    // Local files give no deadline, and the events are "readable".
    assert_eq!(journal.timeout_usec(), Ok(None));
    assert_eq!(journal.events(), Ok(libc::POLLIN as c_int));
    // With no current entry, reading it is an error, not a crash.
    assert!(journal.realtime_usec().is_err());
    assert!(journal.monotonic_usec().is_err());
    assert!(journal.cursor().is_err());
    assert!(journal.get_data(&cstr("MESSAGE")).is_err());
    assert!(journal.enumerate_data().is_err());
    journal.restart_data();
}

#[test]
fn the_journal_fd_is_open_and_stays_the_same() {
    let dir = tempfile::tempdir().unwrap();
    let mut journal = open_dir(dir.path());
    let first = std::os::fd::AsRawFd::as_raw_fd(&journal.fd().unwrap());
    // SAFETY: `fcntl(F_GETFD)` only reads the flags of an fd number.
    assert_ne!(unsafe { libc::fcntl(first, libc::F_GETFD) }, -1);
    assert_eq!(journal.process(), Ok(Process::Nop));
    let second = std::os::fd::AsRawFd::as_raw_fd(&journal.fd().unwrap());
    assert_eq!(first, second);
}

#[test]
fn matches_are_validated_by_libsystemd_and_empty_ones_by_the_wrapper() {
    let dir = tempfile::tempdir().unwrap();
    let mut journal = open_dir(dir.path());
    assert_eq!(journal.add_match(b"_SYSTEMD_UNIT=a.service"), Ok(()));
    assert_eq!(journal.add_match(b"PRIORITY=3"), Ok(()));
    journal.flush_matches();
    assert_eq!(
        journal.add_match(b"lowercase=value"),
        Err(Error::sys("sd_journal_add_match", libc::EINVAL))
    );
    // libsystemd would read an empty match as a C string; the wrapper refuses it.
    assert_eq!(
        journal.add_match(b""),
        Err(Error::invalid_argument("match", "is empty"))
    );
}

#[test]
fn cursors_with_a_nul_byte_cannot_be_built_so_they_never_reach_libsystemd() {
    assert!(CString::new("s=a\0b").is_err());
    let dir = tempfile::tempdir().unwrap();
    let mut journal = open_dir(dir.path());
    assert_eq!(
        journal.seek_cursor(&cstr("garbage")),
        Err(Error::sys("sd_journal_seek_cursor", libc::EINVAL))
    );
}

#[test]
fn a_watch_needs_pollin_in_the_event_mask() {
    use super::watch::require_readable;
    let pollin = c_int::from(libc::POLLIN);
    assert_eq!(require_readable(pollin), Ok(()));
    assert_eq!(
        require_readable(pollin | c_int::from(libc::POLLOUT)),
        Ok(())
    );
    let missing = Err(Error::sys("sd_journal_get_events", libc::EINVAL));
    assert_eq!(require_readable(0), missing);
    assert_eq!(require_readable(c_int::from(libc::POLLOUT)), missing);
}

#[test]
fn a_watch_needs_a_tokio_runtime() {
    let dir = tempfile::tempdir().unwrap();
    let mut journal = open_dir(dir.path());
    let error = JournalWatch::new(&mut journal).unwrap_err();
    assert!(
        matches!(
            error,
            Error::InvalidArgument {
                what: "runtime",
                ..
            }
        ),
        "{error}"
    );
}

#[test]
fn a_watch_works_whichever_is_dropped_first() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        for journal_first in [true, false] {
            let mut journal = open_dir(dir.path());
            let watch = JournalWatch::new(&mut journal).unwrap();
            // Nothing happened in the folder, so the watch is not ready.
            let ready = tokio::time::timeout(
                Duration::from_millis(50),
                poll_fn(|cx| watch.poll_wait(&mut journal, cx)),
            )
            .await;
            assert!(ready.is_err(), "the watch was ready with nothing to report");
            // The watch owns a duplicate of the fd, so neither order closes an fd that the
            // other still uses.
            if journal_first {
                drop(journal);
                drop(watch);
            } else {
                drop(watch);
                drop(journal);
            }
        }
    });
}

#[test]
#[ignore = "needs the test container; run just test"]
fn reads_a_fixture_entry_by_entry() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(dir.path(), "test.journal", 5);
    let mut journal = open_dir(dir.path());
    let threshold = journal.data_threshold().unwrap();
    assert_eq!(threshold, 64 * 1024);

    let mut cursors = Vec::new();
    for i in 0..5_u64 {
        assert_eq!(journal.next(), Ok(true));
        let message = format!("MESSAGE=sys-{i}");
        assert_eq!(
            journal.get_data(&cstr("MESSAGE")).unwrap(),
            message.as_bytes()
        );
        assert_eq!(
            journal.get_data(&cstr("MISSING")),
            Err(Error::sys("sd_journal_get_data", libc::ENOENT))
        );
        assert_eq!(
            journal.realtime_usec().unwrap(),
            1_000_000_000_000_000 + i * 1_000_000
        );
        let (usec, boot) = journal.monotonic_usec().unwrap();
        assert_eq!(usec, 1_000_000 + i * 1_000_000);
        assert_eq!(boot.to_bytes(), boot_bytes());
        cursors.push(journal.cursor().unwrap());

        // Every field of the entry shows up, as NAME=value, and then the end.
        journal.restart_data();
        let mut fields = Vec::new();
        while let Some(data) = journal.enumerate_data().unwrap() {
            fields.push(String::from_utf8_lossy(data).into_owned());
        }
        assert!(fields.contains(&message), "{fields:?}");
        assert!(
            fields.contains(&format!("PRIORITY={}", i % 8)),
            "{fields:?}"
        );
    }
    assert_eq!(journal.next(), Ok(false));

    // A cursor taken from an entry finds that entry again.
    let third = cursors.get(3).unwrap();
    assert_eq!(journal.seek_cursor(third), Ok(()));
    assert_eq!(journal.next(), Ok(true));
    assert_eq!(journal.test_cursor(third), Ok(true));
    assert_eq!(journal.test_cursor(cursors.first().unwrap()), Ok(false));
    assert_eq!(
        journal.get_data(&cstr("MESSAGE")).unwrap(),
        b"MESSAGE=sys-3"
    );

    // Seeks, and a match.
    assert_eq!(journal.seek_tail(), Ok(()));
    assert_eq!(journal.previous(), Ok(true));
    assert_eq!(
        journal.get_data(&cstr("MESSAGE")).unwrap(),
        b"MESSAGE=sys-4"
    );
    assert_eq!(journal.seek_realtime_usec(1_000_000_002_000_000), Ok(()));
    assert_eq!(journal.next(), Ok(true));
    assert_eq!(
        journal.get_data(&cstr("MESSAGE")).unwrap(),
        b"MESSAGE=sys-2"
    );
    // The boot ID is passed by value as the C union: it only finds the entry if the ABI
    // is right.
    assert_eq!(
        journal.seek_monotonic_usec(SdId128::from_bytes(boot_bytes()), 4_000_000),
        Ok(())
    );
    assert_eq!(journal.next(), Ok(true));
    assert_eq!(
        journal.get_data(&cstr("MESSAGE")).unwrap(),
        b"MESSAGE=sys-3"
    );
    journal.flush_matches();
    assert_eq!(journal.seek_head(), Ok(()));
    assert_eq!(journal.add_match(b"_SYSTEMD_UNIT=b.service"), Ok(()));
    assert_eq!(journal.next(), Ok(true));
    assert_eq!(
        journal.get_data(&cstr("MESSAGE")).unwrap(),
        b"MESSAGE=sys-1"
    );

    // The threshold can be set and read back.
    assert_eq!(journal.set_data_threshold(0), Ok(()));
    assert_eq!(journal.data_threshold(), Ok(0));
}

#[test]
#[ignore = "needs the test container; run just test"]
fn get_data_whole_reads_with_threshold_zero_and_puts_the_threshold_back() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(dir.path(), "test.journal", 2);
    let mut journal = open_dir(dir.path());
    let default = journal.data_threshold().unwrap();
    assert_eq!(journal.next(), Ok(true));

    assert_eq!(
        journal.get_data_whole(&cstr("MESSAGE"), default).unwrap(),
        b"MESSAGE=sys-0"
    );
    assert_eq!(journal.data_threshold(), Ok(default));

    // A missing field is ENOENT, and the threshold is restored then too.
    assert_eq!(
        journal.get_data_whole(&cstr("MISSING"), 1234),
        Err(Error::sys("sd_journal_get_data", libc::ENOENT))
    );
    assert_eq!(journal.data_threshold(), Ok(1234));
}

#[test]
#[ignore = "needs the test container; run just test"]
fn a_file_moved_into_the_folder_wakes_the_watch() {
    let staging = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut journal = open_dir(dir.path());
        assert_eq!(journal.next(), Ok(false));
        let watch = JournalWatch::new(&mut journal).unwrap();

        write_fixture(staging.path(), "late.journal", 3);
        std::fs::rename(
            staging.path().join("late.journal"),
            dir.path().join("late.journal"),
        )
        .unwrap();

        let woken = tokio::time::timeout(
            Duration::from_secs(10),
            poll_fn(|cx| watch.poll_wait(&mut journal, cx)),
        )
        .await
        .expect("the watch was not woken within 10 s")
        .unwrap();
        assert!(
            matches!(woken, Process::Append | Process::Invalidate),
            "{woken:?}"
        );
        assert_eq!(journal.next(), Ok(true));
        assert_eq!(
            journal.get_data(&cstr("MESSAGE")).unwrap(),
            b"MESSAGE=sys-0"
        );
    });
}
