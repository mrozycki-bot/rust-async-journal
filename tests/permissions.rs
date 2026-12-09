//! What `open_system` returns to a user without root (PLAN.md 5.12, DESIGN.md 4.7 and 6.10).
//! The reading happens in child processes that run as the unprivileged user `tester`: once
//! without extra groups, once with the group `systemd-journal`.
//!
//! The entries to find are written by root (they are in the system journal) and by `tester`
//! (journald puts them in `user-<uid>.journal`, which `open_system` leaves out).

#[macro_use]
mod common;

use std::process::{Command, Output};
use std::time::{Duration, Instant};

use async_journal::{Journal, Namespace};
use common::{
    child_command, is_pending, message_of, read_messages, run_child, with_long_timeout, LiveWriter,
    User,
};

const ENTRIES: usize = 3;

fn stdout_of(output: &Output) -> String {
    assert!(
        output.status.success(),
        "the child failed: {}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// The value of the line `<key>=<value>` in a child's output.
fn reported(stdout: &str, key: &str) -> String {
    stdout
        .lines()
        .find_map(|line| line.strip_prefix(&format!("{key}=")))
        .unwrap_or_else(|| panic!("no {key}= in the output of the child:\n{stdout}"))
        .to_owned()
}

fn entries_with(id: &str) -> usize {
    // Root reads everything there is, whatever `open_system` leaves out, through journalctl.
    let output = Command::new("journalctl")
        .args(["--no-pager", "--output=cat", &format!("TEST_ID={id}")])
        .output()
        .expect("run journalctl");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| !line.starts_with("-- "))
        .count()
}

/// Sends the entries (root's, and `tester`'s through a child process), waits until journald
/// has written all of them, and returns the `TEST_ID` of root's and of `tester`'s.
fn write_entries() -> (String, String) {
    let writer = LiveWriter::new(None);
    for i in 0..ENTRIES {
        writer.send_message(&format!("root-{i}"));
    }
    let output = run_child(
        "child_writes_entries_as_tester",
        &[("ENTRIES", &ENTRIES.to_string())],
        Some("tester"),
    );
    let own_id = reported(&stdout_of(&output), "TEST_ID");
    let root_id = writer.test_id().to_owned();

    let start = Instant::now();
    while entries_with(&root_id) < ENTRIES || entries_with(&own_id) < ENTRIES {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "journald did not write the entries within 10 s"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    (root_id, own_id)
}

/// Runs in a child process, as `tester`: sends entries to journald.
#[test]
fn child_writes_entries_as_tester() {
    child_only!();
    let count: usize = std::env::var("ENTRIES").unwrap().parse().unwrap();
    let writer = LiveWriter::new(None);
    for i in 0..count {
        writer.send_message(&format!("own-{i}"));
    }
    // The harness has printed "test <name> ... " on this line already.
    println!("\nTEST_ID={}", writer.test_id());
}

/// Runs in a child process: opens the system journal, as whoever the child runs as, and
/// reports how many entries of root's and of its own the stream returns, and what the
/// error rule shows: no `Err` item, ever.
#[tokio::test]
async fn child_counts_what_it_can_read() {
    child_only!();
    let count = |id: String| async move {
        let mut journal = Journal::open_system(Namespace::Default).unwrap();
        journal.add_filter(LiveWriter::filter_for(&id)).unwrap();
        let entries = read_messages(journal).await;
        // The same through `follow()`: no entry, and no error either; it just waits.
        let mut journal = Journal::open_system(Namespace::Default).unwrap();
        journal.add_filter(LiveWriter::filter_for(&id)).unwrap();
        let mut stream = journal.follow(message_of);
        let followed = if entries.is_empty() {
            assert!(
                is_pending(&mut stream, Duration::from_millis(300)).await,
                "follow() returned something where entries() returned nothing"
            );
            0
        } else {
            entries.len()
        };
        (entries.len(), followed)
    };
    let (root_id, own_id) = (
        std::env::var("ROOT_ID").unwrap(),
        std::env::var("OWN_ID").unwrap(),
    );
    let (root, root_followed) = with_long_timeout(count(root_id)).await;
    let (own, own_followed) = with_long_timeout(count(own_id)).await;
    assert_eq!((root, own), (root_followed, own_followed));
    // The harness has printed "test <name> ... " on this line already.
    println!("\nROOT={root}");
    println!("OWN={own}");
}

/// What the child that reads the journal found, run as `tester` with these groups.
fn counts_as_tester(groups: &[&str], root_id: &str, own_id: &str) -> (usize, usize) {
    let mut command = child_command(
        "child_counts_what_it_can_read",
        &[("ROOT_ID", root_id), ("OWN_ID", own_id)],
        Some(User {
            name: "tester",
            groups,
        }),
        &[],
    );
    let output = command.output().expect("start the child process");
    let stdout = stdout_of(&output);
    (
        reported(&stdout, "ROOT").parse().unwrap(),
        reported(&stdout, "OWN").parse().unwrap(),
    )
}

#[test]
#[ignore = "needs the test container; run just test"]
fn without_extra_groups_open_succeeds_and_returns_nothing_at_all() {
    let (root_id, own_id) = write_entries();
    // Neither root's entries, nor the user's own: those are in the user's own journal file,
    // which `SD_JOURNAL_SYSTEM` leaves out.
    assert_eq!(counts_as_tester(&[], &root_id, &own_id), (0, 0));
}

#[test]
#[ignore = "needs the test container; run just test"]
fn with_the_journal_group_the_system_journal_is_returned_but_not_the_users_own_entries() {
    let (root_id, own_id) = write_entries();
    assert_eq!(
        counts_as_tester(&["systemd-journal"], &root_id, &own_id),
        (ENTRIES, 0)
    );
}

#[test]
#[ignore = "needs the test container; run just test"]
fn root_gets_the_system_journal_and_not_the_per_user_files_either() {
    // The control: the entries of `tester` do exist (`write_entries` saw them), and root can
    // read every file, yet `open_system` leaves the per-user files out, whoever asks.
    let (root_id, own_id) = write_entries();
    let count = |id: String| {
        let mut journal = Journal::open_system(Namespace::Default).unwrap();
        journal.add_filter(LiveWriter::filter_for(&id)).unwrap();
        futures::executor::block_on(read_messages(journal)).len()
    };
    let (root, own) = (count(root_id), count(own_id));
    assert_eq!((root, own), (ENTRIES, 0));
}
