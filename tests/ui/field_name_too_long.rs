// An invalid field name written in code is a compile error.
use async_journal::field_name;

fn main() {
    let _ = field_name!("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA");
}
