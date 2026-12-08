//! No file descriptor is left behind by `Journal` and `Follow` (PLAN.md 5.13). This test has
//! a binary of its own and a single test function, so nothing else in the process opens or
//! closes file descriptors while it counts them.

use async_journal::Journal;
use futures::FutureExt;
use futures::StreamExt;

/// The open file descriptors of this process, as `fd -> target`, sorted.
fn open_fds() -> Vec<String> {
    let mut fds: Vec<String> = std::fs::read_dir("/proc/self/fd")
        .expect("read /proc/self/fd")
        .map(|entry| {
            let path = entry.expect("read an entry of /proc/self/fd").path();
            let target = std::fs::read_link(&path)
                .map(|target| target.display().to_string())
                // The descriptor of the directory being read is gone by now.
                .unwrap_or_else(|_| "(closed)".to_owned());
            format!(
                "{} -> {target}",
                path.file_name().unwrap().to_string_lossy()
            )
        })
        .collect();
    fds.sort();
    fds
}

/// Fails if `after` is not `before`, naming (the first few of) the descriptors that are new.
fn assert_same(before: &[String], after: &[String], when: &str) {
    let new: Vec<&String> = after.iter().filter(|fd| !before.contains(fd)).collect();
    assert_eq!(
        after.len(),
        before.len(),
        "{when}: {} descriptors were left open, for example {:?}",
        new.len(),
        new.iter().take(5).collect::<Vec<_>>()
    );
    assert_eq!(after, before, "{when}");
}

#[tokio::test]
async fn opening_and_following_leaves_no_file_descriptor_behind() {
    let empty = tempfile::tempdir().expect("create an empty folder");
    let before = open_fds();

    for _ in 0..300 {
        drop(Journal::open_directory(empty.path()).expect("open the folder"));
    }
    assert_same(
        &before,
        &open_fds(),
        "after opening and dropping 300 journals",
    );

    for _ in 0..300 {
        let mut stream = Journal::open_directory(empty.path())
            .expect("open the folder")
            .follow(|_| Ok(()));
        // Nothing to read, so the first poll has to wait: that creates the watch and
        // registers it with the reactor.
        assert!(
            stream.next().now_or_never().is_none(),
            "an empty folder returned something"
        );
    }
    assert_same(
        &before,
        &open_fds(),
        "after following and dropping 300 streams",
    );
}
