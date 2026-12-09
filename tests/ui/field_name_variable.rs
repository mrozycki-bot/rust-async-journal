// `field_name!` accepts only a string literal, not a variable.
use async_journal::field_name;

fn main() {
    let name = "MESSAGE";
    let _ = field_name!(name);
}
