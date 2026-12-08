// `follow()` consumes the `Journal`.
use async_journal::{Journal, SeekTo};

fn main() {
    let mut journal = Journal::open_directory("/does/not/matter").unwrap();
    let _stream = journal.follow(|_| Ok(()));
    journal.seek(SeekTo::Head).unwrap();
}
