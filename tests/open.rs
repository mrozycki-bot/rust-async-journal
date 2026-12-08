//! Opening a journal (PLAN.md 5.1): `open_directory` on the folders of check V4 (DESIGN.md
//! 6.8), a path with a NUL byte, and `open_system` with every `Namespace`.

#[macro_use]
mod common;

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::PermissionsExt;

use async_journal::{Error, Journal, Namespace};
use common::{messages, standard_where, FixtureBuilder, FIRST_USEC};

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn a_folder_with_a_fixture_opens_and_its_entries_can_be_read() {
    let dir = common::standard_dir("open", 10, FIRST_USEC);
    let journal = Journal::open_directory(dir.path()).unwrap();
    assert_eq!(
        messages(journal).await,
        standard_where("open", 10, |_| true)
    );
}

#[test]
fn a_missing_path_is_enoent() {
    let dir = tempfile::tempdir().unwrap();
    let error = Journal::open_directory(dir.path().join("missing")).unwrap_err();
    assert_eq!(
        error,
        Error::Sys {
            call: "sd_journal_open_directory",
            errno: libc::ENOENT
        }
    );
}

#[test]
fn a_regular_file_is_enotdir() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("file");
    std::fs::write(&file, b"not a folder").unwrap();
    let error = Journal::open_directory(&file).unwrap_err();
    assert_eq!(
        error,
        Error::Sys {
            call: "sd_journal_open_directory",
            errno: libc::ENOTDIR
        }
    );
}

#[tokio::test]
async fn an_empty_folder_opens_and_has_no_entries() {
    let dir = tempfile::tempdir().unwrap();
    let journal = Journal::open_directory(dir.path()).unwrap();
    assert_eq!(messages(journal).await, Vec::<String>::new());
}

#[tokio::test]
async fn a_folder_with_only_a_garbage_journal_file_opens_and_has_no_entries() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("bad.journal"), vec![0x5a_u8; 4096]).unwrap();
    let journal = Journal::open_directory(dir.path()).unwrap();
    assert_eq!(messages(journal).await, Vec::<String>::new());
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn a_garbage_journal_file_next_to_a_good_one_does_not_hide_its_entries() {
    let dir = tempfile::tempdir().unwrap();
    FixtureBuilder::standard("good", 10, FIRST_USEC).write(dir.path(), "good.journal");
    std::fs::write(dir.path().join("bad.journal"), vec![0xa5_u8; 8192]).unwrap();
    std::fs::write(dir.path().join("empty.journal"), b"").unwrap();
    let journal = Journal::open_directory(dir.path()).unwrap();
    assert_eq!(
        messages(journal).await,
        standard_where("good", 10, |_| true)
    );
}

#[test]
fn a_path_with_a_nul_byte_is_invalid_argument() {
    let path = OsString::from_vec(b"/tmp/with\0nul".to_vec());
    let error = Journal::open_directory(path).unwrap_err();
    assert_eq!(
        error,
        Error::InvalidArgument {
            what: "path",
            reason: "contains a NUL byte"
        }
    );
    assert_eq!(error.errno(), None);
}

/// The folder of the next test: a good fixture in a folder that only root can read, inside
/// a folder everyone can enter.
fn unreadable_folder() -> tempfile::TempDir {
    let outer = tempfile::tempdir().unwrap();
    // `tempdir` makes the folder private to root; the child runs as another user.
    std::fs::set_permissions(outer.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    let inner = outer.path().join("unreadable");
    std::fs::create_dir(&inner).unwrap();
    FixtureBuilder::standard("hidden", 3, FIRST_USEC).write(&inner, "ok.journal");
    std::fs::set_permissions(&inner, std::fs::Permissions::from_mode(0o700)).unwrap();
    outer
}

#[test]
fn child_opens_the_unreadable_folder() {
    child_only!();
    let path = std::env::var("ASYNC_JOURNAL_TEST_FOLDER").unwrap();
    match Journal::open_directory(path) {
        Ok(_) => println!("OPEN=ok"),
        Err(error) => println!("OPEN=err {error:?}"),
    }
}

#[test]
#[ignore = "needs the test container; run just test"]
fn a_folder_the_caller_cannot_read_is_eacces() {
    let outer = unreadable_folder();
    let inner = outer.path().join("unreadable");
    let inner = inner.to_str().unwrap();
    let output = common::run_child(
        "child_opens_the_unreadable_folder",
        &[("ASYNC_JOURNAL_TEST_FOLDER", inner)],
        Some("tester"),
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let expected = Error::Sys {
        call: "sd_journal_open_directory",
        errno: libc::EACCES,
    };
    assert!(
        stdout.contains(&format!("OPEN=err {expected:?}")),
        "{stdout}"
    );
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn the_same_folder_is_readable_by_root() {
    let outer = unreadable_folder();
    let journal = Journal::open_directory(outer.path().join("unreadable")).unwrap();
    assert_eq!(
        messages(journal).await,
        standard_where("hidden", 3, |_| true)
    );
}

#[test]
#[ignore = "needs the test container; run just test"]
fn open_system_works_with_every_namespace() {
    for namespace in [
        Namespace::Default,
        Namespace::Named("ns1".to_owned()),
        Namespace::NamedAndDefault("ns1".to_owned()),
        Namespace::All,
        // A namespace that does not exist opens without an error (DESIGN.md 6.7).
        Namespace::Named("does-not-exist".to_owned()),
    ] {
        Journal::open_system(namespace.clone())
            .unwrap_or_else(|error| panic!("{namespace:?}: {error}"));
    }
}

#[test]
fn names_that_can_never_be_a_namespace_are_invalid_arguments() {
    for name in ["", ".", "..", "a/b", "/", "with\0nul"] {
        for namespace in [
            Namespace::Named(name.to_owned()),
            Namespace::NamedAndDefault(name.to_owned()),
        ] {
            let error = Journal::open_system(namespace.clone()).unwrap_err();
            assert!(
                matches!(
                    error,
                    Error::InvalidArgument {
                        what: "namespace",
                        ..
                    }
                ),
                "{namespace:?}: {error:?}"
            );
        }
    }
}
