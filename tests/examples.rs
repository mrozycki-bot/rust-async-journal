//! The programs in `examples/` run for real, on fixtures (PLAN.md phase 5: examples).
//!
//! `cargo test --all-targets` builds the examples only in test mode, with a test harness in
//! place of their `main`, so these tests build them once more with `cargo build --example`,
//! in a target folder of their own (`<target>/examples-test`; the outer `cargo test` holds the
//! lock of its own folder), and run the programs that come out. If the build fails, the tests
//! fail with cargo's output; nothing is skipped.

#[macro_use]
mod common;

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use common::{later_standard, move_into, standard_dir, FIRST_USEC};

/// The examples, built once: name to executable.
fn built_examples() -> &'static HashMap<String, PathBuf> {
    static EXAMPLES: OnceLock<HashMap<String, PathBuf>> = OnceLock::new();
    EXAMPLES.get_or_init(|| {
        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let target = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| manifest.join("target"))
            .join("examples-test");
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let output = Command::new(cargo)
            .current_dir(&manifest)
            .args(["build", "--locked", "--examples", "--message-format=json"])
            .env("CARGO_TARGET_DIR", &target)
            .stdin(Stdio::null())
            .stderr(Stdio::inherit())
            .output()
            .expect("run cargo to build the examples");
        assert!(
            output.status.success(),
            "cargo build --examples failed: {}",
            output.status
        );
        // One JSON object per line; the compiler artifacts of examples carry the path of the
        // executable. Cargo writes the path unescaped (a Linux path has no quote or backslash
        // here), so no JSON parser is needed.
        let mut examples = HashMap::new();
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            if !line.contains(r#""kind":["example"]"#) {
                continue;
            }
            let Some((_, rest)) = line.split_once(r#""executable":""#) else {
                continue;
            };
            let Some((path, _)) = rest.split_once('"') else {
                continue;
            };
            let path = PathBuf::from(path);
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                examples.insert(name.to_owned(), path.clone());
            }
        }
        examples
    })
}

/// The built example `name`.
fn example(name: &str) -> PathBuf {
    built_examples()
        .get(name)
        .unwrap_or_else(|| panic!("cargo did not build an example named {name}"))
        .clone()
}

/// What an example printed, and how it ended.
struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Runs `example(name)` with `args` until it ends, which it must do within 30 s.
fn run(name: &str, args: &[&str]) -> Run {
    let out = tempfile::tempdir().expect("create a folder for the output");
    let out_path = out.path().join("stdout");
    let err_path = out.path().join("stderr");
    let mut child = Command::new(example(name))
        .args(args)
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(&out_path).expect("create the stdout file"))
        .stderr(std::fs::File::create(&err_path).expect("create the stderr file"))
        .spawn()
        .expect("start the example");
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait for the example") {
            break status;
        }
        if start.elapsed() > Duration::from_secs(30) {
            child.kill().expect("kill the example");
            panic!("the example {name} did not end within 30 s");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    Run {
        code: status.code(),
        stdout: std::fs::read_to_string(out_path).expect("read the stdout file"),
        stderr: std::fs::read_to_string(err_path).expect("read the stderr file"),
    }
}

/// The lines of the standard fixture `ex-<i>` as the examples print them (the unit and the
/// priority follow from `i`, see `FixtureBuilder::standard`).
fn line(i: u64) -> String {
    format!(
        "{} [{}] {}: ex-{i}",
        FIRST_USEC + i * 1_000_000,
        i % 8,
        if i % 2 == 0 { "a.service" } else { "b.service" }
    )
}

#[test]
#[ignore = "needs the test container; run just test"]
fn the_entries_example_prints_every_entry_of_a_directory() {
    let dir = standard_dir("ex", 10, FIRST_USEC);
    let run = run("entries", &[dir.path().to_str().unwrap()]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let expected: Vec<String> = (0..10).map(line).collect();
    assert_eq!(run.stdout.lines().collect::<Vec<_>>(), expected);
    assert_eq!(run.stderr, "");
}

#[test]
#[ignore = "needs the test container; run just test"]
fn the_entries_example_filters_and_seeks() {
    let dir = standard_dir("ex", 10, FIRST_USEC);
    let path = dir.path().to_str().unwrap();

    // Unit b.service (odd entries) AND priority at most 4 (warning): entries 1, 3 and 9.
    let filtered = run(
        "entries",
        &[path, "--unit", "b.service", "--priority-at-most", "4"],
    );
    assert_eq!(filtered.code, Some(0), "stderr: {}", filtered.stderr);
    assert_eq!(
        filtered.stdout.lines().collect::<Vec<_>>(),
        [line(1), line(3), line(9)]
    );

    // Two units are ORed.
    let both = run(
        "entries",
        &[path, "--unit", "a.service", "--unit", "b.service"],
    );
    assert_eq!(both.stdout.lines().count(), 10, "stderr: {}", both.stderr);

    // From the entry at 7 s on.
    let since = run(
        "entries",
        &[path, "--since-usec", &(FIRST_USEC + 7_000_000).to_string()],
    );
    assert_eq!(
        since.stdout.lines().collect::<Vec<_>>(),
        [line(7), line(8), line(9)]
    );
}

#[test]
#[ignore = "needs the test container; run just test"]
fn the_entries_example_can_print_every_field() {
    let dir = standard_dir("ex", 2, FIRST_USEC);
    let run = run("entries", &[dir.path().to_str().unwrap(), "--all-fields"]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let lines: Vec<&str> = run.stdout.lines().collect();
    // Each entry: its line, then one indented line per field.
    assert!(lines.len() > 2, "{lines:?}");
    assert_eq!(lines.first().copied(), Some(line(0).as_str()));
    for field in ["MESSAGE=ex-0", "PRIORITY=0", "_SYSTEMD_UNIT=a.service"] {
        assert!(
            lines.contains(&format!("    {field}").as_str()),
            "{field} is missing in {lines:?}"
        );
    }
}

#[test]
fn the_entries_example_reports_bad_use_and_a_missing_folder() {
    let missing = run("entries", &["/this/folder/does/not/exist"]);
    assert_eq!(missing.code, Some(1));
    assert!(
        missing.stderr.contains("sd_journal_open_directory"),
        "{}",
        missing.stderr
    );
    assert_eq!(missing.stdout, "");

    let no_folder = run("entries", &[]);
    assert_eq!(no_folder.code, Some(1));
    assert!(no_folder.stderr.contains("usage:"), "{}", no_folder.stderr);

    let unknown = run("entries", &["/tmp", "--nonsense"]);
    assert_eq!(unknown.code, Some(1));
    assert!(unknown.stderr.contains("--nonsense"), "{}", unknown.stderr);

    let bad_priority = run("entries", &["/tmp", "--priority-at-most", "9"]);
    assert_eq!(bad_priority.code, Some(1));
    assert!(bad_priority.stderr.contains("not a priority"));
}

#[test]
fn the_follow_example_reports_bad_use_and_a_missing_folder() {
    let missing = run("follow", &["--directory", "/this/folder/does/not/exist"]);
    assert_eq!(missing.code, Some(1));
    assert!(
        missing.stderr.contains("sd_journal_open_directory"),
        "{}",
        missing.stderr
    );

    let unknown = run("follow", &["--nonsense"]);
    assert_eq!(unknown.code, Some(1));
    assert!(unknown.stderr.contains("usage:"), "{}", unknown.stderr);

    let incomplete = run("follow", &["--unit"]);
    assert_eq!(incomplete.code, Some(1));
    assert!(
        incomplete.stderr.contains("needs a unit name"),
        "{}",
        incomplete.stderr
    );
}

/// A running example whose output lines arrive on a channel. Killed when dropped, so a failing
/// test leaves no process behind.
struct Running {
    child: Child,
    lines: Receiver<String>,
}

impl Running {
    fn start(name: &str, args: &[&str]) -> Self {
        let mut child = Command::new(example(name))
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("start the example");
        let stdout = child.stdout.take().expect("the piped stdout");
        let (sender, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                if sender.send(line).is_err() {
                    return;
                }
            }
        });
        Running { child, lines }
    }

    /// The next `count` lines, each within 10 s of the one before.
    fn next_lines(&self, count: usize) -> Vec<String> {
        (0..count)
            .map(|_| {
                self.lines
                    .recv_timeout(Duration::from_secs(10))
                    .expect("the example printed a line within 10 s")
            })
            .collect()
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
#[ignore = "needs the test container; run just test"]
fn the_follow_example_prints_a_directory_and_then_the_files_added_to_it() {
    let dir = standard_dir("ex", 3, FIRST_USEC);
    let path = dir.path().to_str().unwrap();
    let running = Running::start("follow", &["--directory", path, "--from-start"]);

    // The backlog first. Once it is printed, the example is at the end of the data.
    assert_eq!(running.next_lines(3), [line(0), line(1), line(2)]);

    // A file added to the folder later is picked up, entry by entry. Its entries are 1000 s
    // later than the first file's (`later_standard`).
    move_into(&later_standard("ex", 2), dir.path(), "later.journal");
    let later = |i: u64| {
        format!(
            "{} [{}] {}: ex-{i}",
            FIRST_USEC + 1_000_000_000 + i * 1_000_000,
            i % 8,
            if i % 2 == 0 { "a.service" } else { "b.service" }
        )
    };
    assert_eq!(running.next_lines(2), [later(0), later(1)]);
}

#[test]
#[ignore = "needs the test container; run just test"]
fn the_follow_example_applies_its_filter() {
    let dir = standard_dir("ex", 4, FIRST_USEC);
    let path = dir.path().to_str().unwrap();
    let running = Running::start(
        "follow",
        &["--directory", path, "--from-start", "--unit", "b.service"],
    );
    assert_eq!(running.next_lines(2), [line(1), line(3)]);

    move_into(&later_standard("ex", 4), dir.path(), "later.journal");
    // Only the odd entries of the new file (units alternate a, b, a, b).
    let later = |i: u64| {
        format!(
            "{} [{}] b.service: ex-{i}",
            FIRST_USEC + 1_000_000_000 + i * 1_000_000,
            i % 8
        )
    };
    assert_eq!(running.next_lines(2), [later(1), later(3)]);
}
