//! The life of the file descriptors of `follow()`, seen by `strace` (PLAN.md 5.16).
//!
//! Memory tools do not see a misused file descriptor: one closed while it is still in epoll,
//! or libsystemd's own fd closed by this crate. So a child process runs under
//! `strace -f -e trace=inotify_init1,dup,fcntl,epoll_ctl,close`: it follows a folder until a
//! file moved in has been read, and drops everything. The parent reads the strace log.

#[macro_use]
mod common;

use std::path::PathBuf;
use std::time::Duration;

use async_journal::Journal;
use common::{
    child_command, is_pending, later_standard, message_of, msgs, standard_dir, take, FIRST_USEC,
};

/// The system calls of one line of the strace log that matter here.
#[derive(Debug, PartialEq, Eq)]
enum Call {
    /// `inotify_init1(...) = fd`.
    InotifyInit(i32),
    /// `dup(from) = to`, or `fcntl(from, F_DUPFD_CLOEXEC, ...) = to`.
    Dup { from: i32, to: i32 },
    /// `epoll_ctl(epfd, EPOLL_CTL_ADD, fd, ...) = 0`.
    EpollAdd(i32),
    /// `epoll_ctl(epfd, EPOLL_CTL_DEL, fd, ...) = 0`.
    EpollDel(i32),
    /// `close(fd) = 0`.
    Close(i32),
}

/// The calls that succeeded, in the order of the log. A line looks like
/// `1234 close(5) = 0` (or `[pid 1234] ...`, `1234  ...`, depending on the strace version);
/// a call that returned an error, and every call that is not one of the above, is skipped.
fn parse(log: &str) -> Vec<Call> {
    let mut calls = Vec::new();
    for line in log.lines() {
        let Some((call, result)) = line.rsplit_once(" = ") else {
            continue;
        };
        let Ok(result) = result
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .parse::<i32>()
        else {
            continue;
        };
        if result < 0 {
            continue;
        }
        let Some((head, arguments)) = call.split_once('(') else {
            continue;
        };
        let name = head.rsplit(' ').next().unwrap_or_default();
        let arguments: Vec<&str> = arguments.split(',').map(str::trim).collect();
        let number = |index: usize| -> Option<i32> {
            arguments
                .get(index)?
                .trim_end_matches(')')
                .trim()
                .parse()
                .ok()
        };
        let call = match name {
            "inotify_init1" => Call::InotifyInit(result),
            "dup" => match number(0) {
                Some(from) => Call::Dup { from, to: result },
                None => continue,
            },
            "fcntl" if arguments.get(1).is_some_and(|op| op.starts_with("F_DUPFD")) => {
                match number(0) {
                    Some(from) => Call::Dup { from, to: result },
                    None => continue,
                }
            }
            "epoll_ctl" => match (arguments.get(1).copied(), number(2)) {
                (Some("EPOLL_CTL_ADD"), Some(fd)) => Call::EpollAdd(fd),
                (Some("EPOLL_CTL_DEL"), Some(fd)) => Call::EpollDel(fd),
                _ => continue,
            },
            "close" => match number(0) {
                Some(fd) => Call::Close(fd),
                None => continue,
            },
            _ => continue,
        };
        calls.push(call);
    }
    calls
}

/// Runs in a child process, under strace: follows a folder until a file moved into it has
/// been read, then drops the stream.
#[tokio::test]
async fn child_follows_a_folder_until_a_new_file_is_read() {
    child_only!();
    let dir = PathBuf::from(std::env::var("FOLDER").unwrap());
    let staged = PathBuf::from(std::env::var("STAGED").unwrap());
    {
        let mut stream = Journal::open_directory(&dir).unwrap().follow(message_of);
        assert_eq!(take(&mut stream, 3).await, msgs(&["fd-0", "fd-1", "fd-2"]));
        // Nothing more: the stream waits, so its watch is registered with the reactor.
        assert!(is_pending(&mut stream, Duration::from_millis(100)).await);
        std::fs::rename(&staged, dir.join("late.journal")).unwrap();
        assert_eq!(take(&mut stream, 2).await, msgs(&["new-0", "new-1"]));
        // The stream, and the journal inside it, are dropped here.
    }
}

#[test]
#[ignore = "needs the test container; run just test"]
fn the_watch_registers_its_own_duplicate_and_every_fd_is_closed_once() {
    let dir = standard_dir("fd", 3, FIRST_USEC);
    let staging = tempfile::tempdir().unwrap();
    later_standard("new", 2).write(staging.path(), "late.journal");
    let staged = staging.path().join("late.journal");
    let log_dir = tempfile::tempdir().unwrap();
    let log = log_dir.path().join("strace.log");

    let mut command = child_command(
        "child_follows_a_folder_until_a_new_file_is_read",
        &[
            ("FOLDER", dir.path().to_str().unwrap()),
            ("STAGED", staged.to_str().unwrap()),
        ],
        None,
        &[
            "strace",
            "-f",
            "-o",
            log.to_str().unwrap(),
            "-e",
            "trace=inotify_init1,dup,fcntl,epoll_ctl,close",
            "--",
        ],
    );
    let output = command.output().expect("start strace");
    assert!(
        output.status.success(),
        "the child failed under strace: {}\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    // The tests of other binaries may leave the staged file; here it must have been moved in.
    assert!(!staged.exists(), "the file was not moved into the folder");
    let text = std::fs::read_to_string(&log).expect("read the strace log");
    let calls = parse(&text);

    // libsystemd's inotify fd: exactly one, because exactly one journal was opened.
    let inotify: Vec<(usize, i32)> = calls
        .iter()
        .enumerate()
        .filter_map(|(i, call)| match call {
            Call::InotifyInit(fd) => Some((i, *fd)),
            _ => None,
        })
        .collect();
    assert_eq!(inotify.len(), 1, "inotify_init1 calls: {inotify:?}\n{text}");
    let (init_at, journal_fd) = inotify[0];
    // Only what happens after the journal was opened concerns the crate (the runtime's own
    // epoll registrations come before).
    let after = calls.get(init_at..).unwrap_or_default();

    // The watch's fd: one duplicate of the journal's fd.
    let duplicates: Vec<(usize, i32)> = after
        .iter()
        .enumerate()
        .filter_map(|(i, call)| match call {
            Call::Dup { from, to } if *from == journal_fd => Some((i, *to)),
            _ => None,
        })
        .collect();
    assert_eq!(
        duplicates.len(),
        1,
        "duplicates of fd {journal_fd}: {duplicates:?}\n{text}"
    );
    let (dup_at, watch_fd) = duplicates[0];
    assert_ne!(watch_fd, journal_fd);

    // What is registered with epoll is the duplicate, and not libsystemd's own fd.
    let added: Vec<i32> = after
        .iter()
        .filter_map(|call| match call {
            Call::EpollAdd(fd) => Some(*fd),
            _ => None,
        })
        .collect();
    assert_eq!(added, vec![watch_fd], "fds added to epoll\n{text}");

    // The duplicate is removed from epoll, and only then closed, exactly once.
    // Descriptor numbers are reused, so a call counts only from the moment its fd was made.
    let position = |from: usize, wanted: Call| -> Vec<usize> {
        after
            .iter()
            .enumerate()
            .filter(|(i, call)| *i >= from && **call == wanted)
            .map(|(i, _)| i)
            .collect()
    };
    let add_at = position(dup_at, Call::EpollAdd(watch_fd));
    let del_at = position(dup_at, Call::EpollDel(watch_fd));
    let watch_closed = position(dup_at, Call::Close(watch_fd));
    assert_eq!(del_at.len(), 1, "EPOLL_CTL_DEL of the duplicate\n{text}");
    assert_eq!(watch_closed.len(), 1, "closes of the duplicate\n{text}");
    assert!(
        dup_at < add_at[0] && add_at[0] < del_at[0] && del_at[0] < watch_closed[0],
        "the duplicate must be added to epoll, removed, then closed: {dup_at}, {add_at:?}, {del_at:?}, {watch_closed:?}\n{text}"
    );

    // Every fd made after the journal was opened (libsystemd's, and any duplicate of it or of
    // a duplicate) is closed by the time the child exits.
    let mut open = std::collections::BTreeSet::new();
    for call in after {
        match call {
            Call::InotifyInit(fd) | Call::Dup { to: fd, .. } => {
                open.insert(*fd);
            }
            Call::Close(fd) => {
                open.remove(fd);
            }
            Call::EpollAdd(_) | Call::EpollDel(_) => {}
        }
    }
    assert!(open.is_empty(), "fds still open at exit: {open:?}\n{text}");

    // libsystemd's fd is closed exactly once (by sd_journal_close), and never removed from epoll.
    assert_eq!(
        position(0, Call::Close(journal_fd)).len(),
        1,
        "closes of the journal's fd\n{text}"
    );
    assert!(position(0, Call::EpollDel(journal_fd)).is_empty());
}

#[test]
fn the_parser_reads_the_forms_of_strace_output() {
    let log = "\
1000  inotify_init1(IN_NONBLOCK|IN_CLOEXEC) = 5
1000  fcntl(5, F_DUPFD_CLOEXEC, 3)      = 9
1000  fcntl(5, F_GETFL)                 = 0x800 (flags O_RDONLY|O_NONBLOCK)
1001  dup(5)                            = 10
1000  epoll_ctl(4, EPOLL_CTL_ADD, 9, {events=EPOLLIN|EPOLLRDHUP|EPOLLET, data={u32=1, u64=1}}) = 0
[pid  1000] epoll_ctl(4, EPOLL_CTL_DEL, 9, NULL) = 0
1000  epoll_ctl(4, EPOLL_CTL_ADD, 77, {events=EPOLLIN, data={u32=1, u64=1}}) = -1 EEXIST (File exists)
1000  close(9)                          = 0
1000  close(12)                         = -1 EBADF (Bad file descriptor)
1000  close(5) = 0
";
    assert_eq!(
        parse(log),
        vec![
            Call::InotifyInit(5),
            Call::Dup { from: 5, to: 9 },
            Call::Dup { from: 5, to: 10 },
            Call::EpollAdd(9),
            Call::EpollDel(9),
            Call::Close(9),
            Call::Close(5),
        ]
    );
}
