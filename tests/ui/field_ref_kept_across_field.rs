// Only one field borrow can exist at a time: `field()` takes `&mut self`, so holding a
// `FieldRef` while reading another field is error E0499.
use async_journal::{FieldName, Journal};

fn main() {
    let journal = Journal::open_directory("/does/not/matter").unwrap();
    let _stream = journal.entries(|entry| {
        let message = entry.field(FieldName::MESSAGE)?;
        let priority = entry.field(FieldName::PRIORITY)?;
        Ok((
            message.map(|f| f.value().len()),
            priority.map(|f| f.value().len()),
        ))
    });
}
