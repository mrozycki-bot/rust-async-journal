//! Damaged journal files: no panic on bad data (PLAN.md 5.6, DESIGN.md 4.6, 6.4 and 6.14).
//!
//! Every damaged file is read in a child process (`child_only!`, `run_child`'s way of
//! starting one), so that a crash inside libsystemd, which Rust cannot catch, is told apart
//! from a Rust panic (PLAN.md B4): the parent looks at the child's exit status.
//!
//! - exit 0: the report is checked (for the exact cases, against DESIGN.md 6.4 and V8/V11);
//! - exit 101: the library panicked. Always a failure;
//! - killed by a signal: a crash inside libsystemd. A failure unless the case is in
//!   `KNOWN_LIBSYSTEMD_CRASHES`, which starts empty and gets an entry only with the project
//!   owner's explicit permission (CONTRIBUTING.md section 5);
//! - any other exit code (which is what Valgrind and AddressSanitizer use for a memory
//!   error): a failure;
//! - still running after 30 s: killed, and a failure.
//!
//! To read a damaged file by hand (for example one kept by a failing fuzz case), run the
//! child's test on its folder: `ASYNC_JOURNAL_CHILD=1 ASYNC_JOURNAL_CORRUPT_DIR=<folder>
//! cargo test --test corrupt -- --exact read_pass_child --include-ignored --nocapture`.
//!
//! A child that exits 0 but wrote "panicked at" to stderr also fails: a panic that did not
//! end the process (in a thread or task started by the library) must not go unnoticed.
//!
//! The child (`read_pass_child`) makes no assertions of its own, because a failed assertion
//! would also exit with 101. It prints what each call returned as lines of tab-separated
//! text and exits 0. The parent compares the report with the expected results only for the
//! exact cases of PLAN.md 5.6; for every other pass and case the report is kept for
//! diagnosis, so no expectation can end up written to match what the code does.

#[macro_use]
mod common;

use std::collections::BTreeMap;
use std::fs::File;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use async_journal::{EntryRef, Error, FieldName, FieldRef, Filter, Journal, Priority, SeekTo};
use common::{
    boot_id, child_command, systemd_version, Corrupt, FixtureBuilder, HeaderField, FIRST_USEC,
    STANDARD_BOOT,
};
use futures::{Stream, StreamExt};

/// A child that is still running after this long is killed, and the case fails.
const CASE_TIMEOUT: Duration = Duration::from_secs(30);
/// At most this many stream items per pass. Reaching it fails the test: the error rule of
/// A10 rules out endless streams of errors (PLAN.md 5.6).
const PASS_ITEM_CAP: usize = 100_000;
/// How long the child follows the damaged folder, so that `sd_journal_process` runs too.
const FOLLOW_TIME: Duration = Duration::from_millis(200);
/// Only the first this many items of a pass are printed (the count goes on), so that a runaway
/// stream cannot fill the disk or the parent's memory before it reaches `PASS_ITEM_CAP`.
const PASS_PRINT_CAP: usize = 1_000;
/// At most this many `Filter::field` passes per child (one per distinct field name).
const NAME_FILTER_CAP: usize = 16;

/// The folder the child reads, and the cursor of entry 3 of the undamaged fixture.
const ENV_DIR: &str = "ASYNC_JOURNAL_CORRUPT_DIR";
const ENV_CURSOR: &str = "ASYNC_JOURNAL_CORRUPT_CURSOR";
/// The folder the followed-folder child follows, and the one with the files it moves in.
const ENV_FOLLOW_DIR: &str = "ASYNC_JOURNAL_CORRUPT_FOLLOW_DIR";
const ENV_STAGING_DIR: &str = "ASYNC_JOURNAL_CORRUPT_STAGING_DIR";

/// A crash inside libsystemd that the project owner has approved.
struct KnownCrash {
    /// The case, as the failure message names it (for example `"fuzz seed 1234"`).
    case: &'static str,
    /// The systemd version it happens on.
    systemd: u32,
    /// The signal the child was killed by.
    signal: i32,
    /// A short explanation.
    why: &'static str,
}

// The one approved entry (for-owner-review.md, notes 71 and 72; the owner approved it in chat).
// More entries only with the project owner's explicit permission (CONTRIBUTING.md section 5),
// in the same change as the approved list in tests/standards.rs.
const KNOWN_LIBSYSTEMD_CRASHES: &[KnownCrash] = &[KnownCrash {
    case: "header data_hash_table_size = u64::MAX",
    systemd: 245,
    signal: 11,
    why: "systemd 245 reads a wild address in sd_journal_next when a match is set and the header field data_hash_table_size has its top bit set; 255 and later do not crash (DESIGN.md 6.20)",
}];

fn known_crash(case: &str, signal: i32) -> Option<&'static KnownCrash> {
    known_crash_in(KNOWN_LIBSYSTEMD_CRASHES, case, systemd_version(), signal)
}

/// `known_crash` for a given list and systemd version: an entry excuses a crash only on the
/// version it names, so a crash in the same case on any other version still fails.
fn known_crash_in<'a>(
    list: &'a [KnownCrash],
    case: &str,
    version: u32,
    signal: i32,
) -> Option<&'a KnownCrash> {
    list.iter()
        .find(|known| known.case == case && known.systemd == version && known.signal == signal)
}

// ---------------------------------------------------------------------------------------
// The child: a full read pass over a folder of damaged files.

/// `sd_journal_get_data` and friends, as `call/errno`: stable text for the parent to compare.
fn err_code(error: &Error) -> String {
    match error {
        Error::Sys { call, errno } => format!("{call}/{errno}"),
        Error::InvalidArgument { what, .. } => format!("invalid/{what}"),
        _ => "other".to_owned(),
    }
}

fn show<T>(result: async_journal::Result<T>, value: impl FnOnce(T) -> String) -> String {
    match result {
        Ok(v) => format!("ok:{}", value(v)),
        Err(error) => format!("err:{}", err_code(&error)),
    }
}

/// A field as `ok:"text"` (the value, lossy and escaped, so it cannot contain a tab or a
/// newline), `ok:none`, or `err:call/errno`.
fn field_text(result: async_journal::Result<Option<FieldRef<'_>>>) -> String {
    show(result, |field| match field {
        Some(field) => format!("{:?}", String::from_utf8_lossy(field.value())),
        None => "none".to_owned(),
    })
}

/// What one entry returned from every read call, and a filter for each of its fields.
struct Described {
    line: String,
    filters: Vec<(Vec<u8>, Filter)>,
}

fn describe(entry: &mut EntryRef<'_>) -> Described {
    let realtime = show(entry.realtime_usec(), |usec| usec.to_string());
    let monotonic = show(entry.monotonic_usec(), |(usec, boot)| {
        format!("{usec}/{boot}")
    });
    let cursor = show(entry.cursor(), |cursor| format!("{cursor:?}"));
    let message = field_text(entry.field(FieldName::MESSAGE));
    let whole = field_text(entry.field_whole(FieldName::MESSAGE));
    let priority = field_text(entry.field(FieldName::PRIORITY));
    let unit = field_text(entry.field(FieldName::SYSTEMD_UNIT));
    let mut count = 0_usize;
    let mut filters = Vec::new();
    let fields = entry.for_each_field(|name, value| {
        count += 1;
        // A filter from a name read out of the entry, unchecked, whatever the bytes are.
        filters.push((
            name.as_bytes().to_vec(),
            Filter::new().field(name, value.value().to_vec()),
        ));
    });
    let fields = match fields {
        Ok(()) => format!("{count}:ok"),
        Err(error) => format!("{count}:err:{}", err_code(&error)),
    };
    Described {
        line: format!(
            "rt={realtime}\tmono={monotonic}\tcursor={cursor}\tmsg={message}\twhole={whole}\tprio={priority}\tunit={unit}\tfields={fields}"
        ),
        filters,
    }
}

/// Prints every item of `stream` as `ITEM` or `ERR` lines, and returns why it stopped:
/// `ended` (the stream ended), or `cap` (more than `PASS_ITEM_CAP` items). The filters of the
/// fields it saw are added to `filters`, one per distinct name.
async fn drain<S>(
    pass: &str,
    stream: &mut S,
    items: &mut usize,
    filters: &mut Vec<(Vec<u8>, Filter)>,
) -> &'static str
where
    S: Stream<Item = async_journal::Result<Described>> + Unpin,
{
    loop {
        let Some(item) = stream.next().await else {
            return "ended";
        };
        *items += 1;
        if *items > PASS_ITEM_CAP {
            return "cap";
        }
        let print = *items <= PASS_PRINT_CAP;
        match item {
            Ok(described) => {
                if print {
                    println!("ITEM\t{pass}\t{}", described.line);
                }
                for (name, filter) in described.filters {
                    if filters.len() < NAME_FILTER_CAP && !filters.iter().any(|(n, _)| *n == name) {
                        filters.push((name, filter));
                    }
                }
            }
            Err(error) if print => println!("ERR\t{pass}\t{}", err_code(&error)),
            Err(_) => {}
        }
    }
}

/// Reads `journal` to its end with `entries()`.
async fn read_pass(pass: &str, journal: Journal) -> Vec<(Vec<u8>, Filter)> {
    let mut stream = journal.entries(|entry| Ok(describe(entry)));
    let mut items = 0;
    let mut filters = Vec::new();
    let why = drain(pass, &mut stream, &mut items, &mut filters).await;
    println!("END\t{pass}\t{why}\t{items}");
    filters
}

/// `follow()` for `FOLLOW_TIME`: the backlog, then waiting, so that the `sd_journal_process`
/// path runs. `waiting` is the expected way for it to stop.
async fn follow_pass(pass: &str, journal: Journal) {
    let mut stream = journal.follow(|entry| Ok(describe(entry)));
    let mut items = 0;
    let mut filters = Vec::new();
    let why = tokio::time::timeout(
        FOLLOW_TIME,
        drain(pass, &mut stream, &mut items, &mut filters),
    )
    .await
    .unwrap_or("waiting");
    println!("END\t{pass}\t{why}\t{items}");
}

fn open(pass: &str, dir: &Path) -> Option<Journal> {
    match Journal::open_directory(dir) {
        Ok(journal) => {
            println!("OPEN\t{pass}\tok");
            Some(journal)
        }
        Err(error) => {
            println!("OPEN\t{pass}\terr:{}", err_code(&error));
            None
        }
    }
}

/// The child of every case: a full read pass over the folder in `ENV_DIR` (PLAN.md 5.6).
/// It asserts nothing, so that exit code 101 can only mean that the library panicked.
#[tokio::test]
async fn read_pass_child() {
    child_only!();
    // libtest has printed "test read_pass_child ... " without a newline; start a new line.
    println!();
    let dir = PathBuf::from(std::env::var_os(ENV_DIR).expect("the folder to read"));
    let cursor = std::env::var(ENV_CURSOR).unwrap_or_default();

    // entries() with no filter, with a unit filter, and with a priority filter.
    let mut name_filters = Vec::new();
    if let Some(journal) = open("all", &dir) {
        name_filters = read_pass("all", journal).await;
    }
    if let Some(mut journal) = open("unit-b", &dir) {
        println!(
            "FILTER\tunit-b\t{}",
            show(journal.add_filter(Filter::new().unit("b.service")), |()| {
                String::new()
            })
        );
        read_pass("unit-b", journal).await;
    }
    if let Some(mut journal) = open("prio-err", &dir) {
        let added = journal.add_filter(Filter::new().priority_at_most(Priority::Err));
        println!("FILTER\tprio-err\t{}", show(added, |()| String::new()));
        read_pass("prio-err", journal).await;
    }

    // A filter from every field name the entries returned, on a fresh journal.
    for (index, (name, filter)) in name_filters.into_iter().enumerate() {
        let pass = format!("name-{index}");
        if let Some(mut journal) = open(&pass, &dir) {
            let added = journal.add_filter(filter);
            println!(
                "FILTER\t{pass}\t{:?}\t{}",
                String::from_utf8_lossy(&name),
                show(added, |()| String::new())
            );
            read_pass(&pass, journal).await;
        }
    }

    // Every kind of seek.
    let mut seeks = vec![
        ("head", SeekTo::Head),
        ("tail", SeekTo::Tail),
        ("realtime", SeekTo::Realtime(FIRST_USEC + 3_000_000)),
        ("realtime-0", SeekTo::Realtime(0)),
        ("realtime-max", SeekTo::Realtime(u64::MAX)),
        (
            "monotonic",
            SeekTo::Monotonic {
                boot_id: boot_id(STANDARD_BOOT),
                usec: 3_500_000,
            },
        ),
    ];
    if !cursor.is_empty() {
        seeks.push(("cursor", SeekTo::Cursor(cursor)));
    }
    for (name, seek) in seeks {
        let pass = format!("seek-{name}");
        if let Some(mut journal) = open(&pass, &dir) {
            println!(
                "SEEK\t{pass}\t{}",
                show(journal.seek(seek), |()| String::new())
            );
            read_pass(&pass, journal).await;
        }
    }

    // follow() for 200 ms.
    if let Some(journal) = open("follow", &dir) {
        follow_pass("follow", journal).await;
    }
    println!("DONE");
}

// ---------------------------------------------------------------------------------------
// The parent: run a child, judge its exit status, parse its report.

/// What a finished child left behind.
struct Outcome {
    status: ExitStatus,
    timed_out: bool,
    stdout: String,
    stderr: String,
}

/// Runs the test `test_name` of this binary in a child process with `env`, kills it after
/// `CASE_TIMEOUT`, and returns its exit status and output. The output goes to files in
/// `out_dir` (not pipes), so a child that prints a lot cannot block.
fn run_in_child(test_name: &str, env: &[(&str, &str)], out_dir: &Path) -> Outcome {
    let stdout_path = out_dir.join("stdout.txt");
    let stderr_path = out_dir.join("stderr.txt");
    let mut child = child_command(test_name, env, None, &[])
        .stdout(Stdio::from(
            File::create(&stdout_path).expect("create the stdout file"),
        ))
        .stderr(Stdio::from(
            File::create(&stderr_path).expect("create the stderr file"),
        ))
        .spawn()
        .expect("start the child process");
    let start = Instant::now();
    let mut timed_out = false;
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait for the child") {
            break status;
        }
        if start.elapsed() > CASE_TIMEOUT {
            timed_out = true;
            child.kill().expect("kill the child that ran too long");
            break child.wait().expect("wait for the killed child");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    Outcome {
        status,
        timed_out,
        stdout: String::from_utf8_lossy(&std::fs::read(&stdout_path).unwrap_or_default())
            .into_owned(),
        stderr: String::from_utf8_lossy(&std::fs::read(&stderr_path).unwrap_or_default())
            .into_owned(),
    }
}

/// The last `lines` lines of `text`, indented.
fn tail(text: &str, lines: usize) -> String {
    let all: Vec<&str> = text.lines().collect();
    let from = all.len().saturating_sub(lines);
    all[from..]
        .iter()
        .map(|line| format!("    {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Judges the exit status of a child (the list at the top of this file). `Ok(Some(stdout))`
/// is a normal exit, `Ok(None)` a crash in `KNOWN_LIBSYSTEMD_CRASHES`.
fn judge(case: &str, outcome: &Outcome) -> Result<Option<String>, String> {
    let evidence = format!(
        "  report (last 12 lines):\n{}\n  stderr (last 12 lines):\n{}",
        tail(&outcome.stdout, 12),
        tail(&outcome.stderr, 12)
    );
    if outcome.timed_out {
        return Err(format!(
            "{case}: the child was still running after {CASE_TIMEOUT:?} and was killed\n{evidence}"
        ));
    }
    match (outcome.status.code(), outcome.status.signal()) {
        (Some(0), _) if outcome.stderr.contains("panicked at") => Err(format!(
            "{case}: the child exited with code 0 but a Rust panic was reported on its stderr\n{evidence}"
        )),
        (Some(0), _) => Ok(Some(outcome.stdout.clone())),
        (Some(101), _) => Err(format!(
            "{case}: RUST PANIC in the library (child exit code 101)\n{evidence}"
        )),
        (Some(code), _) => Err(format!(
            "{case}: the child exited with code {code} (not 0 and not 101; Valgrind and AddressSanitizer report memory errors this way)\n{evidence}"
        )),
        (None, Some(signal)) => match known_crash(case, signal) {
            Some(known) => {
                println!("{case}: known libsystemd crash, signal {signal} on systemd {}: {}", known.systemd, known.why);
                Ok(None)
            }
            None => Err(format!(
                "{case}: the child was killed by signal {signal}: a crash inside libsystemd (or an abort), not in KNOWN_LIBSYSTEMD_CRASHES\n{evidence}"
            )),
        },
        (None, None) => Err(format!("{case}: the child has no exit code and no signal\n{evidence}")),
    }
}

/// One line of a pass: an entry with what each call returned, or an error item.
#[derive(Debug)]
enum Line {
    Item(BTreeMap<String, String>),
    Error(String),
}

#[derive(Debug, Default)]
struct Pass {
    open: Option<String>,
    lines: Vec<Line>,
    /// How the pass stopped (`ended`, `cap`, `waiting`) and how many items it read.
    end: Option<(String, usize)>,
}

impl Pass {
    fn items(&self) -> Vec<&BTreeMap<String, String>> {
        self.lines
            .iter()
            .filter_map(|line| match line {
                Line::Item(item) => Some(item),
                Line::Error(_) => None,
            })
            .collect()
    }

    fn errors(&self) -> Vec<&str> {
        self.lines
            .iter()
            .filter_map(|line| match line {
                Line::Error(code) => Some(code.as_str()),
                Line::Item(_) => None,
            })
            .collect()
    }
}

#[derive(Debug, Default)]
struct Report {
    passes: BTreeMap<String, Pass>,
    done: bool,
}

fn parse_report(stdout: &str) -> Report {
    let mut report = Report::default();
    for line in stdout.lines() {
        let mut parts = line.split('\t');
        let Some(kind) = parts.next() else { continue };
        if kind == "DONE" {
            report.done = true;
            continue;
        }
        let Some(pass) = parts.next() else { continue };
        let entry = report.passes.entry(pass.to_owned()).or_default();
        match kind {
            "OPEN" => entry.open = parts.next().map(str::to_owned),
            "ITEM" => entry.lines.push(Line::Item(
                parts
                    .filter_map(|part| part.split_once('='))
                    .map(|(key, value)| (key.to_owned(), value.to_owned()))
                    .collect(),
            )),
            "ERR" => entry
                .lines
                .push(Line::Error(parts.next().unwrap_or_default().to_owned())),
            "END" => {
                let why = parts.next().unwrap_or_default().to_owned();
                let items = parts.next().and_then(|n| n.parse().ok()).unwrap_or(0);
                entry.end = Some((why, items));
            }
            _ => {}
        }
    }
    report
}

/// A temporary folder for one case: `journal/` holds the files the child reads, `out/` its
/// output.
struct CaseDir {
    _root: tempfile::TempDir,
    journal: PathBuf,
    out: PathBuf,
}

impl CaseDir {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("create a temporary folder");
        let journal = root.path().join("journal");
        let out = root.path().join("out");
        std::fs::create_dir(&journal).expect("create the journal folder");
        std::fs::create_dir(&out).expect("create the output folder");
        CaseDir {
            _root: root,
            journal,
            out,
        }
    }
}

/// Reads `case.journal` in a child, and returns its report: `Ok(None)` for an approved
/// crash. The report must be complete (it ends with `DONE`) and no pass may reach the cap.
fn read_in_child(name: &str, case: &CaseDir, cursor: &str) -> Result<Option<Report>, String> {
    let dir = case.journal.to_string_lossy().into_owned();
    let outcome = run_in_child(
        "read_pass_child",
        &[(ENV_DIR, &dir), (ENV_CURSOR, cursor)],
        &case.out,
    );
    let Some(stdout) = judge(name, &outcome)? else {
        return Ok(None);
    };
    let report = parse_report(&stdout);
    if !report.done {
        return Err(format!(
            "{name}: the child exited with 0 but its report has no DONE line\n  report (last 12 lines):\n{}",
            tail(&stdout, 12)
        ));
    }
    for (pass, data) in &report.passes {
        if matches!(&data.end, Some((why, _)) if why == "cap") {
            return Err(format!(
                "{name}: the pass {pass} reached {PASS_ITEM_CAP} items: an endless stream (the error rule of A10 rules that out)"
            ));
        }
    }
    Ok(Some(report))
}

// ---------------------------------------------------------------------------------------
// Fixtures

/// An undamaged fixture, made once per test process: the bytes of the file, the cursor of its
/// entry 3, and the offsets of its non-zero words (where random damage aims).
struct Fixture {
    bytes: Vec<u8>,
    cursor: String,
    live_words: Vec<usize>,
}

fn make_fixture(count: u64) -> Fixture {
    let dir = tempfile::tempdir().expect("create a temporary folder");
    FixtureBuilder::standard("e", count, FIRST_USEC).write(dir.path(), "test.journal");
    let corrupt = Corrupt::from_file(&dir.path().join("test.journal"));
    let journal = Journal::open_directory(dir.path()).expect("open the undamaged fixture");
    // The first four entries are enough, and a bounded read cannot run away.
    let cursors: Vec<String> = futures::executor::block_on(
        journal
            .entries(|entry| entry.cursor())
            .take(4)
            .collect::<Vec<_>>(),
    )
    .into_iter()
    .map(|cursor| cursor.expect("the cursor of an entry of the undamaged fixture"))
    .collect();
    Fixture {
        live_words: corrupt.live_words(),
        bytes: corrupt.bytes().to_vec(),
        cursor: cursors.get(3).cloned().expect("the fixture has entry 3"),
    }
}

/// The standard 10-entry fixture of the exact cases (entry `i` is `e-i`, `i` seconds after
/// `FIRST_USEC`).
fn small() -> &'static Fixture {
    static FIXTURE: OnceLock<Fixture> = OnceLock::new();
    FIXTURE.get_or_init(|| make_fixture(10))
}

/// The standard 50-entry fixture of the fuzz run.
fn large() -> &'static Fixture {
    static FIXTURE: OnceLock<Fixture> = OnceLock::new();
    FIXTURE.get_or_init(|| make_fixture(50))
}

/// The realtime of entry `i` of the standard fixtures.
fn realtime_of(i: u64) -> u64 {
    FIRST_USEC + i * 1_000_000
}

/// A case with one damaged copy of the small fixture, named `test.journal`.
fn damaged_small(damage: impl FnOnce(&mut Corrupt)) -> CaseDir {
    let mut corrupt = Corrupt::new(small().bytes.clone());
    damage(&mut corrupt);
    let case = CaseDir::new();
    corrupt.write_to(&case.journal.join("test.journal"));
    case
}

// ---------------------------------------------------------------------------------------
// Expectations of the exact cases

fn pass<'r>(report: &'r Report, name: &str) -> &'r Pass {
    report
        .passes
        .get(name)
        .unwrap_or_else(|| panic!("the report has no pass {name}: {:?}", report.passes.keys()))
}

/// The pass read exactly these messages (as `MESSAGE` read through `field`), in this order,
/// with no error item, and then ended.
fn expect_messages(report: &Report, name: &str, expected: &[&str]) {
    let pass = pass(report, name);
    assert_eq!(pass.open.as_deref(), Some("ok"), "pass {name}: open");
    assert_eq!(
        pass.errors(),
        Vec::<&str>::new(),
        "pass {name}: error items"
    );
    let messages: Vec<&str> = pass
        .items()
        .iter()
        .map(|item| item["msg"].as_str())
        .collect();
    let expected: Vec<String> = expected.iter().map(|m| format!("ok:{m:?}")).collect();
    assert_eq!(messages, expected, "pass {name}: messages");
    assert_eq!(
        pass.end.as_ref().map(|(why, _)| why.as_str()),
        Some("ended"),
        "pass {name}: how it ended"
    );
}

fn messages_without(skipped: &[usize]) -> Vec<String> {
    (0..10)
        .filter(|i| !skipped.contains(i))
        .map(|i| format!("e-{i}"))
        .collect()
}

fn as_strs(messages: &[String]) -> Vec<&str> {
    messages.iter().map(String::as_str).collect()
}

/// DESIGN.md 6.4, first two rows: entry 5 is damaged in its object header.
fn expect_entry_five_skipped(report: &Report) {
    expect_messages(report, "all", &as_strs(&messages_without(&[5])));
    expect_messages(report, "unit-b", &["e-1", "e-3"]);
}

fn run_and_check(name: &str, case: &CaseDir, check: impl FnOnce(&Report)) {
    match read_in_child(name, case, &small().cursor) {
        Ok(Some(report)) => check(&report),
        Ok(None) => {}
        Err(message) => panic!("{message}"),
    }
}

#[test]
#[ignore = "needs the test container; run just test"]
fn entry_five_with_a_damaged_type_byte_is_skipped() {
    let case = damaged_small(|c| c.damage_entry_type(realtime_of(5)));
    run_and_check("entry 5 type byte", &case, expect_entry_five_skipped);
}

#[test]
#[ignore = "needs the test container; run just test"]
fn entry_five_with_a_damaged_size_field_is_skipped() {
    let case = damaged_small(|c| c.damage_entry_size(realtime_of(5)));
    run_and_check("entry 5 size field", &case, expect_entry_five_skipped);
}

#[test]
#[ignore = "needs the test container; run just test"]
fn a_damaged_message_data_object_is_reported_as_in_v8() {
    let case = damaged_small(|c| c.damage_data_object(b"MESSAGE=e-5"));
    run_and_check("entry 5 MESSAGE data object", &case, |report| {
        // DESIGN.md 6.4 and V8. Versions 246 to 254 were never checked: like the other
        // tests, 245 and older are the first column, everything later the second.
        let old = systemd_version() <= 245;
        let ebadmsg = libc::EBADMSG;
        // Every difference is collected, so that one failing expectation does not hide
        // the others.
        let mut mismatches = Vec::new();
        for (name, matching) in [
            ("all", (0..10_u64).collect::<Vec<_>>()),
            ("unit-b", vec![1, 3, 5, 7, 9]),
        ] {
            let pass = pass(report, name);
            assert_eq!(pass.open.as_deref(), Some("ok"), "pass {name}: open");
            assert_eq!(
                pass.errors(),
                Vec::<&str>::new(),
                "pass {name}: error items"
            );
            assert_eq!(
                pass.items().len(),
                matching.len(),
                "pass {name}: every entry is returned"
            );
            for (item, i) in pass.items().into_iter().zip(&matching) {
                let context = format!("pass {name}, entry {i}");
                let mut check = |what: &str, expected: String| {
                    if item[what] != expected {
                        mismatches.push(format!(
                            "{context}: {what}: got {}, expected {expected}",
                            item[what]
                        ));
                    }
                };
                if *i != 5 {
                    check("rt", format!("ok:{}", realtime_of(*i)));
                    check("msg", format!("ok:\"e-{i}\""));
                    check("whole", format!("ok:\"e-{i}\""));
                    check("prio", format!("ok:\"{}\"", i % 8));
                    check("fields", "4:ok".to_owned());
                } else if old {
                    check("msg", format!("err:sd_journal_get_data/{ebadmsg}"));
                    // V8 and DESIGN.md 6.4: on 245 `get_data` walks the entry's items in
                    // order and meets the damaged MESSAGE object first, so PRIORITY (stored
                    // after it) is unreadable too.
                    check("prio", format!("err:sd_journal_get_data/{ebadmsg}"));
                    check(
                        "fields",
                        format!("2:err:sd_journal_enumerate_data/{ebadmsg}"),
                    );
                } else {
                    check("msg", "ok:none".to_owned());
                    // V8 and DESIGN.md 6.4: PRIORITY reads normally.
                    check("prio", "ok:\"5\"".to_owned());
                    check("fields", "3:ok".to_owned());
                }
                if *i == 5 {
                    // DESIGN.md 6.4 (as corrected): the timestamp of the damaged entry is
                    // read fine on every version.
                    check("rt", format!("ok:{}", realtime_of(5)));
                    for what in ["mono", "cursor"] {
                        if !item[what].starts_with("ok:") {
                            check(what, "ok:...".to_owned());
                        }
                    }
                }
            }
        }
        assert!(
            mismatches.is_empty(),
            "the reads on the damaged entry differ from DESIGN.md 6.4 and V8:\n{}",
            mismatches.join("\n")
        );
    });
}

/// DESIGN.md 6.14 and V11: a file cut off before it is opened opens fine and has no
/// entries, and no error.
fn expect_nothing(report: &Report) {
    let pass = pass(report, "all");
    assert_eq!(pass.open.as_deref(), Some("ok"));
    assert_eq!(pass.errors(), Vec::<&str>::new());
    assert!(
        pass.items().is_empty(),
        "entries from a truncated file: {:?}",
        pass.items()
    );
}

#[test]
#[ignore = "needs the test container; run just test"]
fn a_file_truncated_at_the_end_of_the_header_has_no_entries() {
    let case = damaged_small(|c| c.truncate(c.header_size()));
    run_and_check("truncated at the end of the header", &case, expect_nothing);
}

#[test]
#[ignore = "needs the test container; run just test"]
fn a_file_truncated_in_the_middle_of_an_object_has_no_entries() {
    let case = damaged_small(|c| {
        let entry = c.entry_offset(realtime_of(5));
        c.truncate(entry + c.object_size(entry) / 2);
    });
    run_and_check(
        "truncated in the middle of an object",
        &case,
        expect_nothing,
    );
}

#[test]
#[ignore = "needs the test container; run just test"]
fn a_file_truncated_at_the_end_of_the_first_entry_has_no_entries() {
    let case = damaged_small(|c| {
        let entry = c.entry_offset(realtime_of(0));
        c.truncate(entry + c.object_size(entry));
    });
    run_and_check(
        "truncated at the end of the first entry",
        &case,
        expect_nothing,
    );
}

#[test]
#[ignore = "needs the test container; run just test"]
fn header_fields_set_to_zero_and_to_the_maximum_do_not_panic() {
    let mut failures = Vec::new();
    for field in HeaderField::ALL {
        for (label, value) in [("0", 0_u64), ("u64::MAX", u64::MAX)] {
            let case = damaged_small(|c| c.set_header_field(field, value));
            let name = format!("header {} = {label}", field.name());
            if let Err(message) = read_in_child(&name, &case, &small().cursor) {
                failures.push(message);
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The one crash the fuzz run found (for-owner-review.md, note 71): with `data_hash_table_size`
/// at `u64::MAX`, libsystemd 245 reads a wild address as soon as a match is looked up
/// (`SIGSEGV`; the child's `unit-b` pass). 255 and later return no entries. This case is the
/// reproducer. It is the one entry of `KNOWN_LIBSYSTEMD_CRASHES` (approved by the owner,
/// for systemd 245 only), so on 245 the SIGSEGV is excused and on every other version a
/// crash here is a failure. The random changes of the fuzz run never touch this field.
#[test]
#[ignore = "needs the test container; run just test"]
fn a_data_hash_table_size_of_u64_max_does_not_crash_libsystemd() {
    let case = damaged_small(|c| c.set_header_field(HeaderField::DataHashTableSize, u64::MAX));
    run_and_check("header data_hash_table_size = u64::MAX", &case, |_| {});
}

/// A folder with the good small fixture as `good.journal` and a second file `name` with
/// `bytes`: the good file must be read completely whatever the other file is.
fn expect_good_file_read_completely(name: &str, other: &str, bytes: Vec<u8>) {
    let case = CaseDir::new();
    Corrupt::new(small().bytes.clone()).write_to(&case.journal.join("good.journal"));
    std::fs::write(case.journal.join(other), bytes).expect("write the other file");
    run_and_check(name, &case, |report| {
        expect_messages(report, "all", &as_strs(&messages_without(&[])));
    });
}

#[test]
#[ignore = "needs the test container; run just test"]
fn a_zero_length_journal_file_next_to_a_good_one_is_ignored() {
    expect_good_file_read_completely("zero-length .journal file", "empty.journal", Vec::new());
}

#[test]
#[ignore = "needs the test container; run just test"]
fn a_journal_file_of_random_bytes_next_to_a_good_one_is_ignored() {
    let mut rng = fastrand::Rng::with_seed(0x5eed);
    let bytes: Vec<u8> = std::iter::repeat_with(|| rng.u8(..))
        .take(64 * 1024)
        .collect();
    expect_good_file_read_completely("random .journal file", "random.journal", bytes);
}

#[test]
#[ignore = "needs the test container; run just test"]
fn a_journal_tilde_file_with_a_damaged_header_next_to_a_good_one_is_ignored() {
    let mut damaged = Corrupt::new(small().bytes.clone());
    damaged.set_header_field(HeaderField::Magic, 0);
    expect_good_file_read_completely(
        "damaged .journal~ file",
        "damaged.journal~",
        damaged.bytes().to_vec(),
    );
}

// ---------------------------------------------------------------------------------------
// The harness itself (these tests need no journald, so they run everywhere)

fn outcome(raw_wait_status: i32, stderr: &str, timed_out: bool) -> Outcome {
    Outcome {
        status: ExitStatus::from_raw(raw_wait_status),
        timed_out,
        stdout: "DONE\n".to_owned(),
        stderr: stderr.to_owned(),
    }
}

/// How `judge` classifies a child: 0 is a normal exit, 101 (a Rust panic), any other code,
/// every signal not in `KNOWN_LIBSYSTEMD_CRASHES`, a timeout and a panic message on stderr
/// all fail.
#[test]
fn the_harness_classifies_child_exits() {
    assert_eq!(
        judge("case", &outcome(0, "", false)),
        Ok(Some("DONE\n".to_owned()))
    );
    let failures = [
        ("exit code 101", outcome(101 << 8, "", false), "RUST PANIC"),
        (
            "exit code 1",
            outcome(1 << 8, "", false),
            "exited with code 1",
        ),
        (
            "exit code 2",
            outcome(2 << 8, "", false),
            "exited with code 2",
        ),
        ("SIGSEGV", outcome(11, "", false), "signal 11"),
        ("SIGABRT", outcome(6, "", false), "signal 6"),
        ("SIGBUS", outcome(7, "", false), "signal 7"),
        ("SIGKILL", outcome(9, "", false), "signal 9"),
        ("a timeout", outcome(9, "", true), "still running after"),
        (
            "a timeout that exited 0",
            outcome(0, "", true),
            "still running after",
        ),
        (
            "a panic message and exit code 0",
            outcome(0, "thread 'x' panicked at src/lib.rs:1:1:\nboom", false),
            "panic was reported",
        ),
    ];
    for (what, outcome, expected) in failures {
        match judge("case", &outcome) {
            Err(message) => assert!(
                message.contains(expected),
                "{what}: the message does not say `{expected}`: {message}"
            ),
            Ok(_) => panic!("{what}: judged as a pass"),
        }
    }
}

/// The one known crash (tests/standards.rs, rule 11, compares the list with the approved one)
/// is excused only for its own case, signal and systemd version: on 246 and later, with
/// another signal or in another case, the same crash is a failure.
#[test]
fn the_known_crash_is_excused_only_on_its_own_version_case_and_signal() {
    let case = "header data_hash_table_size = u64::MAX";
    let excused = |case: &str, version: u32, signal: i32| {
        known_crash_in(KNOWN_LIBSYSTEMD_CRASHES, case, version, signal).is_some()
    };
    assert!(excused(case, 245, 11));
    for version in [0, 244, 246, 254, 255, 259, 261] {
        assert!(!excused(case, version, 11), "excused on systemd {version}");
    }
    assert!(!excused(case, 245, 6), "excused for SIGABRT");
    assert!(!excused(case, 245, 7), "excused for SIGBUS");
    assert!(!excused("fuzz seed 732", 245, 11), "excused in a fuzz case");
    assert!(
        !excused("header magic = 0", 245, 11),
        "excused in another case"
    );
    assert_eq!(KNOWN_LIBSYSTEMD_CRASHES.len(), 1);
    assert!(known_crash("fuzz seed 1", 11).is_none());
}

/// The random changes never touch `data_hash_table_size` (bytes 112 to 119): libsystemd 245
/// crashes on some values of it, and the one dedicated test covers that (note 72).
#[test]
fn the_random_changes_never_touch_the_data_hash_table_size() {
    let mut rng = fastrand::Rng::with_seed(11);
    let mut bytes: Vec<u8> = std::iter::repeat_with(|| rng.u8(..)).take(4096).collect();
    // A header of 240 bytes, so that header edits are drawn often.
    bytes[88..96].copy_from_slice(&240_u64.to_le_bytes());
    let field = HeaderField::DataHashTableSize.offset();
    let words = Corrupt::new(bytes.clone()).live_words();
    let mut touched_header = false;
    for seed in 0..5_000 {
        let mut corrupt = Corrupt::new(bytes.clone());
        corrupt.random_changes(&mut fastrand::Rng::with_seed(seed), &words);
        let after = corrupt.bytes();
        // A truncation that cuts into the field is fine: it leaves no field to damage.
        if after.len() >= field + 8 {
            assert_eq!(
                after[field..field + 8],
                bytes[field..field + 8],
                "seed {seed} changed data_hash_table_size"
            );
        }
        touched_header |= after.get(..field) != bytes.get(..field);
    }
    assert!(
        touched_header,
        "no seed changed the header: the test checks nothing"
    );
}

/// The same seed makes the same changes, whatever the file (the generator is the only source
/// of randomness), and different seeds make different ones.
#[test]
fn the_random_changes_depend_only_on_the_seed() {
    let mut rng = fastrand::Rng::with_seed(7);
    let bytes: Vec<u8> = std::iter::repeat_with(|| rng.u8(..))
        .take(64 * 1024)
        .collect();
    let words = Corrupt::new(bytes.clone()).live_words();
    let apply = |seed: u64| {
        let mut corrupt = Corrupt::new(bytes.clone());
        let described = corrupt.random_changes(&mut fastrand::Rng::with_seed(seed), &words);
        (corrupt.bytes().to_vec(), described)
    };
    let mut distinct = std::collections::HashSet::new();
    for seed in 0..50 {
        let first = apply(seed);
        assert_eq!(first, apply(seed), "seed {seed} is not deterministic");
        assert_ne!(first.0, bytes, "seed {seed} changed nothing");
        distinct.insert(first.1);
    }
    assert!(
        distinct.len() > 40,
        "only {} distinct changes in 50 seeds",
        distinct.len()
    );
}

// ---------------------------------------------------------------------------------------
// The fuzz run

/// How many seeds the fuzz run uses: `ASYNC_JOURNAL_FUZZ_CASES`, 200 by default (20 000 in
/// the nightly job, a few hundred under Valgrind).
fn fuzz_cases() -> u64 {
    std::env::var("ASYNC_JOURNAL_FUZZ_CASES")
        .ok()
        .and_then(|text| text.parse().ok())
        .unwrap_or(200)
}

/// What the fuzz run counts, to show that the damage reaches libsystemd.
#[derive(Default)]
struct FuzzStats {
    cases: AtomicUsize,
    open_failed: AtomicUsize,
    fewer_entries: AtomicUsize,
    error_items: AtomicUsize,
    more_entries: AtomicUsize,
}

/// If `ASYNC_JOURNAL_FUZZ_KEEP_DIR` is set, copies the damaged file of a failing case to
/// `<dir>/seed-<seed>/` (`just fuzz` sets it to a folder on the target volume of the image),
/// and returns the lines for the failure message that say where it is and how to read it.
fn keep_failed_case(seed: u64, case: &CaseDir) -> String {
    let Some(keep) = std::env::var_os("ASYNC_JOURNAL_FUZZ_KEEP_DIR") else {
        return String::new();
    };
    let target = PathBuf::from(keep).join(format!("seed-{seed}"));
    let copied = std::fs::create_dir_all(&target).and_then(|()| {
        std::fs::copy(
            case.journal.join("test.journal"),
            target.join("test.journal"),
        )
    });
    match copied {
        Ok(_) => format!(
            "\n  the damaged file is kept in {}; read it with the test `read_pass_child` and {ENV_DIR}={} (see the top of tests/corrupt.rs)",
            target.display(),
            target.display()
        ),
        Err(error) => format!("\n  (could not keep the damaged file: {error})"),
    }
}

fn fuzz_case(
    fixture: &Fixture,
    seed: u64,
    stats: &FuzzStats,
    show_report: bool,
) -> Result<(), String> {
    let mut rng = fastrand::Rng::with_seed(seed);
    let mut corrupt = Corrupt::new(fixture.bytes.clone());
    let changes = corrupt.random_changes(&mut rng, &fixture.live_words);
    let case = CaseDir::new();
    corrupt.write_to(&case.journal.join("test.journal"));
    let name = format!("fuzz seed {seed}");
    let result = read_in_child(&name, &case, &fixture.cursor);
    if show_report {
        println!("{name}: changes {changes:?}");
        println!(
            "{}",
            std::fs::read_to_string(case.out.join("stdout.txt")).unwrap_or_default()
        );
    }
    match result {
        Err(message) => Err(format!(
            "{message}\n  repeat with: just fuzz 1 <image> {seed}  (or ASYNC_JOURNAL_FUZZ_SEED={seed} in a test container)\n  changes: {changes:?}\n  note: the fixture is built again in every run, with a random file ID (on systemd 255 and later its hashes depend on it), so a seed always makes the same changes but not always on the same bytes{}",
            keep_failed_case(seed, &case)
        )),
        Ok(None) => Ok(()),
        Ok(Some(report)) => {
            stats.cases.fetch_add(1, Ordering::Relaxed);
            let all = pass(&report, "all");
            if all.open.as_deref() != Some("ok") {
                stats.open_failed.fetch_add(1, Ordering::Relaxed);
            }
            if !all.errors().is_empty() {
                stats.error_items.fetch_add(1, Ordering::Relaxed);
            }
            match all.items().len() {
                50 => {}
                n if n < 50 => {
                    stats.fewer_entries.fetch_add(1, Ordering::Relaxed);
                }
                _ => {
                    stats.more_entries.fetch_add(1, Ordering::Relaxed);
                }
            }
            Ok(())
        }
    }
}

#[test]
#[ignore = "needs the test container; run just test"]
fn fuzz_damaged_copies_of_the_standard_fixture_never_panic_or_crash() {
    let fixture = large();
    let single_seed: Option<u64> = std::env::var("ASYNC_JOURNAL_FUZZ_SEED")
        .ok()
        .and_then(|text| text.parse().ok());
    let seeds: Vec<u64> = match single_seed {
        Some(seed) => vec![seed],
        None => (0..fuzz_cases()).collect(),
    };
    let stats = FuzzStats::default();
    let next = AtomicUsize::new(0);
    let failures = Mutex::new(Vec::<String>::new());
    let workers = std::thread::available_parallelism()
        .map_or(2, usize::from)
        .clamp(1, 8);
    let start = Instant::now();
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                // Stop after a few failures; the rest would only repeat them.
                if failures.lock().expect("the failure list").len() >= 5 {
                    return;
                }
                let index = next.fetch_add(1, Ordering::Relaxed);
                let Some(seed) = seeds.get(index) else { return };
                if let Err(message) = fuzz_case(fixture, *seed, &stats, single_seed.is_some()) {
                    failures.lock().expect("the failure list").push(message);
                }
            });
        }
    });
    let failures = failures.into_inner().expect("the failure list");
    println!(
        "fuzz: {} cases in {:?} with {workers} children at a time; the file did not open in {}, fewer than 50 entries in {}, more in {}, error items in {}",
        stats.cases.load(Ordering::Relaxed),
        start.elapsed(),
        stats.open_failed.load(Ordering::Relaxed),
        stats.fewer_entries.load(Ordering::Relaxed),
        stats.more_entries.load(Ordering::Relaxed),
        stats.error_items.load(Ordering::Relaxed),
    );
    assert!(
        failures.is_empty(),
        "{} failing case(s):\n{}",
        failures.len(),
        failures.join("\n")
    );
}

// ---------------------------------------------------------------------------------------
// Corruption in a followed folder

/// The child: follows `ENV_FOLLOW_DIR` and moves the files of `ENV_STAGING_DIR` in, one at a
/// time: a good file (`g1-0` to `g1-4`), a damaged one, and another good one (`g2-0` to
/// `g2-4`). Like `read_pass_child` it only prints.
#[tokio::test]
async fn followed_folder_child() {
    child_only!();
    // libtest has printed "test followed_folder_child ... " without a newline; start a new line.
    println!();
    let dir = PathBuf::from(std::env::var_os(ENV_FOLLOW_DIR).expect("the followed folder"));
    let staging = PathBuf::from(std::env::var_os(ENV_STAGING_DIR).expect("the staging folder"));
    let journal = Journal::open_directory(&dir).expect("open the folder");
    let mut stream = journal.follow(common::message_of);

    // Reads until `wanted` messages start with `prefix`, or 10 s have passed, printing
    // everything it gets.
    async fn collect<S>(stream: &mut S, phase: &str, prefix: &str, wanted: usize)
    where
        S: Stream<Item = async_journal::Result<String>> + Unpin,
    {
        let mut seen = 0;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while seen < wanted {
            match tokio::time::timeout_at(deadline, stream.next()).await {
                Err(_) => {
                    println!("TIMEOUT\t{phase}");
                    return;
                }
                Ok(None) => {
                    println!("ENDED\t{phase}");
                    return;
                }
                Ok(Some(Ok(message))) => {
                    println!("GOT\t{phase}\t{message}");
                    if message.starts_with(prefix) {
                        seen += 1;
                    }
                }
                Ok(Some(Err(error))) => println!("ERR\t{phase}\t{}", err_code(&error)),
            }
        }
    }

    // Reads whatever arrives for `time`.
    async fn listen<S>(stream: &mut S, phase: &str, time: Duration)
    where
        S: Stream<Item = async_journal::Result<String>> + Unpin,
    {
        let deadline = tokio::time::Instant::now() + time;
        while let Ok(Some(item)) = tokio::time::timeout_at(deadline, stream.next()).await {
            match item {
                Ok(message) => println!("GOT\t{phase}\t{message}"),
                Err(error) => println!("ERR\t{phase}\t{}", err_code(&error)),
            }
        }
    }

    listen(&mut stream, "empty", Duration::from_millis(200)).await;
    std::fs::rename(staging.join("g1.journal"), dir.join("g1.journal"))
        .expect("move the first file in");
    collect(&mut stream, "good-1", "g1-", 5).await;
    std::fs::rename(staging.join("damaged.journal"), dir.join("damaged.journal"))
        .expect("move the damaged file in");
    listen(&mut stream, "damaged", Duration::from_millis(500)).await;
    std::fs::rename(staging.join("g2.journal"), dir.join("g2.journal"))
        .expect("move the last file in");
    collect(&mut stream, "good-2", "g2-", 5).await;
    println!("DONE");
}

/// Moves a good file, a damaged one and another good one into a followed folder, in a
/// child. The entries of both good files arrive, in order.
fn follow_with_a_damaged_file(name: &str, damage: impl FnOnce(&mut Corrupt)) {
    let staging = tempfile::tempdir().expect("create the staging folder");
    let followed = tempfile::tempdir().expect("create the followed folder");
    let out = tempfile::tempdir().expect("create the output folder");
    // Later files are later in realtime and monotonic time, as the entries of a journal that
    // keeps growing are.
    let file = |tag: &str, offset_usec: u64| {
        FixtureBuilder::standard_at(tag, 5, FIRST_USEC + offset_usec, 1_000_000 + offset_usec)
    };
    file("g1", 0).write(staging.path(), "g1.journal");
    file("d", 1_000_000_000).write(staging.path(), "damaged.journal");
    file("g2", 2_000_000_000).write(staging.path(), "g2.journal");
    let mut corrupt = Corrupt::from_file(&staging.path().join("damaged.journal"));
    damage(&mut corrupt);
    corrupt.write_to(&staging.path().join("damaged.journal"));

    let followed_dir = followed.path().to_string_lossy().into_owned();
    let staging_dir = staging.path().to_string_lossy().into_owned();
    let outcome = run_in_child(
        "followed_folder_child",
        &[
            (ENV_FOLLOW_DIR, &followed_dir),
            (ENV_STAGING_DIR, &staging_dir),
        ],
        out.path(),
    );
    let stdout = match judge(name, &outcome) {
        Ok(Some(stdout)) => stdout,
        Ok(None) => return,
        Err(message) => panic!("{message}"),
    };
    let got = |phase: &str, prefix: &str| -> Vec<String> {
        stdout
            .lines()
            .filter_map(|line| {
                let mut parts = line.split('\t');
                (parts.next() == Some("GOT") && parts.next() == Some(phase))
                    .then(|| parts.next().unwrap_or_default().to_owned())
                    .filter(|message| message.starts_with(prefix))
            })
            .collect()
    };
    assert!(
        stdout.lines().any(|line| line == "DONE"),
        "{name}: the report has no DONE line:\n{}",
        tail(&stdout, 12)
    );
    for marker in ["TIMEOUT", "ENDED"] {
        assert!(
            !stdout.lines().any(|line| line.starts_with(marker)),
            "{name}: the stream gave {marker}:\n{}",
            tail(&stdout, 20)
        );
    }
    let expected = |tag: &str| (0..5).map(|i| format!("{tag}-{i}")).collect::<Vec<_>>();
    assert_eq!(
        got("good-1", "g1-"),
        expected("g1"),
        "{name}: the entries of the first good file"
    );
    assert_eq!(
        got("good-2", "g2-"),
        expected("g2"),
        "{name}: the entries of the second good file"
    );
}

#[test]
#[ignore = "needs the test container; run just test"]
fn a_followed_folder_survives_a_file_with_a_damaged_entry() {
    follow_with_a_damaged_file("followed folder, damaged entry", |c| {
        c.damage_entry_type(FIRST_USEC + 1_000_000_000 + 2_000_000);
    });
}

#[test]
#[ignore = "needs the test container; run just test"]
fn a_followed_folder_survives_a_file_with_a_damaged_header() {
    follow_with_a_damaged_file("followed folder, damaged header", |c| {
        c.set_header_field(HeaderField::HeaderSize, u64::MAX);
    });
}
