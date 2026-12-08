// A `FieldRef` borrows the entry, so it cannot be returned from the closure.
use async_journal::{FieldName, Journal};

fn main() {
    let journal = Journal::open_directory("/does/not/matter").unwrap();
    let _stream = journal.entries(|entry| entry.field(FieldName::MESSAGE));
}
