// An `EntryRef` borrows the journal, so it cannot be returned from the closure either.
use async_journal::Journal;

fn main() {
    let journal = Journal::open_directory("/does/not/matter").unwrap();
    let _stream = journal.entries(|entry| Ok(entry));
}
