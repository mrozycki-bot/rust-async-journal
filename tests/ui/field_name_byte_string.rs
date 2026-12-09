// `field_name!` accepts only a string literal, not a byte string.
use async_journal::field_name;

fn main() {
    let _ = field_name!(b"MESSAGE");
}
