# Code quality standards

These rules apply to all Rust code in this repository: the library, unit and integration tests, test helpers, compile-fail test files, examples and doc tests. A change that breaks any of them is not finished, whoever wrote it. The compile-fail test files in `tests/ui/` are meant not to compile, so sections 2 and 3 don't apply to them; they are still formatted (section 1).

`just check` checks everything in sections 1 to 4 that a tool can check, `just test` runs those checks plus every test, and `just all` runs everything CI runs (section 6). The `justfile` starts in phase 0 of [PLAN.md](PLAN.md) (with the libsystemd checks), and gets these recipes and the standards test `tests/standards.rs` in phase 1; until then, the rules still apply and are checked by hand.

## 1. Formatting

- All code is formatted with **rustfmt on its default settings**. There is no `rustfmt.toml` or `.rustfmt.toml` in the repository, and none may be added.
- Checked with `cargo fmt --all --check`. The compile-fail test files in `tests/ui/` are not part of any Cargo target, so they are checked separately with `rustfmt --edition 2021 --check tests/ui/*.rs`.

## 2. No compiler warnings

- Everything compiles without warnings: library, tests, examples, doc tests, and the documentation itself (`cargo doc`). For doc tests, `src/lib.rs` has `#![doc(test(attr(deny(warnings))))]`, because rustdoc otherwise doesn't report warnings in them.
- This is enforced through build flags, not through `#![deny(warnings)]` in the source (that would break the crate for users whenever a new compiler adds a warning). The recipes build with `RUSTFLAGS="-D warnings"` and `RUSTDOCFLAGS="-D warnings"`:
  - `just check` and `just test`: on the toolchain pinned in `rust-toolchain.toml`, in every test image;
  - `just msrv`: on the minimum supported Rust version (1.74), as `cargo check`.

  CI runs both.

## 3. Clippy

- All code passes `cargo clippy --all-targets -- -D warnings` with the repository's lint configuration: the `[lints]` table in `Cargo.toml`, and `clippy.toml`. Every default clippy lint stays on; the configuration only adds stricter lints, and exempts test code from some of them. No lint may be turned off on the command line. Clippy reads `rust-version` from `Cargo.toml`, so it does not suggest APIs newer than 1.74, and it warns about uses of standard library APIs newer than 1.74. Newer language syntax (for example `c"…"` literals, Rust 1.77) is caught by `just msrv`. Clippy runs on the toolchain pinned in `rust-toolchain.toml`; older clippy versions reject some of the `clippy.toml` keys.
- **The lint configuration** is exactly the following, nothing more and nothing less. It may only be changed with the project owner's permission, and `just check` verifies it:
  - `Cargo.toml` `[lints]`, for every target: `unsafe_code`, `unsafe_op_in_unsafe_fn`, and clippy's `undocumented_unsafe_blocks`, `unwrap_used`, `expect_used`, `panic`, `indexing_slicing`, `unreachable`, `todo` and `unimplemented`, all `deny`.
  - `clippy.toml`: `allow-unwrap-in-tests`, `allow-expect-in-tests`, `allow-panic-in-tests` and `allow-indexing-slicing-in-tests`, so test code (unit test modules, integration tests and their helpers) may use these; a panic is how a test fails. Nothing else.
  - `src/lib.rs`: `#![deny(clippy::arithmetic_side_effects)]`, for the library only, because clippy has no test exemption for that lint and tests use plain arithmetic. The unit test modules in `src/` allow it, with a comment.
  - No `.cargo/config.toml` or `.cargo/config`, since `rustflags` there could switch lints off.
- **Fix the code first.** Turning a lint off is the last resort.
- **What the lints don't catch:** standard library methods that panic on bad input. Library code doesn't use them: `copy_from_slice` only into a slice taken with `get_mut(..n)` after checking the length, no `split_at` (use `get`), no `RefCell`, and `Duration`/`Instant` arithmetic only through `checked_*` or `saturating_*`. Reviews check for these, and the corruption and fuzz tests exercise the code that handles libsystemd's data.
- **Where a lint cannot be satisfied**, put `#[allow(lint_name)]` on the smallest item possible, with a `//` comment directly above it that explains why the lint cannot be satisfied there. "Clippy is wrong" is not enough; say what the code needs that the lint forbids. `just check` fails on an `allow` without a comment directly above it.
- **Why `allow` and not `expect`:** `#[expect(lint, reason = "…")]` is better, because the compiler reports it once it is no longer needed. But it needs Rust 1.81, and this crate supports Rust 1.74, so it cannot be used. If the minimum version is ever raised to 1.81 or later, every `allow` becomes an `expect` with a `reason`, and the lints `clippy::allow_attributes` and `clippy::allow_attributes_without_reason` are turned on. Until then, whoever changes code near an `allow` checks whether it is still needed.

## 4. Unsafe code

- **Library:** `unsafe` is used only in `src/sys/`, the bindings module. It holds the libsystemd `extern "C"` declarations, plus the two libc calls the bindings need: `free`, for strings that libsystemd allocates, and `clock_gettime`, to read the clock that `sd_journal_get_timeout` refers to. It also holds the journal watch used by `follow()`, which needs two more `unsafe` calls: `BorrowedFd::borrow_raw`, to lend out libsystemd's fd while the journal is open, and tokio's `AsyncFd::register_with_interest` (an `unsafe fn` since tokio 1.53.3, because the fd must stay open while the `AsyncFd` exists). The watch registers its own duplicate of the fd, which the `AsyncFd` owns, so that promise holds by construction. `src/sys/` exposes only safe functions and types.
  - `unsafe_code` is denied in `[lints]`. Only `src/sys/mod.rs` has `#![allow(unsafe_code)]`, with a comment.
  - **If `unsafe` seems necessary anywhere else in the library, stop and ask the project owner before writing it.** Explain what needs it and why a safe alternative does not work.
- **Tests:** `unsafe` is allowed where a test needs it, for example `fork()` in the fork test. Each use needs a comment that says why `unsafe` is needed there, and why the call is sound (`// SAFETY: …`). `[lints]` denies `unsafe_code` in tests too, so a test file that needs `unsafe` has `#![allow(unsafe_code)]` at the top, with a comment that names what needs it.
- **Everywhere:** every `unsafe` block has a `// SAFETY:` comment (`clippy::undocumented_unsafe_blocks`), and `unsafe_op_in_unsafe_fn` is denied, so an `unsafe fn` body needs its own `unsafe` blocks.

## 5. Tests

- **All tests pass** before a change is finished: unit, integration, compile-fail and doc tests, on every test image. That includes the tests that need a running journald, which `just test` runs with `--include-ignored`.
- **A failing test is never disabled, skipped, removed or weakened without the project owner's explicit permission.** This covers every way of hiding a failure:
  - deleting the test;
  - adding `#[ignore]`;
  - removing it with `#[cfg]`;
  - returning early from it (the one exception: a test that only runs as a child process starts with `child_only!()`, because its parent test does the checking; see PLAN.md 3.5);
  - loosening an assertion;
  - changing the expected value to match what the code does;
  - raising a timeout until it passes;
  - re-running a failing test until it passes;
  - adding a case to the corruption test's list of known libsystemd crashes, or an entry to the Valgrind suppression file (the suppression file starts empty; the crash list has one approved entry, the SIGSEGV of systemd 245 with a huge `data_hash_table_size`, DESIGN.md 6.20; `just check` compares both with the approved lists).

  Instead, report the failure and its cause, and ask.
- **When an expectation itself was wrong** (for example, libsystemd behaves differently on some version than DESIGN.md section 6 records), that is a design question. Report it, and change the test only once the owner agrees. Then also update DESIGN.md.
- **A flaky test counts as a failing test.** Find and fix the cause; don't retry it until it passes.
- `#[ignore]` has exactly one allowed use: marking tests that need the test container (a running journald, or strace), with the reason `"needs the test container; run just test"`. `just check` fails on any other `#[ignore]`, in `src/` as well as `tests/`.

## 6. Running checks

Every automated check runs through a recipe in the `justfile`. There are no shell scripts in the repository (`just check` fails on any `*.sh` file); a recipe that needs several commands keeps them in the `justfile`. New checks become recipes too. Every cargo command in a recipe uses `--locked`, except where resolving dependencies is the recipe's purpose (`just lock`, `just test-latest-deps`).

| What | Command |
|------|---------|
| List the recipes | `just` |
| Everything CI runs | `just all` |
| Format, warnings, clippy, the rule checks above, and all tests, on every image | `just test` |
| The same on one image | `just test 245` (or `255`, `latest`) |
| Only the checks from sections 1 to 4, on one image | `just check` |
| Minimum Rust version (1.74) | `just msrv` |
| Memory checks | `just asan`, `just valgrind` |
| The container tests 20 times in a row (finds flaky tests) | `just repeat 20` |
| Format the code | `just fmt` |
| Regenerate `Cargo.lock` for Rust 1.74 | `just lock` |
| Check the CI workflow files | `just ci-lint` |

The development host may be macOS, but the crate builds only on Linux, so checks and tests run in Docker containers. The host needs only Docker and `just`.

### Continuous integration

GitHub Actions runs these checks on every pull request into `main` and on every push to `main` (`.github/workflows/ci.yml`; PLAN.md section 3.6). A pull request can be merged only when the `ci-ok` check is green. Longer checks run every night (`.github/workflows/nightly.yml`). The workflows are part of these standards:
- every step runs a `just` recipe (the only other steps are checking out the code, installing `just`, and restoring or saving a cache);
- nothing in them may hide a failure (no `continue-on-error`, no retries, no `|| true`);
- removing a job or trigger, or making a check non-blocking, needs the project owner's permission.

`just check` verifies these rules for the workflow files. The project owner can confirm the branch protection of `main` with `just check-branch-protection`.
