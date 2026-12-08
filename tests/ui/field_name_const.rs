// `field_name!` accepts only a string literal, not a `const`.
use async_journal::field_name;

const NAME: &str = "MESSAGE";

fn main() {
    let _ = field_name!(NAME);
}
