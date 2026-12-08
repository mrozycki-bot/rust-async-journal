// A `Journal` is `Send` but not `Sync`: it cannot be shared between threads.
use async_journal::Journal;

fn main() {
    let journal = Journal::open_directory("/does/not/matter").unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let _ = &journal;
        });
    });
}
