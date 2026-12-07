# async-journal — implementation plan

This plan implements [DESIGN.md](DESIGN.md). All code written under it follows the code quality standards in [CONTRIBUTING.md](CONTRIBUTING.md): default rustfmt formatting, no compiler warnings, no clippy warnings (any `allow` has a comment explaining it), `unsafe` only in the bindings module `src/sys/` (and in tests where needed, explained each time), and every test passing, with no test disabled or removed without the project owner's permission. It is split into phases. Each phase has an exit criterion, and no phase starts before the previous one meets it. Testing is planned together with the code, not after it: every phase adds the tests for what it builds.

## 0. What planning found in the design

Checking the design against tokio 1.47.1 source, the libsystemd 245 headers, and a test compile of the API shape turned up these points. Points A1 to A9 are fixes to make before or during implementation. Points B1 to B6 are facts that the design does not state yet and that the code and tests rely on. All of them are written into DESIGN.md in phase 0, after the checks in 1.1 have confirmed or corrected them.

### Fixes

| # | Problem | Fix |
|---|---------|-----|
| A1 | D3 asks only for tokio feature `rt`. `AsyncFd` is behind feature `net` (`cfg_net_unix!`), and the `sd_journal_get_timeout` deadline needs `time`. | Depend on `tokio = { version = "1.53.3", default-features = false, features = ["rt", "net", "time"] }` (1.53.3 for A9). |
| A2 | `SeekTo::Tail` calls `sd_journal_previous` inside `seek()`. If the user calls `add_filter` after `seek(Tail)` (which the design allows, 6.2), `previous` has already landed on the last *unfiltered* entry. Also, on an empty journal (or a filter that matches nothing yet), `previous` returns 0 and leaves the location at "tail", and 6.3 shows that `seek_tail` + `next` behaves differently on 245 and 255. | `seek(Tail)` calls `sd_journal_seek_tail` and sets a `tail_pending` flag. On the first poll of the stream, after all filters are in place, call `sd_journal_previous`; if it returns 0 (nothing matches yet), call `sd_journal_seek_head` instead, so that every entry added later is returned. Any later `seek()` of another kind clears the flag. Phase 0 check V1 confirms this on every version before it is coded. "From now on" then means "from the first poll", which the docs must say. |
| A3 | With the original `Filter::field(name: impl Into<String>, …)`, `field("A=B", "v")` becomes the match `A=B=v`, which libsystemd reads as field `A` with value `B=v`. That is a silent wrong result. Separately, `add_filter` adds matches one by one, so an invalid name halfway through would leave some matches added and others not. | Solved by the `FieldName` type (DESIGN.md D18 and "Field names" in section 3). Names written in code are checked at compile time by `field_name!`, `FieldName::new` checks names known only at run time, and names taken from an entry never contain `=`. A name from an entry is not checked, so if damaged or unusual data gives a name that libsystemd rejects, `add_match` can still fail partway through `add_filter` (as it can with `-ENOMEM`). In both cases `add_filter` returns `Err`, and the docs say the `Journal`'s filters are then unspecified and it should be dropped. |
| A4 | A path, namespace name, cursor or field name that contains a NUL byte cannot be passed to C. There is no libsystemd errno for that case. | `Error` gets a second variant for arguments rejected before any libsystemd call (see 2.2). |
| A5 | Registering an `AsyncFd` panics when there is no Tokio reactor, and `tokio::time::sleep` panics when the time driver is off. Polling `Follow` from another executor would panic inside this library. | Before registering, check `tokio::runtime::Handle::try_current()`. If there is no runtime, yield `Err` instead of panicking. A Tokio runtime built without `enable_io()` / `enable_time()` cannot be detected without panicking, so that requirement goes in the docs of `follow()`. `entries()` needs no runtime at all (`poll_proceed` returns `Ready` outside a runtime, checked in the tokio source), and a test checks this with `futures::executor::block_on`. |
| A6 | 4.7 says an unprivileged user gets "only the calling user's own entries". With `SD_JOURNAL_SYSTEM` set (as `open_system` does), the user's own `user-<uid>.journal` files are left out, so the result is probably *no* entries. | Check V6 finds out what really happens. Correct 4.7 to match it. |
| A7 | `StreamExt::next()` (used in the design's example) needs `Self: Unpin`. A stored `tokio::time::Sleep` is `!Unpin`. | Store the sleep as `Pin<Box<Sleep>>`, created only when a finite timeout is reported, and write `impl<F> Unpin for Entries<F>` / `Follow<F>` by hand (nothing in them is pin-projected). A test asserts `Unpin`. |
| A8 | `Entries` keeps calling `sd_journal_next` after it returned `None`, so it would yield entries again if the file grew. | `Entries` remembers that it ended, keeps returning `None`, and implements `FusedStream`. `Follow` implements `FusedStream` with `is_terminated() == false`. |
| A9 | Since tokio 1.51.6 and 1.53.3 (October 2026), `AsyncFd::new` and `AsyncFd::with_interest` are deprecated as unsound, because they don't guarantee I/O safety (tokio PR #8587). With a current tokio they cause a deprecation warning, which breaks the no-warnings rule. Their replacement, `AsyncFd::register_with_interest`, is an `unsafe fn`: the fd must stay open, and refer to the same file description, until the `AsyncFd` is dropped. Found while verifying the minimum Rust version (the earlier 1.70 lockfile had picked tokio 1.47.5, from before the change). | Depend on tokio 1.53.3 or later (the 1.52.x releases lack the new function). Register a **duplicate** of libsystemd's inotify fd, in `src/sys/`: `JournalWatch` borrows the fd from the journal handle (`BorrowedFd`), duplicates it (`try_clone_to_owned`, an `OwnedFd`), and moves the duplicate into `AsyncFd::register_with_interest`. The `AsyncFd` then owns its fd, so tokio's requirement holds by construction, whatever order things are dropped in. Both copies refer to the same inotify instance, so when `sd_journal_process` drains events through libsystemd's fd, that is the same queue the watch sees, and the readiness handling in 2.4 is unchanged. This needs two `unsafe` calls, both in `src/sys/`: `register_with_interest`, and `BorrowedFd::borrow_raw` when the handle lends out libsystemd's fd. Cost: one extra fd per `follow()` stream. These are the only `unsafe` calls in `src/sys/` that are not libsystemd or libc bindings (CONTRIBUTING.md section 4). Verified on the prototype, including a live wake-up (below). |

### Facts the code and tests depend on

| # | Fact |
|---|------|
| B1 | `sd_id128_t` is a C `union { uint8_t bytes[16]; uint64_t qwords[2]; }`, 8-byte aligned, passed **by value** to `sd_journal_seek_monotonic_usec`. Bind it as a `#[repr(C)] union` with the same two members, not as `[u8; 16]`, so the ABI matches on every architecture. A test compares size and alignment with the C header. |
| B2 | Journal files written by systemd >= 252 use the "compact" format by default, which systemd 245 cannot read. Fixture files must therefore be generated inside each test container at test time, never committed as binary files. |
| B3 | Calling `add_filter` twice combines the matches as if they were one `Filter`: `add_filter(unit(a))` followed by `add_filter(unit(b))` means `a OR b`. Documented on `add_filter` and tested. |
| B4 | Damaged journal data can crash libsystemd itself (SIGSEGV, or an `abort()` from an internal assertion). Rust cannot catch that. The corruption tests therefore run each damaged file in a child process, and tell a Rust panic (exit code 101) apart from a signal (see 5.6). |
| B5 | A journal file that is truncated *while it is mapped* raises SIGBUS in any process reading it; libsystemd's reader API does not handle that. This is out of scope and is documented. Files that are already truncated when they are opened are tested. |
| B6 | Each `Journal` owns one inotify instance (`sd_journal_get_fd` is called in the constructor). Linux limits inotify instances per user (`fs.inotify.max_user_instances`, often 128). Documented. Each `follow()` stream also holds one more fd, the duplicate its watch owns (A9). |

Already settled while planning, so no change is needed: the API shape `entries<T, F>(self, f: F) -> Entries<F>` with `impl<T, F> Stream for Entries<F> where F: FnMut(&mut EntryRef<'_>) -> Result<T>` compiles (no E0207), the design's example closure compiles, and the two compile-time guarantees from 4.1 hold (holding two `FieldRef`s gives E0499; returning a `FieldRef` from the closure is a lifetime error). The `SD_JOURNAL_*` flag values in the 245 header are bits 0 to 6 as expected. Tokio's MSRV for 1.47 is 1.70.

**Minimum Rust version 1.74, verified.** The minimum is 1.74 because the lint levels live in `Cargo.toml`'s `[lints]` table (2.3), which needs Cargo 1.74; Cargo 1.70 ignores the table and prints `warning: unused manifest key: lints`. A prototype crate with the planned dependencies and the patterns this plan relies on was built against systemd 245 (Ubuntu 20.04) with `RUSTFLAGS="-D warnings"`: on Rust 1.74.1 (build of all targets, tests including a real call into libsystemd, rustfmt) and with the pinned toolchain's clippy (1.100.1). It covered the `src/sys/` wrapper with a by-value `sd_id128_t` union, `clock_gettime`, and the `JournalWatch` with its duplicated fd (A9), including a live test in which a journal file moved into a followed folder woke `follow()` through the duplicate and was read, and the process's open fd count returned to its starting value (7 before, 10 while following, 7 after dropping the stream); `field_name!` used from another crate, where an invalid name is a compile error; the `Entries`/`Follow` streams with `poll_proceed` and a boxed `Sleep`; the manual `Unpin` impls; and the lint configuration from 2.3. Two negative checks confirmed the configuration takes effect: an `unwrap()` in library code fails clippy, and `unsafe` in a test file without `#![allow(unsafe_code)]` fails to compile. The lockfile, resolved with `CARGO_RESOLVER_INCOMPATIBLE_RUST_VERSIONS=fallback`, picked tokio 1.53.3 and mio 1.2.5, and has format version 3, which Cargo 1.74 reads. An earlier run of the same prototype on Rust 1.70 also passed; the move to 1.74 supersedes it. Other things that came up: `c"…"` C-string literals need Rust 1.77 (use `CStr::from_bytes_with_nul`); clippy flags `Instant + Duration` under `arithmetic_side_effects` (use `checked_add`); a test image needs `ca-certificates` for cargo to download crates; and clippy 1.74 rejects `clippy.toml` keys it doesn't know (`allow-panic-in-tests`, `allow-indexing-slicing-in-tests`), so clippy runs only on the pinned toolchain.

## 1. Phases

| Phase | Builds | Exit criterion |
|-------|--------|----------------|
| 0 | More libsystemd checks in `verification/` (list in 1.1), Docker test harness with journald running | Every check has a recorded result on all three images (see 3.1); DESIGN.md is updated with the results and with section 0 of this plan; the harness starts journald and a namespace instance, and SIGUSR2 rotates them. |
| 1 | Crate skeleton, bindings module `src/sys/`, `Error`, lints, the `justfile` (3.3), the standards test `tests/standards.rs` (3.7), the GitHub Actions workflows (3.6) | `just test` runs in all containers; the FFI layout/constant test passes; `just check` enforces every rule in CONTRIBUTING.md (3.7) and passes. `ci.yml` has run on a pull request and on `main`, and `ci-ok` was green on both. A deliberately broken test PR (for example, unformatted code), opened with the project owner's go-ahead, turned `ci-ok` red, and was then closed without merging. The project owner has protected `main` with `ci-ok` as the required check (3.6). |
| 2 | Read path: `Journal::open_*`, `FieldName` and `field_name!`, `Filter`, `Priority`, `SeekTo`, `BootId`, `EntryRef`, `FieldRef`, the `Entries` stream, cooperative scheduling | All unit tests (section 4); integration tests 5.1 to 5.5 and 5.7 except the cases that use `follow()`; compile-fail tests 5.14; doc tests 5.15. |
| 3 | `Follow` stream | Every case that uses `follow()` in 5.4 and 5.7, and 5.8 to 5.13 and 5.16, pass on every image, `just valgrind` and `just fd-trace` pass, 20 runs in a row with no flaky failures. |
| 4 | Corruption and robustness | 5.6 passes, including the fuzz run, with zero Rust panics. |
| 5 | Docs, examples, release checks | Section 6 "Definition of done". |

### 1.1 Phase 0: checks to run before writing Rust

Each check is a small C program added to `verification/` and run on every image by the `just verify` recipe. Automated checks run through `just`, not standalone shell scripts (CONTRIBUTING.md section 6), so phase 0 first moves the steps of `verification/run.sh` and `verification/make-journal.sh` into the `justfile` (`verify` and a private `_make-journal` recipe), deletes the two scripts, and updates the references in DESIGN.md. Every result goes into DESIGN.md section 6.

| # | Question | Why it matters |
|---|----------|----------------|
| V1 | Tail: compare `seek_tail, previous, next` with `seek_tail, add_match, previous, next`, on (a) a journal with entries, (b) an empty journal, (c) a filter that matches nothing yet. Then add a new file to the folder (as a `follow()` would see it) and check that the first new matching entry is returned and none is skipped. Repeat with the `seek_head` fallback from A2. | Confirms the A2 fix on every version. |
| V2 | Which field names `sd_journal_add_match` and `sd_journal_get_data` reject, and with which errno: empty, lowercase, leading digit, leading `_`, contains `=`, contains a space, non-ASCII, 64 and 65 characters. | Lets the `FieldName` check (`field_name!` and `FieldName::new`) match libsystemd exactly; where 245 and 255 differ, the stricter rule is used. |
| V3 | `sd_journal_open_namespace` with an empty name, `..`, `a/b`, a very long name, a namespace that does not exist. | Decides which names Rust rejects up front. |
| V4 | `sd_journal_open_directory` on a missing path, on a regular file, on an empty folder, on a folder that cannot be read (non-root), and on a folder that holds only a garbage `*.journal` file. | Fixes the expected results of tests 5.1. |
| V5 | Running `systemd-journald`, and `systemd-journald <namespace>`, directly in an unprivileged container, without systemd as PID 1: sockets appear, entries written to the native socket appear in the journal, SIGUSR2 rotates, `RateLimitIntervalSec=0` is honoured, `systemd-tmpfiles --create --prefix /var/log/journal` sets the `systemd-journal` group. | The live tests (5.9 to 5.12) depend on all of this. |
| V6 | As an unprivileged user (with and without the `systemd-journal` group), `sd_journal_open_namespace` with `LOCAL_ONLY | SYSTEM`: does it succeed, and which entries does it return? | Corrects 4.7 (A6). |
| V7 | Flags of the fd from `sd_journal_get_fd` (expect `O_NONBLOCK`, read from `/proc/self/fdinfo`), the value of `sd_journal_get_events` (expect `POLLIN`), and of `sd_journal_get_timeout` on a local file system (expect `UINT64_MAX`). | `AsyncFd` needs a non-blocking fd; the timeout path must be right. |
| V8 | On the damaged entries from 6.4: what `sd_journal_enumerate_data`, `get_cursor`, `get_realtime_usec` and `get_monotonic_usec` return. | 6.4 only covered `get_data`. Fixes the exact expectations of test 5.6. |
| V9 | `seek_cursor` with a malformed cursor, and with a valid cursor from another journal; `seek_monotonic_usec` with an unknown boot ID. | Fixes expectations of 5.4. |
| V10 | Append entries to a file through a running `systemd-journal-remote` (stdin kept open) and check that an inotify-based reader of the folder is woken. | If yes, the folder `follow()` test also covers appends to an existing file; if not, it covers only new files moved into the folder. |
| V11 | Open a folder whose `*.journal` file is truncated in the middle of an object (before opening). | Crash or skip decides whether this case runs in-process or only in the child-process harness. |
| V12 | Run the existing checks (now `just verify`) on the newest image (3.1). | Confirms 6.1 to 6.4 still hold on a current systemd. |

## 2. Code structure

```
Cargo.toml          rust-version = "1.74", edition 2021, [lints] (2.3)
clippy.toml         test exemptions only (2.3)
src/lib.rs          #![cfg(target_os = "linux")], re-exports, crate docs
src/sys/mod.rs      the only module with unsafe code: safe wrapper RawJournal over *mut sd_journal,
                    JournalWatch (AsyncFd over a duplicate of the journal's fd),
                    SdId128 union, boot ID, CLOCK_MONOTONIC "now", free() of libsystemd strings
src/sys/ffi.rs      extern "C" declarations and constants (private to src/sys/)
src/error.rs        Error, Result, errno helpers
src/journal.rs      Journal, Namespace, open_*, add_filter, seek
src/field_name.rs   FieldName, its constants, field_name!, __private::new_static, the name check
src/filter.rs       Filter, Priority, match building
src/seek.rs         SeekTo, BootId
src/entry.rs        EntryRef, FieldRef, field splitting
src/stream.rs       Entries, Follow, shared step function, coop, timeout
tests/...           see section 5
docker/             Dockerfile, journald.conf
justfile            every automated check and test run (3.3); no standalone shell scripts
```

Dependencies: `tokio` (A1), `futures-core` (for `Stream` and `FusedStream`), `libc` (errno values, `free`, `clock_gettime`, `POLLIN`). `libc` is not a systemd bindings crate, so D14 holds. Dev-dependencies: `tokio` (macros, rt-multi-thread), `futures` (executor, `StreamExt`), `tempfile`, `trybuild`, `static_assertions`, `fastrand` (seeded, for the fuzz test).

Linking: `#[link(name = "systemd")]` on the extern block. The build needs `libsystemd-dev`; the crate docs say so.

### 2.1 Bindings (`src/sys/`)

Only these functions are bound: `sd_journal_open_namespace`, `sd_journal_open_directory`, `sd_journal_close`, `sd_journal_add_match`, `sd_journal_seek_head`, `sd_journal_seek_tail`, `sd_journal_seek_realtime_usec`, `sd_journal_seek_monotonic_usec`, `sd_journal_seek_cursor`, `sd_journal_next`, `sd_journal_previous`, `sd_journal_get_realtime_usec`, `sd_journal_get_monotonic_usec`, `sd_journal_get_cursor`, `sd_journal_get_data`, `sd_journal_restart_data`, `sd_journal_enumerate_data`, `sd_journal_get_fd`, `sd_journal_get_events`, `sd_journal_get_timeout`, `sd_journal_process`, `sd_id128_get_boot`. All are present in v245.

Rules for the unsafe code:
- All `unsafe` in the library is in `src/sys/` (CONTRIBUTING.md section 4). `Cargo.toml`'s `[lints]` denies `unsafe_code` for every target; `src/sys/mod.rs` has `#![allow(unsafe_code)]` with a comment. Besides the libsystemd functions above, `src/sys/` binds two libc functions, `free` (for the cursor string) and `clock_gettime(CLOCK_MONOTONIC)` (to interpret `sd_journal_get_timeout`), and makes the `AsyncFd::register_with_interest` call (A9).
- `src/sys/` exposes only safe items. The central one is `RawJournal`, which owns the `*mut sd_journal`, calls `sd_journal_close` in `Drop`, and has one safe method per libsystemd call. Methods that return data borrowed from libsystemd (`get_data`, `enumerate_data`) take `&mut self` and return a slice tied to that borrow, so the borrow checker stops it from being used after a call that invalidates it. Field names are passed as `&CStr`.
- `unsafe_op_in_unsafe_fn` and `clippy::undocumented_unsafe_blocks` are denied in `[lints]` (2.3); every `unsafe` block has a `// SAFETY:` comment.
- A pointer/length pair from libsystemd becomes a slice only if the pointer is non-null; a null pointer with length 0 becomes `&[]`; a null pointer with a non-zero length becomes an `EBADMSG` error, never a panic.
- The cursor string from `sd_journal_get_cursor` is copied and then freed with `libc::free` on every path, including when copying fails.
- `unsafe impl Send for RawJournal` (in `src/sys/`); no `Sync`. `Journal` holds a `RawJournal` and is `Send` and `!Sync` without any `unsafe` of its own.
- `JournalWatch` (A9) is created lazily, on the first time `follow()` has to wait, and is stored in the `Follow` stream next to the `Journal`. `JournalWatch::new(&mut RawJournal)` gets the fd through `RawJournal::fd(&mut self) -> Result<BorrowedFd<'_>>`, whose `borrow_raw` is sound because libsystemd keeps the fd open until `sd_journal_close`, and the returned borrow cannot outlive the handle borrow. It duplicates the fd into an `OwnedFd` and registers that with `AsyncFd`. `JournalWatch::poll_wait(&self, &mut RawJournal, cx)` polls readiness, calls `sd_journal_process` and clears readiness. Because the `AsyncFd` owns its duplicate, the order in which `Follow`'s fields are dropped does not matter for safety.

### 2.2 Errors

```rust
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// libsystemd or the OS returned an error.
    Sys { call: &'static str, errno: i32 },
    /// An argument was rejected before any libsystemd call
    /// (NUL byte, invalid field name, no Tokio runtime).
    InvalidArgument { what: &'static str, reason: &'static str },
}
impl Error { pub fn errno(&self) -> Option<i32>; }
impl std::error::Error for Error {}
impl Display for Error { /* "sd_journal_next: Bad message (EBADMSG)" */ }
```

`Error` does not allocate, so it can be built safely in a forked child (test 5.8). `field()` maps `-ENOENT` to `Ok(None)`; every other negative return is `Err(Sys)`.

### 2.3 Lints that enforce "no panics"

Lint levels live in `Cargo.toml`'s `[lints]` table, so they apply to every target (library, tests, examples): `unsafe_code`, `unsafe_op_in_unsafe_fn`, and clippy's `undocumented_unsafe_blocks`, `unwrap_used`, `expect_used`, `panic`, `indexing_slicing`, `unreachable`, `todo` and `unimplemented`, all `deny`. `clippy.toml` holds only `allow-unwrap-in-tests`, `allow-expect-in-tests`, `allow-panic-in-tests` and `allow-indexing-slicing-in-tests`, so test code (unit test modules, integration tests and their helpers) may use these; a panic is how a test fails. `clippy::arithmetic_side_effects` has no such exemption, so it is denied only for the library, by `#![deny(clippy::arithmetic_side_effects)]` in `src/lib.rs` with a comment explaining why it is not in `[lints]`; each `#[cfg(test)] mod tests` in `src/` then has `#[allow(clippy::arithmetic_side_effects)]` with a comment. Slicing uses `get(..)` or slice patterns (slice patterns also work in `const fn`, verified); timeout arithmetic uses `checked_*`/`saturating_*`. Clippy runs with `-D warnings` in CI. Changing any of this needs the project owner's permission (CONTRIBUTING.md section 3).

There is exactly one exception: `__private::new_static` in `src/field_name.rs`, the support function of `field_name!`. Its `panic!` is how an invalid name becomes a compile error inside the macro's `const` item; it carries `#[allow(clippy::panic)]` and a comment saying so (DESIGN.md, "Field names"). It cannot fire because of journal data. The standards test (3.7) fails if `allow(clippy::panic)` appears anywhere else in library code outside test modules. This catches panics at review time; the tests in 5.6 catch them at run time.

### 2.4 Stream step (shared by `Entries` and `Follow`)

`poll_next` does, in this order:
1. `let coop = ready!(tokio::task::coop::poll_proceed(cx));` If this returns `Pending`, nothing was read (cancel-safe, 4.4).
2. If `tail_pending` (A2): `sd_journal_previous`; if it returns 0, `sd_journal_seek_head`. Clear the flag. An error is yielded as `Err` (after `coop.made_progress()`).
3. `sd_journal_next()`:
   - `> 0`: run the closure on a fresh `EntryRef`, `coop.made_progress()`, return `Ready(Some(result))`.
   - `< 0`: `coop.made_progress()`, return `Ready(Some(Err(..)))` (D12).
   - `0`: `Entries` marks itself ended and returns `Ready(None)`. `Follow` goes to step 4.
4. `Follow` only. Create the `JournalWatch` if that wasn't done yet (2.1; A5, A9; a failure is yielded as `Err` and retried on the next poll), then call `JournalWatch::poll_wait(&mut RawJournal, cx)`, which polls read readiness. If ready, it calls `sd_journal_process()` and then `guard.clear_ready()`, and the loop goes back to step 3. (`clear_ready` only clears readiness that was seen before; an inotify event that arrives after `process` has drained the queue still wakes the task.) If not ready: read `sd_journal_get_timeout`; if it is not `UINT64_MAX`, turn the CLOCK_MONOTONIC deadline into a `tokio::time::Instant` (`Instant` uses CLOCK_MONOTONIC on Linux) and poll the sleep; if the sleep has fired, call `sd_journal_process()` and go back to step 3. Otherwise return `Pending` (`coop` is dropped without `made_progress`, which gives the budget back).
   - A negative return from `sd_journal_process` is yielded as `Err`, then the loop continues (D12).

## 3. Test infrastructure

### 3.1 Images

`docker/Dockerfile` takes `ARG BASE` and is built three times:

| Image | systemd | Why |
|-------|---------|-----|
| `ubuntu:20.04` | 245 | Minimum supported version (D2). |
| `ubuntu:24.04` | 255 | The version the 6.x checks were made on. |
| newest Ubuntu release image at the time Phase 0 runs | current | Catches behaviour changes in current systemd (V12). |

Base images are pinned by digest. Each image installs `gcc`, `libc6-dev`, `pkg-config`, `libsystemd-dev`, `systemd`, `systemd-journal-remote`, `util-linux` (`setpriv`), `valgrind`, `strace`, Rust through rustup at the version pinned in `rust-toolchain.toml`, the 1.74 toolchain for the MSRV check, a pinned nightly toolchain for `just asan` (255 image), and `just` (`cargo install --locked` at a pinned version). The image also installs `ca-certificates`: without it cargo cannot download crates (found while checking the MSRV). It adds a user `tester` and a `docker/journald.conf` with `Storage=persistent` and `RateLimitIntervalSec=0`, installed as `journald.conf`, `journald@ns1.conf` and `journald@rot.conf` (journald's default rate limit of 10 000 messages per 30 s would otherwise drop test entries, since every test process shares one rate-limit key without systemd).

### 3.2 Inside a container: `just _ci`

The container's command is the private recipe `just _ci`, which does:

1. Write a random `/etc/machine-id`; run `systemd-tmpfiles --create --prefix /var/log/journal`.
2. Start `systemd-journald` (default namespace) and `systemd-journald ns1` and `systemd-journald rot` in the background (recipe `_start-journald`); write their PIDs to `/run/async-journal-test/<namespace>.pid`.
3. Wait (at most 10 s) until every native socket exists: `/run/systemd/journal/socket`, `/run/systemd/journal.ns1/socket`, `/run/systemd/journal.rot/socket`.
4. Export `ASYNC_JOURNAL_SYSTEMD_VERSION=$(pkg-config --modversion libsystemd)`.
5. `just _check` (3.7), then `cargo test --all-targets -- --include-ignored`, then the doc tests, all with `RUSTFLAGS="-D warnings"`.

Namespace `rot` is used only by the destructive tests (rotation, deleting archived files), so they cannot disturb other tests running at the same time.

### 3.3 The `justfile`

Every automated check runs through a `just` recipe; there are no standalone shell scripts. Recipes that need more than one command line use just's own multi-line recipe syntax inside the `justfile`. Recipes whose names start with `_` are private and run inside a container.

| Recipe | Runs on | Does |
|--------|---------|------|
| `just` | host | Lists the recipes. |
| `just test [image]` | host (macOS or Linux, with Docker) | Builds the images and runs `just _ci` in each, or only in the given one (`245`, `255`, `latest`). The source is mounted read-only at `/src`; `CARGO_TARGET_DIR` and `CARGO_HOME` are on named volumes per image, so builds against different glibc versions never mix and the host's `target/` is untouched. Fails if any image fails. |
| `just check [image]` | host | Only the checks from 3.7, in one image (default `255`). Faster than `just test` while working. |
| `just msrv` | host | `cargo +1.74 check --all-targets` with `-D warnings` in the 245 image (3.6). |
| `just fuzz [cases]` | host | The corruption fuzz test (5.6) with the given number of cases (default 20 000). |
| `just verify` | host | The libsystemd checks in `verification/` on every image (phase 0). |
| `just fmt` | host | `cargo fmt --all` and `rustfmt --edition 2021 tests/ui/*.rs`. |
| `just valgrind [cases]` | host | 3.8: the fixture, `follow()` and corruption tests under Valgrind in the 255 image; the corruption fuzz test with the given number of seeds (default 300). |
| `just fd-trace` | host | Runs `tests/fd_trace.rs` (5.16) in the 255 image. |
| `just asan` | host | Fixture and corruption tests with `RUSTFLAGS=-Zsanitizer=address` on the pinned nightly toolchain, in the 255 image (3.6). |
| `just test-latest-deps` | host | Resolves the newest compatible dependencies, then builds with `-D warnings` and runs the tests in the 255 image (3.6, nightly). |
| `just ci-lint` | host | `actionlint` (pinned Docker image) over `.github/workflows/` (3.6). |
| `just ci-ok results` | CI | Fails unless every job result in `results` (the JSON of the `needs` context) is `success` (3.6). |
| `just _ci` | container | 3.2. |
| `just _check` | container | 3.7. |
| `just _start-journald` | container | Steps 1 to 4 of 3.2. |
| `just _make-journal …` | container | Fixture generator for `verification/`, replacing `make-journal.sh`. |

On the host, the only requirements are Docker and `just`.

### 3.4 Tests that need journald

Tests that need the running journald are marked `#[ignore = "needs journald; run just test"]`. Plain `cargo test` on a Linux machine lists them as ignored instead of failing or passing silently; the harness runs them with `--include-ignored`.

### 3.5 Shared test helpers (`tests/common/mod.rs`)

- `FixtureBuilder`: builds a journal file through `systemd-journal-remote --compress=no` from export-format input, using the binary-safe export encoding (`NAME\n<le64 length><bytes>\n`) when a value contains a newline or non-UTF-8 bytes. `FixtureBuilder::standard(tag, n, first_usec)` produces the same entries as the `_make-journal` recipe (today `verification/make-journal.sh`), so the 6.x results apply directly.
- `Corrupt`: the logic of `verification/corrupt.c` ported to Rust (damage the entry object with a given realtime timestamp: type byte or size field; damage a data object by payload, handling both the 64- and 72-byte payload offsets), plus truncation, zeroing ranges, overwriting header fields, and random byte changes driven by a seed.
- `LiveWriter`: sends entries to a journald native socket (any namespace) as datagrams, with a unique `TEST_ID=<random>` field per test, so concurrent tests only see their own entries through `Filter::field(field_name!("TEST_ID"), ..)`.
- `rotate(namespace)`: SIGUSR2 to the PID from 3.2, then wait until a new archived file appears.
- `systemd_version()`: from `ASYNC_JOURNAL_SYSTEMD_VERSION`; used where 6.4 shows version-dependent results.
- `run_child(test_name, env)`: runs the current test binary again (`std::env::current_exe()`, `--exact <name> --include-ignored --test-threads=1`), optionally as `tester` through `setpriv`, and returns its exit status. A test meant only as a child returns immediately unless `ASYNC_JOURNAL_CHILD` is set.
- A `with_timeout` wrapper: every async test runs under `tokio::time::timeout` (10 s, 60 s for rotation and fuzz), so a hang fails instead of blocking CI.

### 3.6 CI (GitHub Actions)

Phase 1 adds two workflow files. `.github/workflows/ci.yml` checks every standard in CONTRIBUTING.md on every pull request into `main` and on every push to `main`; a merge is a push to `main`, so every merge is checked again after it lands, including direct pushes. `.github/workflows/nightly.yml` runs the long checks on a schedule. It is extra coverage, not a gate.

**Triggers of `ci.yml`:**
- `pull_request` with `branches: [main]` (opened, synchronized, reopened);
- `push` with `branches: [main]`;
- `merge_group`, so the same checks gate a merge queue if one is turned on later;
- `workflow_dispatch`, to rerun by hand.

**Jobs of `ci.yml`.** Every job runs on GitHub's `ubuntu-24.04` x86_64 runners, which have Docker. Every job runs only `just` recipes.

| Job | Recipe | Checks (CONTRIBUTING.md section) |
|-----|--------|------------------------------|
| `standards` | `just check 255` | 1 formatting; 2 no warnings on the pinned toolchain; 3 clippy and the lint configuration; 4 `unsafe` placement; the `#[ignore]` rule of 5 (3.7). The fastest job, so formatting and lint failures show up first. |
| `msrv` | `just msrv` | 2: no warnings on Rust 1.74. |
| `test` (matrix `245`, `255`, `latest`) | `just test <image>` | 5: every test, including the ones that need journald, on each systemd version. Each image also runs `just _check`, so the standards hold on every image, not only on 255. `fail-fast: false`, so one failing image doesn't hide the results of the others. |
| `asan` | `just asan` | 5: fixture and corruption tests under AddressSanitizer, on the nightly toolchain pinned in the 255 image (`nightly-YYYY-MM-DD`, chosen in phase 1). Catches use of libsystemd pointers after they became invalid (4.1). |
| `valgrind` | `just valgrind` | 5 (3.8). |
| `fd-trace` | `just fd-trace` | 5 (5.16). |
| `workflows` | `just ci-lint` | 6: `actionlint` (pinned Docker image) checks the workflow files themselves. |
| `ci-ok` | `just ci-ok '<results>'` | Needs every job above and runs even if some failed (`if: always()`). The recipe gets the jobs' results (`toJSON(needs)`) and fails unless all of them are `success`. A skipped or cancelled job counts as a failure. This is the one check that branch protection requires, so adding a job later doesn't mean changing repository settings. |

**Jobs of `nightly.yml`** (daily schedule, plus `workflow_dispatch`):

| Job | Recipe | Why |
|-----|--------|-----|
| `fuzz-long` (matrix over the three images) | `just fuzz 20000` | The full corruption fuzz run (5.6), too long for every PR. |
| `latest-deps` | `just test-latest-deps` | Resolves the newest compatible version of every dependency (ignoring `Cargo.lock`), then builds with `-D warnings` and runs the tests in the 255 image. This catches upstream changes such as the tokio deprecation in A9 before a user hits them. A failure here leads to a fix PR; it does not mean editing the lockfile to hide it. |

A failed nightly run notifies the repository owner through GitHub's normal workflow notifications.

**Rules for the workflow files:**
- Every step is a checkout, the installation of `just` (pinned version, checksum-verified), or a `just` recipe. No check logic lives in YAML (CONTRIBUTING.md section 6).
- No `continue-on-error`, no automatic retries of failed jobs or tests, and no `|| true`. A failure always fails the run (CONTRIBUTING.md section 5: a flaky test is a failing test).
- Every cargo command in CI uses `--locked`. `Cargo.lock` is committed, resolved for Rust 1.74 (3.3, `just msrv`), so a dependency can't change between a PR's run and the merge.
- Third-party actions are pinned to a full commit SHA, with the version in a comment. `permissions: contents: read` at the top. Every job has a `timeout-minutes`, so a hang fails the job instead of blocking it.
- `concurrency` cancels an older run when a PR gets new commits; runs on `main` are never cancelled.
- Docker image layers and cargo build output may be cached between runs (GitHub Actions cache, keyed by the Dockerfile and `Cargo.lock`). A cache only makes a run faster: a run without cache must give the same result.
- The workflows are part of the standards. Removing a job or trigger, making a check non-blocking, or loosening any of the rules above needs the project owner's permission (CONTRIBUTING.md section 6).

**Repository settings (the project owner does these; they are not files).** Protect `main`:
- require a pull request before merging;
- require the `ci-ok` status check to pass;
- require branches to be up to date before merging;
- disallow force pushes.

The plan cannot do this itself, and phase 1 is not finished until it is done.

**aarch64.** GitHub's hosted Linux runners above are x86_64. aarch64 is covered by running `just test` locally on Apple Silicon, where Docker runs arm64 Linux. An `ubuntu-24.04-arm` matrix entry can be added if the repository's plan includes those runners.

### 3.7 Code standards checks (`just _check`)

Runs inside a test container, and fails on the first broken rule from CONTRIBUTING.md. Steps 1 to 3 are cargo and rustfmt commands in the recipe. Steps 4 to 7 are a Rust integration test, `tests/standards.rs`, which walks `src/`, `tests/`, `examples/` and `benches/` with `std::fs` and reads every `.rs` file (so no shell text processing is needed, and no `git`, which refuses a repository mounted from another user), and also runs as part of `cargo test`:

1. Formatting: `cargo fmt --all --check`; `rustfmt --edition 2021 --check tests/ui/*.rs`; no `rustfmt.toml` or `.rustfmt.toml` exists.
2. Warnings: `cargo build --all-targets` and `cargo test --no-run --all-targets` with `RUSTFLAGS="-D warnings"`; `cargo doc --no-deps` with `RUSTDOCFLAGS="-D warnings"`.
3. Clippy: `cargo clippy --all-targets -- -D warnings`, on the pinned toolchain; the lint levels come from `[lints]`, `clippy.toml` and `src/lib.rs` (2.3).
4. Every `allow` attribute (`#[allow(…)]`, `#![allow(…)]`, `cfg_attr(…, allow(…))`) in a `.rs` file has a `//` comment directly above it, or directly above the group of attributes it belongs to.
5. Unsafe: no `unsafe` in `src/` outside `src/sys/` (on top of the `unsafe_code` lint from `[lints]`); `#![allow(unsafe_code)]` appears in `src/` only in `src/sys/mod.rs`; in `tests/`, every `#![allow(unsafe_code)]` has a comment (rule 4 covers that).
6. `allow(clippy::panic)` appears in library code (outside `#[cfg(test)]` modules) only on `__private::new_static`.
7. Every `#[ignore` in `tests/` is exactly `#[ignore = "needs journald; run just test"]`.
8. The lint configuration is unchanged: `Cargo.toml`'s `[lints]` still denies every lint listed in 2.3, `src/lib.rs` still has `#![deny(clippy::arithmetic_side_effects)]`, `clippy.toml` holds exactly the four test exemptions, and there is no `.clippy.toml`. Changing this list needs the project owner's permission.

Each rule in `tests/standards.rs` has its own test: a small bad sample (kept as a string in the test, so the scan does not find it) that the rule must reject, and a good one it must accept. The scan skips `tests/standards.rs` itself, since that file names the patterns it looks for.

### 3.8 Valgrind (`just valgrind`)

Valgrind memcheck runs the test binaries of 5.2 to 5.4, 5.6, 5.9 and 5.13 with:

```text
valgrind --error-exitcode=1 --leak-check=full --errors-for-leak-kinds=definite --track-fds=yes
```

- It finds invalid reads and writes, use of freed memory and definite leaks in the Rust code and inside libsystemd, which the ASan job (3.6) only partly covers because libsystemd is not built with ASan. For the corruption tests, this shows whether damaged files make libsystemd read out of bounds without crashing.
- Only *definite* leaks fail the run: libsystemd keeps internal caches that Valgrind reports as "still reachable".
- `--track-fds=yes` reports file descriptors still open at exit.
- The corruption fuzz test runs with a few hundred seeds here (default 300); all 20 000 would take too long under Valgrind.
- The child processes of `run_child` (3.5) run under Valgrind too (`--trace-children=yes`), since the corruption tests do their reading there.
- A Valgrind suppression file is allowed only for a report inside libsystemd or glibc that has been explained and approved by the project owner, like the known-crash list in 5.6. It starts empty.
- Phase 0 check V5 also confirms that Valgrind and strace work in the unprivileged containers (strace needs `ptrace`; if Docker's default profile blocks it, the recipe adds `--cap-add SYS_PTRACE`).

## 4. Unit tests (in `src/`, run in the containers)

| Module | Tests |
|--------|-------|
| `filter` | `unit("x")` gives `_SYSTEMD_UNIT=x`. `priority_at_most` for each of the 8 levels gives exactly `PRIORITY=0` to `PRIORITY=n`. Order of matches is kept. `field` with non-UTF-8 and empty values passes the bytes unchanged. `field` builds the same match from a `FieldName` of each source (macro, constant, `new`, entry), with no zero byte in the match. |
| `field_name` | The name check against a table of valid and invalid names from V2 (empty, lowercase, leading digit, leading `_`, `=`, NUL, space, non-ASCII, 64 and 65 bytes), through `FieldName::new` (the `Err` names the broken rule), and, for the valid names, also through `field_name!` in `const` items (invalid names at compile time are the compile-fail tests in 5.14). Each constant has the exact name it documents (`SYSTEMD_UNIT` is `_SYSTEMD_UNIT`). Names from the macro and the constants end in a zero byte; `as_bytes` never includes it. `Eq` and `Hash` look only at the name: the same name from the macro, `new` and an entry compares equal and hashes the same. The stack copy for names without a zero byte: a 64-byte name works; a longer one (built through the crate-internal entry constructor) gives `InvalidArgument` without calling libsystemd. |
| `entry` | Splitting `NAME=value` from `get_data`: correct prefix; empty value; value containing `=`; data shorter than the prefix, or with a different prefix, gives `EBADMSG` and does not panic. Splitting enumerated data at the first `=`; data without `=` gives `EBADMSG`. |
| `stream` | Timeout conversion: `UINT64_MAX` means none; a deadline in the past gives "now"; a deadline far in the future does not overflow. |
| `error` | `errno()`; `Display` includes the call name and the errno name; `Error` is `Send + Sync + 'static`. |
| `journal` | The mapping of each `Namespace` variant to (name pointer, flags) is exactly as in section 3 of the design. NUL in a namespace name gives `InvalidArgument`. |
| `seek` | `Priority` values 0 to 7. `BootId` `Debug` shows 32 hex digits. |
| `sys` | Compiles a small C program with the system `cc` against `<systemd/sd-journal.h>` and compares every `SD_JOURNAL_*` constant and the size and alignment of `sd_id128_t` with the Rust values. |
| static assertions | `Journal: Send + !Sync`; `Entries<F>` and `Follow<F>` are `Send` when `F: Send`, and always `Unpin`; `Error: Send + Sync`. |

## 5. Integration tests

One test file is one test binary. Tests that count open file descriptors get a binary of their own, because tests in the same binary run in parallel.

### 5.1 `tests/open.rs`
- `open_directory` on a folder with a fixture: `Ok`, entries readable.
- `open_directory` on a missing path, a regular file, an unreadable folder (run as `tester` via `run_child`), an empty folder: results exactly as found by V4.
- `open_directory` on a folder with one good fixture and one garbage `*.journal` file: `Ok`, and every entry of the good file is returned.
- Path with a NUL byte: `InvalidArgument`, no panic.
- `open_system` with each `Namespace` variant (live, ignored by default): `Ok`.

### 5.2 `tests/read.rs` (fixtures)
- `entries()` returns every entry in order, with the right `MESSAGE`, `PRIORITY`, `_SYSTEMD_UNIT`, `realtime_usec`, `monotonic_usec` and boot ID.
- Values that are binary, not UTF-8, empty, or contain `=` or a newline come back byte for byte.
- A field repeated in one entry: `field()` returns the first value, `for_each_field` returns all of them, in order, with every other field.
- `field(field_name!("MISSING"))` gives `Ok(None)`.
- The names `for_each_field` passes to its callback are exactly the field names of the entry. Each one, copied inside the callback and rebuilt with `FieldName::new` afterwards, gives `field()` the first value seen for that name.
- `cursor()` of an entry, used with `SeekTo::Cursor`, returns the same entry first.
- Two files with interleaved timestamps are merged in time order.
- A fixture under `<dir>/<machine-id>/` is read; one under `<dir>/<machine-id>.<ns>/` is not, but is read when that folder is opened directly (6.1).
- Empty folder: the stream ends at once. After the end, `next()` keeps returning `None` (A8).
- A large fixture (10 000 entries) is read completely.

### 5.3 `tests/filter.rs` (fixtures)
- `unit(a)`, `unit(a).unit(b)`, `priority_at_most` for each of the 8 levels, `unit(a).priority_at_most(Warning)`: the exact set of entries expected from the fixture.
- `field` with a non-UTF-8 value matches only that entry.
- Two `add_filter` calls combine (B3).
- A filter that matches nothing gives an empty stream.
- `Filter::field` with a name taken from `for_each_field` (inside the callback) matches the same entries as the same name from `field_name!`.

### 5.4 `tests/seek.rs` (fixtures)
- `Head`, `Realtime` (exact timestamp of an entry, between two entries, before the first, after the last), `Monotonic` (right boot ID; unknown boot ID as found by V9), `Cursor` (valid; malformed and from another journal as found by V9).
- `Tail` returns nothing from a finished fixture; with `follow()` on the folder, a file moved into the folder afterwards is returned completely (A2). Same for: filter added after `seek(Tail)`; empty folder; filter that matches nothing yet.
- Calling `seek` twice: the last call wins.
- Filter before or after the seek gives the same result for every seek kind (6.2).

### 5.5 `tests/errors.rs`
- A closure returning `Err` for every other entry: items alternate between `Ok` and `Err`, and no entry is lost (D12).
- A closure error built from a failed `field()` read is passed through unchanged.
- A closure that panics: the panic reaches the caller; dropping the stream afterwards does not crash (checked under `catch_unwind`).

### 5.6 `tests/corrupt.rs` (the "no panic on bad data" requirement)

Each case writes a damaged fixture to a temporary folder and reads it in a child process (`run_child`). The child runs a full read pass:
- `entries()` with no filter, and again with filter `_SYSTEMD_UNIT=b.service`, and again with `priority_at_most(Err)`;
- for every entry: `realtime_usec`, `monotonic_usec`, `cursor`, `field(FieldName::MESSAGE)`, `field(FieldName::PRIORITY)`, `for_each_field`;
- a `Filter` built with `Filter::field` from every name `for_each_field` returned (unchecked names, possibly odd ones from damaged data), added to a fresh `Journal` on the same file and read: `add_filter` may return `Err`, but nothing panics;
- every `SeekTo` kind (head, tail, realtime, monotonic, and the cursor of entry 3 taken from the undamaged file);
- `follow()` for 200 ms under `tokio::time::timeout`, so the `sd_journal_process` path also runs;
- at most 100 000 stream items per pass, so an endless stream of errors cannot hang the test.

The child makes no assertions of its own: it prints a line-based report of what each call returned and exits 0. A failed assertion in the child would also exit with code 101, so keeping assertions out of the child is what makes 101 mean "the library panicked". The parent judges the exit status, then checks the report against the expected results:
- exit 0: the report is checked;
- exit 101 (Rust panic): **always a test failure**;
- killed by a signal (crash inside libsystemd): a failure unless the case is in a list of known libsystemd crashes in the test file, each with the systemd version, the signal and a short explanation. The list starts empty, and a case is added only with the project owner's explicit permission (CONTRIBUTING.md section 5);
- still running after 30 s: killed, and the test fails.

Exact cases (expected results from 6.4 and V8, checked in the child and reported back to the parent):

| Case | Expected |
|------|----------|
| Entry 5 type byte damaged | No filter: entries 0–4 and 6–9, no `Err`. With the b.service filter: entries 1 and 3, then the stream ends. |
| Entry 5 size field damaged | Same as above. |
| `MESSAGE` data object of entry 5 damaged | All entries returned; `field(FieldName::MESSAGE)` on entry 5 gives `Err(EBADMSG)` on 245 and `Ok(None)` on 255 (newest image: as found by V12); the other field reads and `for_each_field` on entry 5 as found by V8. |
| File truncated at the end of the header, in the middle of an object, and at the end of the first entry | No panic; results as found by V11. |
| File header magic, `header_size`, `arena_size`, `n_objects`, `tail_object_offset` set to 0 and to `u64::MAX` | No panic. |
| Zero-length `*.journal` file; a `*.journal` file of random bytes; a `*.journal~` file with a damaged header next to a good file | No panic; the good file is read completely. |

Fuzz case: for each of N seeds (N = 200 in normal runs, set by `ASYNC_JOURNAL_FUZZ_CASES`; 20 000 in the nightly job), copy the standard 50-entry fixture and apply 1 to 8 random changes (flip a bit, write a random byte, write 8 bytes of 0x00, 0xFF or random data at an 8-byte-aligned offset, or truncate). The child then runs the full read pass. The seed is printed in every failure message so a case can be repeated with `ASYNC_JOURNAL_FUZZ_SEED=<seed>`.

Corruption in a followed folder (live harness, ignored by default): `follow()` on a folder; move in a good file, then a damaged one, then a good one. The entries of both good files arrive; no panic.

### 5.7 `tests/coop.rs`
- Current-thread runtime, 1 000-entry fixture. A spawned task sets a flag. Another spawned task reads with `entries()` and records how many entries it had read when the flag became visible. Expected: fewer than 1 000. Control: the same loop inside `tokio::task::unconstrained` reads all 1 000 first, which shows the yielding comes from this library.
- Cancel-safety under coop: read the fixture with `s.next().now_or_never()` in a loop inside a Tokio task; whenever it returns `None` (Pending, because the budget is used up), drop that future and call `tokio::task::yield_now().await` to get a fresh budget (without the yield the loop would never end). Every entry arrives exactly once and in order, and at least one `None` was seen, which shows a pending `next()` was dropped.
- `entries()` read completely under `futures::executor::block_on`, with no Tokio runtime (A5).
- `follow()` polled with no Tokio runtime: the first item is `Err(InvalidArgument)`, no panic.

### 5.8 `tests/threads.rs`
- A `Follow` moved into `tokio::spawn` on a multi-thread runtime works (live).
- In a child process started with `run_child` (so the process has few threads when it forks): open a fixture `Journal`, `fork()`; the forked child calls `journal.seek(SeekTo::Head)`, which must give `Err` with `ECHILD`, and leaves with `libc::_exit(0 or 1)` (no allocation, no drops after the fork). The parent checks the exit code. This is the only test that needs `unsafe` (`libc::fork` and `libc::_exit` are `unsafe fn`s), so it lives in its own file, `tests/fork.rs`, with `#![allow(unsafe_code)]` and a comment explaining why. Each `unsafe` block there explains why it is needed and why it is sound (CONTRIBUTING.md section 4).

### 5.9 `tests/follow.rs` (live, ignored by default)
- `follow()` on the system journal with a `TEST_ID` filter: 500 entries written by `LiveWriter` arrive in order, none missing, none twice.
- `SeekTo::Tail` + `follow()`: entries written before the seek are not returned; entries written after are.
- `follow()` with no seek starts at the head (libsystemd's default position), documented.
- Cancel-safety while waiting: `tokio::time::timeout(5 ms, s.next())` in a loop while entries are written at random intervals; every entry arrives exactly once, in order.
- `follow()` on a folder: files moved into the folder are read; appends through `systemd-journal-remote`, if V10 confirmed they wake the reader.
- The stream never ends on its own: after the last entry, `next()` stays pending for 1 s.

### 5.10 `tests/rotation.rs` (live, namespace `rot`)
- `follow()` while 2 000 entries are written with a `rotate("rot")` after every 100: all entries in order, none missing, none twice.
- After rotations, `entries()` from `Head` returns every entry from the archived and the active files.
- Archived files deleted while `follow()` is running: no panic, entries written afterwards still arrive.

### 5.11 `tests/namespaces.rs` (live)
- Entries written to `ns1` are returned by `Named("ns1")`, `NamedAndDefault("ns1")` and `All`, and not by `Default`.
- Entries written to the default namespace are returned by `Default`, `NamedAndDefault("ns1")` and `All`, and not by `Named("ns1")`.
- A namespace that does not exist: result as found by V3.

### 5.12 `tests/permissions.rs` (live, child processes run as `tester`)
- Without extra groups, and with group `systemd-journal`: what `open_system` and the stream return matches the corrected 4.7 (A6).

### 5.13 `tests/fd_leak.rs` (its own binary)
- Open and drop 300 `Journal`s; build, poll once (so the fd is registered with `AsyncFd`) and drop 300 `Follow` streams. The number of entries in `/proc/self/fd` is the same before and after.

### 5.14 Compile-fail tests (`tests/ui/`, trybuild)
- Keeping a `FieldRef` while calling `field()` again (E0499).
- Returning a `FieldRef` or an `EntryRef` from the closure.
- Using a `Journal` after `entries()` or `follow()` consumed it.
- Sharing a `Journal` between threads (`!Sync`).
- `field_name!` with an invalid name: lowercase, empty, leading digit, containing `=`, containing a NUL byte, 65 bytes long. Each must fail with the macro's "invalid journal field name" message.
- `field_name!` with something other than a string literal: a byte string, a `const`, a variable.

The expected compiler messages depend on the compiler version, so these run only on the toolchain pinned in `rust-toolchain.toml`.

### 5.15 Documentation tests
- The design's example (section 3) is in the crate docs and compiled as `no_run`.
- One fixture-based example in the docs is run for real inside the containers.

### 5.16 `tests/fd_trace.rs` (its own binary, `just fd-trace`)

Memory tools do not see a misused file descriptor (an fd closed while still in epoll, or libsystemd's fd closed by this crate), so this test checks the fd lifecycle directly. It runs a child (`run_child`) under `strace -f -e trace=inotify_init1,dup,fcntl,epoll_ctl,close`. The child opens a fixture folder, polls `follow()` until a new file has been moved in and read, and then drops the stream. The parent parses the strace log and checks:
- the fd registered with epoll (`EPOLL_CTL_ADD`) is the watch's duplicate (it comes from a `dup`/`fcntl(F_DUPFD_CLOEXEC)` of libsystemd's inotify fd, not libsystemd's fd itself), and it is removed (`EPOLL_CTL_DEL`) before it is closed, and closed exactly once;
- libsystemd's inotify fd is closed exactly once, by `sd_journal_close` (A9 makes the order between this and dropping the watch irrelevant, so the test does not check it);
- every fd the crate opened is closed by the time the child exits.

## 6. Definition of done

- All unit, integration, compile-fail and doc tests pass on all three images, in CI on x86_64 and locally on aarch64, and no test was disabled, skipped, removed or weakened without the project owner's permission.
- `just check` passes on every image: default rustfmt formatting, no compiler or rustdoc warnings (pinned toolchain and 1.74), no clippy warnings, every `allow` commented, `unsafe` only where CONTRIBUTING.md permits it.
- Every test that needs journald passes 20 runs in a row with no flaky failures.
- Nightly fuzz: 20 000 cases per image, zero Rust panics, zero unexplained crashes or hangs.
- `ci-ok` green on `main`, with branch protection requiring it; the latest nightly run (`fuzz-long`, `latest-deps`) green.
- `just asan` clean; `just valgrind` clean (no invalid accesses, no definite leaks, no fds left open); `just fd-trace` passes.
- Clippy with the lints from 2.3 is clean; no `unwrap`, `expect`, unchecked indexing or unchecked arithmetic in library code; the only `allow(clippy::panic)` is on `__private::new_static`.
- DESIGN.md updated with section 0 of this plan and with the Phase 0 results.
- Crate docs cover: permissions (4.7, corrected), the runtime requirements (Tokio IO and time drivers for `follow()`, none for `entries()`), cursor seek semantics, multiple `add_filter` calls (B3), what libsystemd hides on corrupted data (6.4), SIGBUS on files truncated while open (B5), one inotify instance per `Journal` (B6), and the `libsystemd-dev` build requirement.
