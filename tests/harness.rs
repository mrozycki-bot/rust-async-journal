//! Tests of the shared helpers in `tests/common/mod.rs`, so that later phases can rely on
//! them.

#[macro_use]
mod common;

use common::{run_child, with_timeout, FixtureBuilder};

#[test]
#[ignore = "needs the test container; run just test"]
fn the_systemd_version_is_one_of_the_supported_ones() {
    assert!(common::systemd_version() >= 245);
}

#[test]
fn child_exits_with_seven() {
    child_only!();
    std::process::exit(7);
}

#[test]
fn a_child_process_runs_one_test_and_reports_its_exit_code() {
    let output = run_child("child_exits_with_seven", &[], None);
    assert_eq!(output.status.code(), Some(7));
}

#[test]
fn child_reports_its_environment() {
    child_only!();
    println!("CHILD-ENV={:?}", std::env::var("EXTRA_FOR_CHILD").ok());
}

#[test]
fn a_child_gets_the_environment_it_was_given() {
    let output = run_child(
        "child_reports_its_environment",
        &[("EXTRA_FOR_CHILD", "yes")],
        None,
    );
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("CHILD-ENV=Some(\"yes\")"), "{stdout}");
}

#[test]
fn child_reports_its_uid() {
    child_only!();
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let uid_line = status
        .lines()
        .find(|line| line.starts_with("Uid:"))
        .unwrap();
    println!("CHILD-UID={}", uid_line.split_whitespace().nth(1).unwrap());
}

#[test]
#[ignore = "needs the test container; run just test"]
fn a_child_can_run_as_the_unprivileged_user() {
    let tester_uid = std::process::Command::new("id")
        .args(["-u", "tester"])
        .output()
        .unwrap();
    let tester_uid = String::from_utf8(tester_uid.stdout)
        .unwrap()
        .trim()
        .to_owned();
    let output = run_child("child_reports_its_uid", &[], Some("tester"));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(&format!("CHILD-UID={tester_uid}")),
        "{stdout}"
    );
    assert_ne!(tester_uid, "0");
}

#[test]
fn the_fixture_builder_writes_plain_and_binary_safe_values() {
    let export = FixtureBuilder::new()
        .entry(&[
            ("MESSAGE", b"plain"),
            ("BINARY", b"a\nb"),
            ("RAW", &[0xff, 0x00, b'=']),
            ("EMPTY", b""),
        ])
        .export_format();
    let mut expected = Vec::new();
    expected.extend_from_slice(b"MESSAGE=plain\n");
    expected.extend_from_slice(b"BINARY\n\x03\0\0\0\0\0\0\0a\nb\n");
    expected.extend_from_slice(b"RAW\n\x03\0\0\0\0\0\0\0\xff\x00=\n");
    expected.extend_from_slice(b"EMPTY=\n");
    expected.extend_from_slice(b"\n");
    assert_eq!(export, expected);
}

#[test]
#[ignore = "needs the test container; run just test"]
fn the_fixture_builder_makes_a_journal_file() {
    let dir = tempfile::tempdir().unwrap();
    FixtureBuilder::standard("harness", 10, 1_000_000_000_000_000)
        .write(dir.path(), "test.journal");
    let bytes = std::fs::read(dir.path().join("test.journal")).unwrap();
    assert_eq!(bytes.get(..8), Some(&b"LPKSHHRH"[..]));
    let contains = |needle: &[u8]| bytes.windows(needle.len()).any(|window| window == needle);
    assert!(contains(b"MESSAGE=harness-9"));
    assert!(contains(b"_SYSTEMD_UNIT=b.service"));
}

#[test]
#[ignore = "needs the test container; run just test"]
fn the_fixture_builder_keeps_binary_values_byte_for_byte() {
    let dir = tempfile::tempdir().unwrap();
    let value: &[u8] = b"line one\nline two\xff\x00end";
    FixtureBuilder::new()
        .entry(&[
            ("__REALTIME_TIMESTAMP", b"1000000000000000"),
            ("_BOOT_ID", common::STANDARD_BOOT.as_bytes()),
            ("MESSAGE", b"binary"),
            ("BLOB", value),
        ])
        .write(dir.path(), "blob.journal");
    let bytes = std::fs::read(dir.path().join("blob.journal")).unwrap();
    assert!(bytes.windows(value.len()).any(|window| window == value));
}

#[tokio::test]
async fn with_timeout_returns_the_output_of_a_fast_future() {
    assert_eq!(with_timeout(async { 42 }).await, 42);
}
