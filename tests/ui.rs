//! Compile-fail tests (PLAN.md 5.14): what the type system and `field_name!` must refuse.
//! The expected compiler messages are in `tests/ui/*.stderr`; they depend on the compiler
//! version, so they are made and checked with the toolchain pinned in
//! `rust-toolchain.toml` (`just ui-update` rewrites them after a toolchain change).

#[test]
fn the_cases_that_must_not_compile_do_not() {
    let cases = trybuild::TestCases::new();
    cases.compile_fail("tests/ui/*.rs");
}
