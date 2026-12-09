# async-journal — implementation plan

This plan implements [DESIGN.md](DESIGN.md). All code written under it follows the code quality standards in [CONTRIBUTING.md](CONTRIBUTING.md): default rustfmt formatting, no compiler warnings, no clippy warnings (any `allow` has a comment explaining it), `unsafe` only in the bindings module `src/sys/` (and in tests where needed, explained each time), and every test passing, with no test disabled or removed without the project owner's permission. It is split into phases. **Status: phases 0 to 5 are done** (results in DESIGN.md section 6; the decisions phase 0 raised are made: A12 and A13), except the exit criteria that need GitHub: `ci-ok` green on a pull request and on `main`, the branch protection, the first nightly runs, which the project owner is doing. Each phase has an exit criterion, and no phase starts before the previous one meets it. Testing is planned together with the code, not after it: every phase adds the tests for what it builds.

## 0. What planning found in the design

Checking the design against tokio 1.47.1 source, the libsystemd 245 headers, and a test compile of the API shape turned up these points. Points A1 to A13 are fixes to make before or during implementation. Points B1 to B6 are facts that the design does not state yet and that the code and tests rely on. All of them are written into DESIGN.md in phase 0, after the checks in 1.1 have confirmed or corrected them.

### Fixes

| # | Problem | Fix |
|---|---------|-----|
| A1 | D3 asks only for tokio feature `rt`. `AsyncFd` is behind feature `net` (`cfg_net_unix!`), and the `sd_journal_get_timeout` deadline needs `time`. | Depend on `tokio = { version = "1.53.3", default-features = false, features = ["rt", "net", "time"] }` (1.53.3 for A9). |
| A2 | `SeekTo::Tail` calls `sd_journal_previous` inside `seek()`. If the user calls `add_filter` after `seek(Tail)` (which the design allows, 6.2), `previous` has already landed on the last *unfiltered* entry. Also, on an empty journal (or a filter that matches nothing yet), `previous` returns 0 and leaves the location at "tail", and 6.3 shows that `seek_tail` + `next` behaves differently on 245 and 255. | `seek(Tail)` calls `sd_journal_seek_tail` and sets a `tail_pending` flag. On the first poll of the stream, after all filters are in place, call `sd_journal_previous`; if it returns 0 (nothing matches yet), call `sd_journal_seek_head` instead, so that every entry added later is returned. Any later `seek()` of another kind clears the flag. Phase 0 check V1 confirms this on every version before it is coded. "From now on" then means "from the first poll", which the docs must say. |
| A3 | With the original `Filter::field(name: impl Into<String>, …)`, `field("A=B", "v")` becomes the match `A=B=v`, which libsystemd reads as field `A` with value `B=v`. That is a silent wrong result. Separately, `add_filter` adds matches one by one, so an invalid name halfway through would leave some matches added and others not. | Solved by the `FieldName` type (DESIGN.md D18 and "Field names" in section 3). Names written in code are checked at compile time by `field_name!`, `FieldName::new` checks names known only at run time, and names taken from an entry never contain `=`. A name from an entry is not checked, so if damaged or unusual data gives a name that libsystemd rejects, `add_match` can still fail partway through `add_filter` (as it can with `-ENOMEM`). In both cases `add_filter` returns `Err`, and the docs say the `Journal`'s filters are then unspecified and it should be dropped. Two further rules close the remaining gaps (from a review, checked on 245 and 255): names starting with `__` are rejected, because libsystemd rejects them in both `add_match` and `get_data`; and when a name taken from an entry is copied into a C string, a name containing a NUL byte is rejected, so a damaged name can never be cut short into a different, valid one. |
| A4 | A path, namespace name, cursor or field name that contains a NUL byte cannot be passed to C. There is no libsystemd errno for that case. | `Error` gets a second variant for arguments rejected before any libsystemd call (see 2.2). |
| A5 | Registering an `AsyncFd` panics when there is no Tokio reactor, and `tokio::time::sleep` panics when the time driver is off. Polling `Follow` from another executor would panic inside this library. | Before registering, check `tokio::runtime::Handle::try_current()`. If there is no runtime, yield `Err` instead of panicking; the error rule of A10 then ends the stream on the next poll. A Tokio runtime built without `enable_io()` / `enable_time()` cannot be detected without panicking, so that requirement goes in the docs of `follow()`. `entries()` needs no runtime at all (`poll_proceed` returns `Ready` outside a runtime, checked in the tokio 1.47.1 and 1.54.1 source), and a test checks this with `futures::executor::block_on`. |
| A6 | 4.7 says an unprivileged user gets "only the calling user's own entries". With `SD_JOURNAL_SYSTEM` set (as `open_system` does), the user's own `user-<uid>.journal` files are left out, so the result is probably *no* entries. | Check V6 finds out what really happens. Correct 4.7 to match it. |
| A7 | `StreamExt::next()` (used in the design's example) needs `Self: Unpin`. A stored `tokio::time::Sleep` is `!Unpin`. | Store the sleep as `Pin<Box<Sleep>>`, created only when a finite timeout is reported, and write `impl<F> Unpin for Entries<F>` / `Follow<F>` by hand (nothing in them is pin-projected). A test asserts `Unpin`. |
| A8 | `Entries` keeps calling `sd_journal_next` after it returned `None`, so it would yield entries again if the file grew. | `Entries` remembers that it ended, keeps returning `None`, and implements `FusedStream`. `Follow` implements `FusedStream` with `is_terminated() == false`. |
| A9 | Since tokio 1.51.6 and 1.53.3 (October 2026), `AsyncFd::new` and `AsyncFd::with_interest` are deprecated as unsound, because they don't guarantee I/O safety (tokio PR #8587). With a current tokio they cause a deprecation warning, which breaks the no-warnings rule. Their replacement, `AsyncFd::register_with_interest`, is an `unsafe fn`: the fd must stay open, and refer to the same file description, until the `AsyncFd` is dropped. Found while verifying the minimum Rust version (the earlier 1.70 lockfile had picked tokio 1.47.5, from before the change). | Depend on tokio 1.53.3 or later (the 1.52.x releases lack the new function). Register a **duplicate** of libsystemd's inotify fd, in `src/sys/`: `JournalWatch` borrows the fd from the journal handle (`BorrowedFd`), duplicates it (`try_clone_to_owned`, an `OwnedFd`), and moves the duplicate into `AsyncFd::register_with_interest`. The `AsyncFd` then owns its fd, so tokio's requirement holds by construction, whatever order things are dropped in. Both copies refer to the same inotify instance, so when `sd_journal_process` drains events through libsystemd's fd, that is the same queue the watch sees, and the readiness handling in 2.4 is unchanged. This needs two `unsafe` calls, both in `src/sys/`: `register_with_interest`, and `BorrowedFd::borrow_raw` when the handle lends out libsystemd's fd. Cost: one extra fd per `follow()` stream. These are the only `unsafe` calls in `src/sys/` that are not libsystemd or libc bindings (CONTRIBUTING.md section 4). Verified on the prototype, including a live wake-up (below). |
| A10 | D12 says the stream continues with the next entry after an error. But if libsystemd keeps failing at the same read position (for example `-ECHILD` in a forked child, or `-ENOMEM`), or `follow()` is polled without a runtime, the stream would yield `Err` forever and never end, contradicting D10. 6.4 showed that `sd_journal_next` does not report corrupt data at all, so nothing yet says whether the read position moves after an error. | The owner's decision: **continue only if the position moved.** After an error from `sd_journal_next`, from the tail step of A2, from `sd_journal_process`, from the re-seek of 2.4, or from creating the watch, the stream records the read position: the cursor of the current entry (`sd_journal_get_cursor`), or "no current entry" if that call fails. If the next item would again be such an error, with no entry yielded in between and the same recorded position, the stream yields that error and then ends; `Follow::is_terminated()` becomes `true`. Errors from the user's closure, including failed field reads, never end the stream: they follow a successful `sd_journal_next`, so the position has moved. The cursor is only computed on this error path. Phase 0 check V13 records what libsystemd does to the position after an error. DESIGN.md D10, D12 and 4.6 say this. |
| A11 | D15 kept libsystemd's default data threshold without saying what it means: compressed values longer than 64 KiB come back cut short, silently, which breaks requirement 6. journald compresses large fields by default. Found in review. | The owner's decision: **per-field whole read** (DESIGN.md D15 and "Large values"). The threshold stays at libsystemd's default, read with `sd_journal_get_data_threshold` at open. Every `FieldRef` (from `field()`, `field_whole()` and `for_each_field`) reports `may_be_truncated()`: `true` when the returned `NAME=value` data is at least as long as the threshold it was read with. `EntryRef::field_whole()` sets the threshold to 0, reads, and restores it. libsystemd exposes neither whether a field is compressed nor a way to decompress into the caller's buffer, so the caller gets the "possibly cut" signal and the choice to read whole. Check V19 must confirm that a cut value is never shorter than the threshold, on every image and algorithm, before this is implemented; if it fails, the owner decides again. |
| A12 | Phase 0 (V17) showed that `sd_journal_seek_monotonic_usec` does not stop at the end of the boot, and that its edge cases differ by version (DESIGN.md 6.12). | The owner's decision: `SeekTo::Monotonic` continues into later boots, and the library resolves the seek itself at stream start, so no version difference shows (DESIGN.md 4.3a): a boot match plus `seek_monotonic_usec` and skipping earlier entries finds the target; failing that, `seek_tail` + `previous` with the boot match finds the boot's last entry, and reading starts after it; a boot with no entries starts like `Tail`. Then the caller's filters are restored and the stream seeks to the target's cursor, skipping the boot's last entry only if `sd_journal_test_cursor` says the first entry read is that entry. Verified by V20 on 245, 255 and 261 (DESIGN.md 6.18), which also showed that an unconditional skip loses an entry when the caller's filter excludes the boot's last entry. Because step 4 restores the caller's filters, the `Journal` keeps the list of filters it was given. |
| A13 | Phase 0 (V3) showed that `sd_journal_open_namespace` accepts any name and silently returns nothing for names that can't exist. | The owner's decision: `open_system` rejects a `Named`/`NamedAndDefault` name that can never be a namespace (empty, `.`, `..`, or containing `/` or NUL) with `InvalidArgument`; any other name goes to libsystemd (DESIGN.md section 3, `Namespace`). |

### Facts the code and tests depend on

| # | Fact |
|---|------|
| B1 | `sd_id128_t` is a C `union { uint8_t bytes[16]; uint64_t qwords[2]; }`, 8-byte aligned, passed **by value** to `sd_journal_seek_monotonic_usec`. Bind it as a `#[repr(C)] union` with the same two members, not as `[u8; 16]`, so the ABI matches on every architecture. A test compares size and alignment with the C header. |
| B2 | Journal files written by systemd >= 252 use the "compact" format by default, which systemd 245 cannot read. Fixture files must therefore be generated inside each test container at test time, never committed as binary files. |
| B3 | Calling `add_filter` twice combines the matches as if they were one `Filter`: `add_filter(unit(a))` followed by `add_filter(unit(b))` means `a OR b`. Documented on `add_filter` and tested. |
| B4 | Damaged journal data can crash libsystemd itself (SIGSEGV, or an `abort()` from an internal assertion). Rust cannot catch that. The corruption tests therefore run each damaged file in a child process, and tell a Rust panic (exit code 101) apart from a signal (see 5.6). |
| B5 | A journal file that is truncated *while it is mapped* can raise SIGBUS in a process reading it: it did on 245 and 261, while on 255 the reader just found no further entries (DESIGN.md 6.14). libsystemd's reader API does not handle that. This is out of scope and is documented. Files that are already truncated when they are opened are tested. |
| B6 | Each `Journal` owns one inotify instance (`sd_journal_get_fd` is called in the constructor). Linux limits inotify instances per user (`fs.inotify.max_user_instances`, often 128). Documented, including that `entries()`-only use (for example reading backups) pays for an inotify instance too. If `sd_journal_get_fd` fails in the constructor (for example because the limit is reached), `open_system`/`open_directory` close the handle and return that error. Each `follow()` stream also holds one more fd, the duplicate its watch owns (A9). Inside the test containers root shares the host's limit, so `just _ci` fails early, with an explanation, when `max_user_instances` is below 512 (3.2). |

Already settled while planning, so no change is needed: the API shape `entries<T, F>(self, f: F) -> Entries<F>` with `impl<T, F> Stream for Entries<F> where F: FnMut(&mut EntryRef<'_>) -> Result<T>` compiles (no E0207), the design's example closure compiles, and the two compile-time guarantees from 4.1 hold (holding two `FieldRef`s gives E0499; returning a `FieldRef` from the closure is a lifetime error). The `SD_JOURNAL_*` flag values in the 245 header are bits 0 to 6 as expected. Tokio's MSRV for 1.47 is 1.70.

**Minimum Rust version 1.74, verified.** The minimum is 1.74 because the lint levels live in `Cargo.toml`'s `[lints]` table (2.3), which needs Cargo 1.74; Cargo 1.70 ignores the table and prints `warning: unused manifest key: lints`. A prototype crate with the planned dependencies and the patterns this plan relies on was built against systemd 245 (Ubuntu 20.04) with `RUSTFLAGS="-D warnings"`: on Rust 1.74.1 (build of all targets, tests including a real call into libsystemd, rustfmt) and with the pinned toolchain's clippy (1.100.1). It covered the `src/sys/` wrapper with a by-value `sd_id128_t` union, `clock_gettime`, and the `JournalWatch` with its duplicated fd (A9), including a live test in which a journal file moved into a followed folder woke `follow()` through the duplicate and was read, and the process's open fd count returned to its starting value (7 before, 10 while following, 7 after dropping the stream); `field_name!` used from another crate, where an invalid name is a compile error; the `Entries`/`Follow` streams with `poll_proceed` and a boxed `Sleep`; the manual `Unpin` impls; and the lint configuration from 2.3. Two negative checks confirmed the configuration takes effect: an `unwrap()` in library code fails clippy, and `unsafe` in a test file without `#![allow(unsafe_code)]` fails to compile. The lockfile, resolved with `CARGO_RESOLVER_INCOMPATIBLE_RUST_VERSIONS=fallback`, picked tokio 1.53.3 and mio 1.2.5, and has format version 3, which Cargo 1.74 reads. An earlier run of the same prototype on Rust 1.70 also passed; the move to 1.74 supersedes it. Other things that came up: `c"…"` C-string literals need Rust 1.77 (use `CStr::from_bytes_with_nul`); clippy flags `Instant + Duration` under `arithmetic_side_effects` (use `checked_add`); a test image needs `ca-certificates` for cargo to download crates; and clippy 1.74 rejects `clippy.toml` keys it doesn't know (`allow-panic-in-tests`, `allow-indexing-slicing-in-tests`), so clippy runs only on the pinned toolchain.

## 1. Phases

| Phase | Builds | Exit criterion |
|-------|--------|----------------|
| 0 | More libsystemd checks in `verification/` (list in 1.1); `docker/Dockerfile` (3.1), which replaces `verification/Dockerfile` and `Dockerfile.newer` and builds all three images; the first `justfile`, with `verify` and `_make-journal` replacing `verification/run.sh` and `make-journal.sh`; journald running in the containers | `just verify` passes and every check has a recorded result on all three images; DESIGN.md is updated with the results and with section 0 of this plan; the harness starts journald and the namespace instances, and SIGUSR2 rotates them. There is no crate yet, so `just test` does not apply to this phase. |
| 1 | Crate skeleton, bindings module `src/sys/`, `Error`, lints, the remaining `justfile` recipes (3.3), the standards test `tests/standards.rs` (3.7), the GitHub Actions workflows with the jobs listed for phase 1 in 3.6 | `just test` runs in all containers; a deliberate `unwrap()` in a helper in `tests/common/` passes clippy, confirming that `clippy.toml`'s test exemptions cover test helpers (then removed); the FFI layout/constant test passes; `just check` enforces every rule in CONTRIBUTING.md (3.7) and passes. `ci.yml` has run on a pull request and on `main`, and `ci-ok` was green on both. A deliberately broken test PR (for example, unformatted code), opened with the project owner's go-ahead, turned `ci-ok` red, and was then closed without merging. The project owner has protected `main` with `ci-ok` as the required check (3.6). |
| 2 | Read path: `Journal::open_*`, `FieldName` and `field_name!`, `Filter`, `Priority`, `SeekTo`, `BootId`, `EntryRef`, `FieldRef`, the `Entries` stream, cooperative scheduling, the error rule (A10); CI jobs `asan` and `valgrind` (3.6) | All unit tests (section 4); integration tests 5.1 to 5.5 and 5.7 except the cases that use `follow()`; compile-fail tests 5.14; doc tests 5.15; `just asan` and `just valgrind` clean over these tests. |
| 3 | `Follow` stream; `just valgrind` extended to 5.9 and 5.13 | Every case that uses `follow()` in 5.4 and 5.7, and 5.8 to 5.13 and 5.16, pass on every image; `just valgrind` clean; `just repeat 20` passes (20 runs in a row with no flaky failures). |
| 4 | Corruption and robustness; `just asan` and `just valgrind` extended to 5.6; the nightly `fuzz-long` job (3.6) | 5.6 passes, including the fuzz run, with zero Rust panics; `just asan` and `just valgrind` clean over 5.6; the first nightly `fuzz-long` run green. |
| 5 | Docs, examples, release checks | Section 6 "Definition of done". |

### 1.1 Phase 0: checks to run before writing Rust

Each check is a small C program added to `verification/` and run on every image by the `just verify` recipe. Automated checks run through `just`, not standalone shell scripts (CONTRIBUTING.md section 6), so phase 0 first moves the steps of `verification/run.sh` and `verification/make-journal.sh` into the `justfile` (`verify` and a private `_make-journal` recipe), deletes the two scripts, and updates the references in DESIGN.md. It also moves the images to `docker/Dockerfile` (3.1), so `just verify` uses the same three images as the tests. Every check prints the return value of every libsystemd call it makes, so a failed call can never look like a normal result; phase 0 fixes the existing `tail.c` and `seek_filter.c`, which ignore some return values. Every result goes into DESIGN.md section 6.

| # | Question | Why it matters |
|---|----------|----------------|
| V1 | Tail: compare `seek_tail, previous, next` with `seek_tail, add_match, previous, next`, on (a) a journal with entries, (b) an empty journal, (c) a filter that matches nothing yet. Then add a new file to the folder (as a `follow()` would see it) and check that the first new matching entry is returned and none is skipped. Repeat with the `seek_head` fallback from A2. | Confirms the A2 fix on every version. |
| V2 | Which field names `sd_journal_add_match` and `sd_journal_get_data` reject, and with which errno: empty, lowercase, leading digit, leading `_`, leading `__`, contains `=`, contains a space, non-ASCII, 64 and 65 characters. Already known from the review (245 and 255): leading `__` and lowercase are rejected by both calls; a leading digit is accepted by both. | Lets the `FieldName` check (`field_name!` and `FieldName::new`) match libsystemd; the check may be stricter (it rejects a leading digit, as journald does when writing fields), never looser. |
| V3 | `sd_journal_open_namespace` with an empty name, `..`, `a/b`, a very long name, a namespace that does not exist. | Decides which names Rust rejects up front. |
| V4 | `sd_journal_open_directory` on a missing path, on a regular file, on an empty folder, on a folder that cannot be read (non-root), and on a folder that holds only a garbage `*.journal` file. | Fixes the expected results of tests 5.1. |
| V5 | Running `systemd-journald`, and `systemd-journald <namespace>`, directly in an unprivileged container, without systemd as PID 1: sockets appear, entries written to the native socket appear in the journal, SIGUSR2 rotates, `RateLimitIntervalSec=0` is honoured, `systemd-tmpfiles --create --prefix /var/log/journal` sets the `systemd-journal` group. Also: Valgrind runs in the container, and whether `--track-fds=yes` turns fds left open into a non-zero exit code with `--error-exitcode`; strace works (ptrace), or needs `--cap-add SYS_PTRACE`. | The live tests (5.9 to 5.12), 3.8 and 5.16 depend on all of this. |
| V6 | As an unprivileged user (with and without the `systemd-journal` group), `sd_journal_open_namespace` with `LOCAL_ONLY | SYSTEM`: does it succeed, and which entries does it return? | Corrects 4.7 (A6). |
| V7 | Flags of the fd from `sd_journal_get_fd` (expect `O_NONBLOCK`, read from `/proc/self/fdinfo`), the value of `sd_journal_get_events` (expect `POLLIN`), and of `sd_journal_get_timeout` on a local file system (expect `UINT64_MAX`). | `AsyncFd` needs a non-blocking fd; the timeout path must be right. |
| V8 | On the damaged entries from 6.4: what `sd_journal_enumerate_data`, `get_cursor`, `get_realtime_usec` and `get_monotonic_usec` return. | 6.4 only covered `get_data`. Fixes the exact expectations of test 5.6. |
| V9 | `seek_cursor` with a malformed cursor, and with a valid cursor from another journal; `seek_monotonic_usec` with an unknown boot ID. | Fixes expectations of 5.4. |
| V10 | Append entries to a file through a running `systemd-journal-remote` (stdin kept open) and check that an inotify-based reader of the folder is woken. | If yes, the folder `follow()` test also covers appends to an existing file; if not, it covers only new files moved into the folder. |
| V11 | Open a folder whose `*.journal` file is truncated in the middle of an object (before opening). | Crash or skip decides whether this case runs in-process or only in the child-process harness. |
| V12 | Run the existing checks (now `just verify`) on the newest image (3.1). | Confirms 6.1 to 6.4 still hold on a current systemd. |
| V13 | What `sd_journal_next` does to the read position after it fails: in a forked child (`-ECHILD`), call it repeatedly and compare `sd_journal_get_cursor` before and after (and whether `get_cursor` itself fails). | The error rule of A10. |
| V14 | `sd_journal_add_match` called in two separate batches on the same field gives OR; on different fields, AND. | B3. |
| V15 | A reader has a journal file mapped and is reading; the file is truncated: which signal, if any (expect SIGBUS)? | B5; documented behaviour. |
| V16 | The fd from `sd_journal_get_fd`: same number, and still open (`fcntl(F_GETFD)`), after `sd_journal_process` has handled files being added, rotated and deleted, until `sd_journal_close`. An entry appended after `get_fd` but before the first wait is still reported by `sd_journal_next` after waiting. | Soundness of `borrow_raw` (2.1); 4.3.1 (no missed events). |
| V17 | Seeks: `seek_realtime_usec` to an exact entry time, between two entries, before the first, after the last; `seek_monotonic_usec` on a fixture with two boots (does `next` continue into the later boot?); the position of a freshly opened handle (expect: head). | Exact expectations for 5.4 and 5.9, and the wording of `SeekTo` in DESIGN.md. |
| V18 | When `sd_journal_get_timeout` returns a finite deadline (for example a folder where inotify watches cannot be added, or `fs.inotify.max_user_watches` exhausted), and whether that can be set up in the container. | If it can, an integration test covers the timeout path of 2.4 step 4; if not, only the unit tests in section 4 cover it, and the plan says so. |
| V19 | Large field values: fields of 63 KiB, 64 KiB, 100 KiB and 1 MiB, uncompressed and compressed with each algorithm the image supports (XZ, LZ4, ZSTD; `systemd-journal-remote --compress=yes`, and journald for live entries). What `sd_journal_get_data` returns with the default threshold and with `sd_journal_set_data_threshold(j, 0)`: length, whether the value is cut short, and whether a cut-short value is always at least the threshold long. | The `may_be_truncated` rule of A11 (sound only if a cut value is never shorter than the threshold), and the exact expectations of the large-value tests in 5.2 and 5.9. |
| V20 | A12's resolution of `SeekTo::Monotonic`, on the V17 fixture: boot A at 3.5 s and 9 s, boot B at 0 s, 2 s and 9 s, an unknown boot, and three cases with a caller's filter; both with an unconditional skip in step 4 and with the `test_cursor` check. | Confirms A12 on every version (DESIGN.md 6.18). |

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

Only these functions are bound: `sd_journal_open_namespace`, `sd_journal_open_directory`, `sd_journal_close`, `sd_journal_add_match`, `sd_journal_seek_head`, `sd_journal_seek_tail`, `sd_journal_seek_realtime_usec`, `sd_journal_seek_monotonic_usec`, `sd_journal_seek_cursor`, `sd_journal_test_cursor`, `sd_journal_flush_matches`, `sd_journal_next`, `sd_journal_previous`, `sd_journal_get_realtime_usec`, `sd_journal_get_monotonic_usec`, `sd_journal_get_cursor`, `sd_journal_get_data`, `sd_journal_set_data_threshold`, `sd_journal_get_data_threshold`, `sd_journal_restart_data`, `sd_journal_enumerate_data`, `sd_journal_get_fd`, `sd_journal_get_events`, `sd_journal_get_timeout`, `sd_journal_process`, `sd_id128_get_boot`. All are present in v245.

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

The lints do not catch standard library methods that panic on bad input, so library code avoids them: `copy_from_slice` only into a slice taken with `get_mut(..n)` after the length was checked (as the prototype does for the 65-byte name buffer); no `split_at` (use `get`); no `RefCell`; `Duration` and `Instant` arithmetic only through `checked_*`/`saturating_*`. Review checks for these, and the corruption and fuzz tests (5.6) exercise the paths that handle data from libsystemd.

### 2.4 Stream step (shared by `Entries` and `Follow`)

`poll_next` does, in this order:
1. `let coop = ready!(tokio::task::coop::poll_proceed(cx));` If this returns `Pending`, nothing was read (cancel-safe, 4.4).
2. On the first poll only, finish a pending seek, now that all filters are in place: for `Tail` (A2), `sd_journal_previous`, or `sd_journal_seek_head` if it returns 0; for `Monotonic` (A12, DESIGN.md 4.3a), the resolution to an exact entry, which for a boot without entries continues as for `Tail`. An error is yielded as `Err` (after `coop.made_progress()`), and A10 decides whether the stream goes on.
3. `sd_journal_next()`:
   - `> 0`: run the closure on a fresh `EntryRef`, `coop.made_progress()`, return `Ready(Some(result))`.
   - `< 0`: `coop.made_progress()`, return `Ready(Some(Err(..)))` (D12), unless the rule of A10 ends the stream after this error.
   - `0`: `Entries` marks itself ended and returns `Ready(None)`. `Follow` goes to step 4.
4. `Follow` only. Create the `JournalWatch` if that wasn't done yet (2.1; A5, A9). This is the first time `follow()` has to wait, so a stream that only ever has entries available never creates its watch. A failure is yielded as `Err`, and A10 decides whether the stream goes on; then call `JournalWatch::poll_wait(&mut RawJournal, cx)`, which polls read readiness. If ready, it calls `sd_journal_process()` and then `guard.clear_ready()`, and the loop goes back to step 3, where, on a stream that has a filter (at least one match from `add_filter`; an unfiltered stream skips all of this), the first `sd_journal_next()` after a `process` that returns 0 is followed by the re-seek of DESIGN.md 4.3b (get the cursor of the last delivered entry before waiting; after the wake-up seek to it, read the entry already delivered and skip it with `sd_journal_test_cursor`, read again; with nothing delivered yet, repeat the start seek; at most once per wake-up; errors from it go through A10). (`clear_ready` only clears readiness that was seen before; an inotify event that arrives after `process` has drained the queue still wakes the task.) If not ready: read `sd_journal_get_timeout`; if it is not `UINT64_MAX` (which happens only for files on a network file system, so no integration test can reach it in the containers; V18, DESIGN.md 6.11; the unit tests in section 4 cover the conversion), turn the CLOCK_MONOTONIC deadline into a `tokio::time::Instant` (`Instant` uses CLOCK_MONOTONIC on Linux) and poll the sleep; if the sleep has fired, call `sd_journal_process()` and go back to step 3 (with the same re-seek). Otherwise return `Pending` (`coop` is dropped without `made_progress`, which gives the budget back).
   - A negative return from `sd_journal_process` is yielded as `Err` (D12), and A10 decides whether the stream goes on.

## 3. Test infrastructure

### 3.1 Images

`docker/Dockerfile` takes `ARG BASE` and is built three times:

| Image | systemd | Why |
|-------|---------|-----|
| `ubuntu:20.04` | 245 | Minimum supported version (D2). |
| `ubuntu:24.04` | 255 | The version the 6.x checks were made on. |
| `ubuntu:26.10` (the newest release when phase 0 ran) | 261 | Catches behaviour changes in current systemd (V12). |

This file replaces `verification/Dockerfile` and `verification/Dockerfile.newer` in phase 0, and `just verify` uses the same images. Base images are pinned by digest. The `latest` image's digest is moved to the newest Ubuntu release by a pull request whenever one comes out; the project owner checks for one at least every six months. Each image installs `gcc`, `libc6-dev`, `pkg-config`, `libsystemd-dev`, `systemd`, `systemd-journal-remote`, `util-linux` (`setpriv`), `valgrind`, `strace`, Rust through rustup at the version pinned in `rust-toolchain.toml`, the 1.74 toolchain for the MSRV check, a pinned nightly toolchain for `just asan` (255 image), and `just`. Phase 0 built the images without Rust (phase 1 adds the toolchains). `just` 1.59.0 is built once in a builder stage from the pinned `rust` image, as a static musl binary (with `musl-tools`, because its `blake3` dependency compiles C), so the same binary runs on every base image whatever its glibc. The image also installs `ca-certificates`: without it cargo cannot download crates (found while checking the MSRV). It adds a user `tester` and a `docker/journald.conf` with `Storage=persistent` and `RateLimitIntervalSec=0`, installed as `journald.conf`, `journald@ns1.conf`, `journald@rot1.conf`, `journald@rot2.conf` and `journald@rot3.conf` (journald's default rate limit of 10 000 messages per 30 s would otherwise drop test entries, since every test process shares one rate-limit key without systemd).

### 3.2 Inside a container: `just _ci`

The container's command is the private recipe `just _ci`, which does:

1. Fail with an explanation if `/proc/sys/fs/inotify/max_user_instances` is below 512 (B6). Write a random `/etc/machine-id`; run `systemd-tmpfiles --create --prefix /var/log/journal`.
2. Start `systemd-journald` (default namespace), `systemd-journald ns1`, and `systemd-journald rot1`, `rot2` and `rot3` in the background (recipe `_start-journald`); write their PIDs to `/run/async-journal-test/<namespace>.pid`.
3. Wait (at most 10 s) until every native socket exists: `/run/systemd/journal/socket`, and `/run/systemd/journal.<namespace>/socket` for each namespace.
4. Export `ASYNC_JOURNAL_SYSTEMD_VERSION=$(pkg-config --modversion libsystemd)`.
Steps 2 and 3 also flush the default namespace to persistent storage (SIGUSR1, then wait for `/var/log/journal/<machine-id>/system.journal`), and every container runs with `--tmpfs /run` (DESIGN.md 6.9: without both, the default journald keeps writing to `/run`).
5. `just _check` (3.7), then `cargo test --locked --all-targets -- --include-ignored`, then the doc tests, all with `RUSTFLAGS="-D warnings"`. This includes `tests/fd_trace.rs` (5.16), so strace runs on every image.

Namespaces `rot1`, `rot2` and `rot3` each belong to one of the destructive tests in 5.10 (rotation, deleting archived files), so those tests cannot disturb each other or any other test, even though tests in one binary run in parallel.

### 3.3 The `justfile`

Every automated check runs through a `just` recipe; there are no standalone shell scripts. Recipes that need more than one command line use just's own multi-line recipe syntax inside the `justfile`. Recipes whose names start with `_` are private and run inside a container. Every cargo command in every recipe uses `--locked` (the source is mounted read-only, and `Cargo.lock` must not change under a test run), except in `just lock` and `just test-latest-deps`, whose purpose is to resolve dependencies.

| Recipe | Runs on | Does |
|--------|---------|------|
| `just` | host | Lists the recipes. |
| `just test [image]` | host (macOS or Linux, with Docker) | Builds the images and runs `just _ci` in each, or only in the given one (`245`, `255`, `latest`). The source is mounted read-only at `/src`; `CARGO_TARGET_DIR` and `CARGO_HOME` are on named volumes per image, so builds against different glibc versions never mix and the host's `target/` is untouched. Fails if any image fails. |
| `just check [image]` | host | Only the checks from 3.7, in one image (default `255`). Faster than `just test` while working. |
| `just all` | host | Everything the `ci.yml` workflow runs: `just test` on every image, then `msrv`, `asan`, `valgrind` and `ci-lint`. |
| `just repeat n` | host | Runs the tests that need the test container `n` times in a row on every image, stopping at the first failure (phase 3 and section 6: `just repeat 20`). |
| `just lock` | host | Regenerates `Cargo.lock` for Rust 1.74 (`CARGO_RESOLVER_INCOMPATIBLE_RUST_VERSIONS=fallback`). |
| `just msrv` | host | `cargo +1.74 check --all-targets` with `-D warnings` in the 245 image (3.6). |
| `just fuzz [cases]` | host | The corruption fuzz test (5.6) with the given number of cases (default 20 000). |
| `just verify [image]` | host | The libsystemd checks in `verification/` on every image, or one (phase 0). Compares each image's output, after removing random IDs, process IDs and the architecture, with `verification/results/expected-<image>.txt`, and fails on any difference. |
| `just verify-update [image]` | host | Runs the same checks and records their output as the new expected results; used only after a reviewed change in libsystemd's behaviour, together with the matching update of DESIGN.md section 6. |
| `just fmt` | host | `cargo fmt --all` and `rustfmt --edition 2021 tests/ui/*.rs`. |
| `just valgrind [cases]` | host | 3.8: the fixture, `follow()` and corruption tests under Valgrind in the `latest` image; the corruption fuzz test with the given number of seeds (default 300). |
| `just fd-trace` | host | Runs only `tests/fd_trace.rs` (5.16), in the 255 image. A shortcut while working: `just test` runs it on every image. |
| `just package` | host | The release checks (phase 5), in the 255 image: `cargo publish --dry-run` in a copy of the source (metadata complete, the packaged crate builds with `-D warnings`), and the package may hold only `src/`, `examples/`, `Cargo.toml`, `Cargo.lock` and `DESIGN.md`. Nothing is uploaded. It is also step 13 of `just check`, so CI runs it in the `standards` job and in every `test` job. |
| `just asan` | host | Fixture and corruption tests with `RUSTFLAGS=-Zsanitizer=address` on the pinned nightly toolchain, in the 255 image (3.6). |
| `just test-latest-deps` | host | Resolves the newest compatible dependencies, then builds with `-D warnings` and runs the tests in the 255 image (3.6, nightly). |
| `just ci-lint` | host | `actionlint` (pinned Docker image) over `.github/workflows/` (3.6). |
| `just ci-host-setup` | CI host | Raises `fs.inotify.max_user_instances` to 1024 with `sudo sysctl` on the GitHub runner, whose default (often 128) is below what `_start-journald` requires (B6); root in the containers shares the host's limit. The first step of every job that starts containers. |
| `just ci-ok results` | CI | Fails unless every job result in `results` (the JSON of the `needs` context) is `success` (3.6). |
| `just check-branch-protection` | host, run by the project owner | Reads the protection of `main` through `gh api` and fails unless it requires a pull request, the `ci-ok` check and up-to-date branches, and forbids force pushes (3.6). Needs admin rights, so CI cannot run it. |
| `just _ci` | container | 3.2. |
| `just _check` | container | 3.7. |
| `just _start-journald` | container | Steps 1 to 4 of 3.2. |
| `just _make-journal …` | container | Fixture generator for `verification/`, replacing `make-journal.sh`. |

On the host, the only requirements are Docker and `just`.

### 3.4 Tests that need the test container

Tests that need the test container (a running journald, or strace for 5.16) are marked `#[ignore = "needs the test container; run just test"]`. Plain `cargo test` on a Linux machine lists them as ignored instead of failing or passing silently; the harness runs them with `--include-ignored`.

### 3.5 Shared test helpers (`tests/common/mod.rs`)

- `FixtureBuilder`: builds a journal file through `systemd-journal-remote --compress=no` from export-format input, using the binary-safe export encoding (`NAME\n<le64 length><bytes>\n`) when a value contains a newline or non-UTF-8 bytes. `FixtureBuilder::standard(tag, n, first_usec)` produces the same entries as the `_make-journal` recipe, so the 6.x results apply directly.
- `Corrupt`: the logic of `verification/corrupt.c` ported to Rust (damage the entry object with a given realtime timestamp: type byte or size field; damage a data object by payload, handling both the 64- and 72-byte payload offsets), plus truncation, zeroing ranges, overwriting header fields, and random byte changes driven by a seed.
- `LiveWriter`: sends entries to a journald native socket (any namespace) as datagrams (or, for entries too large for a datagram, as a sealed memfd, as `sd_journal_send` does), with a unique `TEST_ID=<random>` field per test, so concurrent tests only see their own entries through `Filter::field(field_name!("TEST_ID"), ..)`.
- `rotate(namespace)`: SIGUSR2 to the PID from 3.2, then wait until a new archived file appears. Each destructive test has its own namespace (3.2), so no other test's rotation can satisfy that wait.
- `systemd_version()`: from `ASYNC_JOURNAL_SYSTEMD_VERSION`; used where 6.4 shows version-dependent results.
- `run_child(test_name, env)`: runs the current test binary again (`std::env::current_exe()`, `--exact <name> --include-ignored --test-threads=1`), optionally as `tester` through `setpriv`, and returns its exit status. A test meant only as a child starts with the `child_only!()` macro, which returns unless `ASYNC_JOURNAL_CHILD` is set. That is the one allowed early return in a test (CONTRIBUTING.md section 5): the child's work is checked by the parent test that starts it. `tests/standards.rs` checks that `ASYNC_JOURNAL_CHILD` is read nowhere else.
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
| `test` (matrix `245`, `255`, `latest`) | `just test <image>` | 5: every test, including the ones that need the test container and the fd trace of 5.16, on each systemd version. Each image also runs `just _check`, so the standards hold on every image, not only on 255. `fail-fast: false`, so one failing image doesn't hide the results of the others. |
| `asan` | `just asan` | 5: fixture and corruption tests under AddressSanitizer, on the nightly toolchain pinned in the 255 image (`nightly-YYYY-MM-DD`, chosen in phase 1). Catches use of libsystemd pointers after they became invalid (4.1). |
| `valgrind` | `just valgrind` | 5 (3.8). |
| `verify` | `just verify` | DESIGN.md section 6 still describes libsystemd's behaviour, on x86_64 too (phase 0's results come from aarch64). A difference between the architectures is a finding to report to the project owner, not something to record silently. |
| `workflows` | `just ci-lint` | 6: `actionlint` (pinned Docker image) checks the workflow files themselves. |
| `ci-ok` | `just ci-ok '<results>'` | Needs every job above and runs even if some failed (`if: always()`). The recipe gets the jobs' results (`toJSON(needs)`) and fails unless all of them are `success`. A skipped or cancelled job counts as a failure. This is the one check that branch protection requires, so adding a job later doesn't mean changing repository settings. |

**When each job is added.** A job is added in the phase whose code it tests, so it never passes by testing nothing:
- phase 1: `standards`, `msrv`, `test`, `verify`, `workflows`, `ci-ok`, and the nightly `latest-deps`;
- phase 2: `asan` and `valgrind`, over 5.2 to 5.4; phase 3 extends `valgrind` to 5.9 and 5.13; phase 4 extends both to 5.6;
- phase 4: the nightly `fuzz-long`.

Each new job is added to `ci-ok`'s `needs` in the same change.

**Jobs of `nightly.yml`** (daily schedule, plus `workflow_dispatch`):

| Job | Recipe | Why |
|-----|--------|-----|
| `fuzz-long` (matrix over the three images) | `just fuzz 20000` | The full corruption fuzz run (5.6), too long for every PR. |
| `latest-deps` | `just test-latest-deps` | Resolves the newest compatible version of every dependency (ignoring `Cargo.lock`), then builds with `-D warnings` and runs the tests in the 255 image. This catches upstream changes such as the tokio deprecation in A9 before a user hits them. A failure here leads to a fix PR; it does not mean editing the lockfile to hide it. |

A failed nightly run notifies the repository owner through GitHub's normal workflow notifications.

**Rules for the workflow files:**
- Every step is a checkout, the installation of `just` (pinned version, checksum-verified), restoring or saving a cache with `actions/cache`, or a `just` recipe. No check logic lives in YAML (CONTRIBUTING.md section 6).
- No `continue-on-error`, no automatic retries of failed jobs or tests, and no `|| true`. A failure always fails the run (CONTRIBUTING.md section 5: a flaky test is a failing test).
- `Cargo.lock` is committed, resolved for Rust 1.74 (`just lock`), and every recipe uses `--locked` (3.3), so a dependency can't change between a PR's run and the merge.
- Third-party actions are pinned to a full commit SHA, with the version in a comment. `permissions: contents: read` at the top. Every job has a `timeout-minutes`, so a hang fails the job instead of blocking it.
- `concurrency` cancels an older run when a PR gets new commits; runs on `main` are never cancelled.
- Docker image layers and cargo build output may be cached between runs (GitHub Actions cache, keyed by the Dockerfile and `Cargo.lock`). A cache only makes a run faster: a run without cache must give the same result.
- The workflows are part of the standards. Removing a job or trigger, making a check non-blocking, or loosening any of the rules above needs the project owner's permission (CONTRIBUTING.md section 6). `tests/standards.rs` checks these rules (3.7, rule 9); `actionlint` alone does not.

**Repository settings (the project owner does these; they are not files).** Protect `main`:
- require a pull request before merging;
- require the `ci-ok` status check to pass;
- require branches to be up to date before merging;
- disallow force pushes.

The plan cannot do this itself, and phase 1 is not finished until it is done. `just check-branch-protection` (3.3) lets the owner confirm it at any time.

**aarch64.** GitHub's hosted Linux runners above are x86_64. aarch64 is covered by running `just test` locally on Apple Silicon, where Docker runs arm64 Linux. An `ubuntu-24.04-arm` matrix entry can be added if the repository's plan includes those runners.

### 3.7 Code standards checks (`just _check`)

Runs inside a test container, and fails on the first broken rule from CONTRIBUTING.md. Steps 1 to 3 are cargo and rustfmt commands in the recipe. Steps 4 to 12 are a Rust integration test, `tests/standards.rs`, which walks the repository with `std::fs` (skipping `target/` and `.git/`) and reads the files each rule needs (so no shell text processing is needed, and no `git`, which refuses a repository mounted from another user), and also runs as part of `cargo test`:

1. Formatting: `cargo fmt --all --check`; `rustfmt --edition 2021 --check tests/ui/*.rs`; no `rustfmt.toml` or `.rustfmt.toml` exists.
2. Warnings: `cargo build --locked --all-targets` and `cargo test --locked --no-run --all-targets` with `RUSTFLAGS="-D warnings"`; `cargo doc --locked --no-deps` with `RUSTDOCFLAGS="-D warnings"`. Doc tests are compiled with their warnings as errors because `src/lib.rs` has `#![doc(test(attr(deny(warnings))))]` (rule 8 checks it is there). The files in `tests/ui/` are meant not to compile, so this step and step 3 do not apply to them.
3. Clippy: `cargo clippy --locked --all-targets -- -D warnings`, on the pinned toolchain; the lint levels come from `[lints]`, `clippy.toml` and `src/lib.rs` (2.3).
4. Every `allow` attribute (`#[allow(…)]`, `#![allow(…)]`, `cfg_attr(…, allow(…))`) in a `.rs` file has a `//` comment directly above it, or directly above the group of attributes it belongs to.
5. Unsafe: no `unsafe` in `src/` outside `src/sys/` (on top of the `unsafe_code` lint from `[lints]`); `#![allow(unsafe_code)]` appears in `src/` only in `src/sys/mod.rs`; in `tests/`, every `#![allow(unsafe_code)]` has a comment (rule 4 covers that).
6. `allow(clippy::panic)` appears in library code (outside `#[cfg(test)]` modules) only on `__private::new_static`.
7. Every `#[ignore` in `src/` and `tests/` is exactly `#[ignore = "needs the test container; run just test"]`.
8. The lint configuration is exactly as in 2.3, nothing more and nothing less: `Cargo.toml`'s `[lints]` tables hold exactly the listed entries (so an added `clippy.all = "allow"` fails); `src/lib.rs` has `#![deny(clippy::arithmetic_side_effects)]` and `#![doc(test(attr(deny(warnings))))]`; `clippy.toml` holds exactly the four test exemptions; there is no `.clippy.toml`, and no `.cargo/config.toml` or `.cargo/config` (which could switch lints off through `rustflags`). Changing this list needs the project owner's permission.
9. The workflow rules of 3.6, in `.github/workflows/*.yml`: the triggers of `ci.yml` are present; top-level `permissions: contents: read`; every job has `timeout-minutes`; every `uses:` is pinned to a 40-character commit SHA and names checkout, the `just` installer or `actions/cache`; every `run:` starts with `just `; no `continue-on-error` and no `|| true`; `ci-ok` needs every other job.
10. No `*.sh` file exists in the repository (CONTRIBUTING.md section 6).
11. The list of known libsystemd crashes in `tests/corrupt.rs` (5.6) and the Valgrind suppression file (3.8) match the approved entries listed in `tests/standards.rs`: the suppression list starts empty, and the crash list has one entry, approved by the owner (systemd 245, SIGSEGV, `data_hash_table_size` = `u64::MAX`; DESIGN.md 6.20). Adding an entry means changing both in a pull request the owner approves.
12. `ASYNC_JOURNAL_CHILD` is read only inside the `child_only!` macro (3.5).

Each rule in `tests/standards.rs` has its own test: a small bad sample (kept as a string in the test, so the scan does not find it) that the rule must reject, and a good one it must accept. The scan skips `tests/standards.rs` itself, since that file names the patterns it looks for.

### 3.8 Valgrind (`just valgrind`)

Valgrind memcheck runs, in the `latest` image (its Valgrind, 3.27, is the only one of the three that turns fds left open into a failing exit code; DESIGN.md 6.9), the test binaries of 5.2 to 5.4 (from phase 2), 5.9 and 5.13 (from phase 3) and 5.6 (from phase 4) with:

```text
valgrind --error-exitcode=1 --leak-check=full --errors-for-leak-kinds=definite --track-fds=yes
```

- It finds invalid reads and writes, use of freed memory and definite leaks in the Rust code and inside libsystemd, which the ASan job (3.6) only partly covers because libsystemd is not built with ASan. For the corruption tests, this shows whether damaged files make libsystemd read out of bounds without crashing.
- Only *definite* leaks fail the run: libsystemd keeps internal caches that Valgrind reports as "still reachable".
- `--track-fds=yes` reports file descriptors still open at exit, and with Valgrind 3.27 that fails the run (V5). If the `latest` image moves to a Valgrind that does not, fds left open are still caught by 5.13 and 5.16.
- The corruption fuzz test runs with a few hundred seeds here (default 300); all 20 000 would take too long under Valgrind.
- The child processes of `run_child` (3.5) run under Valgrind too (`--trace-children=yes`), since the corruption tests do their reading there.
- A Valgrind suppression file is allowed only for a report inside libsystemd or glibc that has been explained and approved by the project owner, like the known-crash list in 5.6. It starts empty.
- Phase 0 check V5 also confirms that Valgrind and strace work in the unprivileged containers (strace needs `ptrace`; if Docker's default profile blocks it, the recipe adds `--cap-add SYS_PTRACE`).

## 4. Unit tests (in `src/`, run in the containers)

| Module | Tests |
|--------|-------|
| `filter` | `unit("x")` gives `_SYSTEMD_UNIT=x`. `priority_at_most` for each of the 8 levels gives exactly `PRIORITY=0` to `PRIORITY=n`. Order of matches is kept. `field` with non-UTF-8 and empty values passes the bytes unchanged. `field` builds the same match from a `FieldName` of each source (macro, constant, `new`, entry), with no zero byte in the match. |
| `field_name` | The name check against a table of valid and invalid names from V2 (empty, lowercase, leading digit, leading `_` (valid), leading `__` (invalid), `=`, NUL, space, non-ASCII, 64 and 65 bytes), through `FieldName::new` (the `Err` names the broken rule), and, for the valid names, also through `field_name!` in `const` items (invalid names at compile time are the compile-fail tests in 5.14). Each constant has the exact name it documents (`SYSTEMD_UNIT` is `_SYSTEMD_UNIT`). Names from the macro and the constants end in a zero byte; `as_bytes` never includes it. `Eq` and `Hash` look only at the name: the same name from the macro, `new` and an entry compares equal and hashes the same. The stack copy for names without a zero byte: a 64-byte name works; a longer one, and one containing a NUL byte (both built through the crate-internal entry constructor), give `InvalidArgument` without calling libsystemd. |
| `entry` | Splitting `NAME=value` from `get_data`: correct prefix; empty value; value containing `=`; data shorter than the prefix, or with a different prefix, gives `EBADMSG` and does not panic. Splitting enumerated data at the first `=`; data without `=` gives `EBADMSG`. `may_be_truncated` (A11): data shorter than the threshold gives `false`, data of exactly the threshold or longer gives `true`, and anything read with threshold 0 gives `false`. |
| `stream` | Timeout conversion: `UINT64_MAX` means none; a deadline in the past gives "now"; a deadline far in the future does not overflow. The error rule of A10, on a scripted sequence of results: an error at a new position continues; the same error at the same position with no entry in between yields it and ends; an entry in between resets the rule; closure errors never end the stream. |
| `error` | `errno()`; `Display` includes the call name and the errno name; `Error` is `Send + Sync + 'static`. |
| `journal` | The mapping of each `Namespace` variant to (name pointer, flags) is exactly as in section 3 of the design. Names that can never be a namespace (empty, `.`, `..`, containing `/`, containing NUL) give `InvalidArgument` for both `Named` and `NamedAndDefault` (A13); names such as `ns1`, `a.b`, `..x` are accepted. |
| `seek` | `Priority` values 0 to 7. `BootId` `Debug` shows 32 hex digits. |
| `sys` | Compiles a small C program with the system `cc` against `<systemd/sd-journal.h>` and compares every `SD_JOURNAL_*` constant and the size and alignment of `sd_id128_t` with the Rust values. |
| static assertions | `Journal: Send + !Sync`; `Entries<F>` and `Follow<F>` are `Send` when `F: Send`, and always `Unpin`; `Error: Send + Sync`. |

## 5. Integration tests

One test file is one test binary. Tests in one binary run in parallel, so anything that would disturb a parallel test gets its own binary, or its own journald namespace (5.10).

### 5.1 `tests/open.rs`
- `open_directory` on a folder with a fixture: `Ok`, entries readable.
- `open_directory` on a missing path, a regular file, an unreadable folder (run as `tester` via `run_child`), an empty folder: results exactly as found by V4.
- `open_directory` on a folder with one good fixture and one garbage `*.journal` file: `Ok`, and every entry of the good file is returned.
- Path with a NUL byte: `InvalidArgument`, no panic.
- `open_system` with each `Namespace` variant (live, ignored by default): `Ok`.

### 5.2 `tests/read.rs` (fixtures)
- `entries()` returns every entry in order, with the right `MESSAGE`, `PRIORITY`, `_SYSTEMD_UNIT`, `realtime_usec`, `monotonic_usec` and boot ID.
- Values that are binary, not UTF-8, empty, or contain `=` or a newline come back byte for byte.
- Large values (A11), in fixtures written uncompressed and with `--compress=yes`, for each compression algorithm the image supports, with values of 1 KiB, one byte under the threshold, exactly the threshold, 100 KiB and 1 MiB: a compressed value longer than the threshold comes back from `field()` cut short, as a prefix of the real value, with `may_be_truncated() == true` (lengths as found by V19); `field_whole()` returns it byte for byte, with `may_be_truncated() == false`; values shorter than the threshold come back whole with `false`; an uncompressed long value comes back whole from `field()` but reports `true`, and `field_whole()` returns the same bytes. `for_each_field` reports the same flags as `field()`. After `field_whole()`, the next `field()` on a later entry is cut at the default threshold again (the threshold was restored).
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
- `Head`, `Realtime` (exact timestamp of an entry, between two entries, before the first, after the last; as found by V17), `Monotonic` (A12: every case of V20 on its two-boot fixture, with and without a caller's filter, with the results of DESIGN.md 6.18; a boot without entries behaves like `Tail` with `entries()` and with `follow()`), `Cursor` (valid; malformed and from another journal as found by V9).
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
- for every entry: `realtime_usec`, `monotonic_usec`, `cursor`, `field(FieldName::MESSAGE)`, `field_whole(FieldName::MESSAGE)`, `field(FieldName::PRIORITY)`, `for_each_field`;
- a `Filter` built with `Filter::field` from every name `for_each_field` returned (unchecked names, possibly odd ones from damaged data), added to a fresh `Journal` on the same file and read: `add_filter` may return `Err`, but nothing panics;
- every `SeekTo` kind (head, tail, realtime, monotonic, and the cursor of entry 3 taken from the undamaged file);
- `follow()` for 200 ms under `tokio::time::timeout`, so the `sd_journal_process` path also runs;
- at most 100 000 stream items per pass. Reaching that cap fails the test, because the error rule of A10 rules out endless error streams.

The child makes no assertions of its own: it prints a line-based report of what each call returned and exits 0. A failed assertion in the child would also exit with code 101, so keeping assertions out of the child is what makes 101 mean "the library panicked". The parent judges the exit status, then checks the report against the expected results:
- exit 0: the report is checked;
- exit 101 (Rust panic): **always a test failure**;
- killed by a signal (crash inside libsystemd): a failure unless the case is in a list of known libsystemd crashes in the test file, each with the systemd version, the signal and a short explanation. The list has one approved entry (DESIGN.md 6.20: systemd 245 only), and a case is added only with the project owner's explicit permission (CONTRIBUTING.md section 5);
- still running after 30 s: killed, and the test fails.

For every case, the parent checks the exit status as above. Only the exact cases below also have their reported results compared with expectations, all taken from 6.4, V8 and V11 before the code was written. For the other passes (the other filters, the seek kinds, `follow()`) the report is kept for diagnosis but not compared, so no expectation can end up written to match what the code does.

Exact cases (expected results checked against the child's report):

| Case | Expected |
|------|----------|
| Entry 5 type byte damaged | No filter: entries 0–4 and 6–9, no `Err`. With the b.service filter: entries 1 and 3, then the stream ends. |
| Entry 5 size field damaged | Same as above. |
| `MESSAGE` data object of entry 5 damaged | All entries returned; `field(FieldName::MESSAGE)` on entry 5 gives `Err(EBADMSG)` on 245 and `Ok(None)` on 255 (newest image: as found by V12); the other field reads and `for_each_field` on entry 5 as found by V8. |
| File truncated at the end of the header, in the middle of an object, and at the end of the first entry | No panic; results as found by V11. |
| File header magic, `header_size`, `arena_size`, `n_objects`, `tail_object_offset` set to 0 and to `u64::MAX` | No panic. |
| File header `data_hash_table_size` set to `u64::MAX` (its own test; the fuzz generator keeps out of this field) | No panic; on systemd 245 the known, approved SIGSEGV (DESIGN.md 6.20), on every other version no crash. |
| Zero-length `*.journal` file; a `*.journal` file of random bytes; a `*.journal~` file with a damaged header next to a good file | No panic; the good file is read completely. |

Fuzz case: for each of N seeds (N = 200 in normal runs, set by `ASYNC_JOURNAL_FUZZ_CASES`; 20 000 in the nightly job), copy the standard 50-entry fixture and apply 1 to 8 random changes (flip a bit, write a random byte, write 8 bytes of 0x00, 0xFF or random data at an 8-byte-aligned offset, or truncate). The child then runs the full read pass. The seed is printed in every failure message so a case can be repeated with `ASYNC_JOURNAL_FUZZ_SEED=<seed>`.

Corruption in a followed folder (live harness, ignored by default): `follow()` on a folder; move in a good file, then a damaged one, then a good one. The entries of both good files arrive; no panic.

### 5.7 `tests/coop.rs`
- Current-thread runtime, 1 000-entry fixture. A spawned task sets a flag. Another spawned task reads with `entries()` and records how many entries it had read when the flag became visible. Expected: fewer than 1 000. Control: the same loop inside `tokio::task::unconstrained` reads all 1 000 first, which shows the yielding comes from this library.
- Cancel-safety under coop: read the fixture with `s.next().now_or_never()` in a loop inside a Tokio task; whenever it returns `None` (Pending, because the budget is used up), drop that future and call `tokio::task::yield_now().await` to get a fresh budget (without the yield the loop would never end). Every entry arrives exactly once and in order, and at least one `None` was seen, which shows a pending `next()` was dropped.
- `entries()` read completely under `futures::executor::block_on`, with no Tokio runtime (A5).
- `follow()` polled with no Tokio runtime, on an empty fixture: the first two items are `Err(InvalidArgument)`, then the stream ends (A10); no panic.

### 5.8 `tests/threads.rs`
- A `Follow` moved into `tokio::spawn` on a multi-thread runtime works (live).
- In a child process started with `run_child` (so the process has few threads when it forks): open a fixture `Journal`, `fork()`; the forked child calls `journal.seek(SeekTo::Head)`, which must give `Err` with `ECHILD`. It then polls an `entries()` stream on the same journal with a no-op waker: `Err(ECHILD)`, `Err(ECHILD)`, then the end (A10). It leaves with `libc::_exit(0 or 1)` (no allocation, no drops after the fork). The parent checks the exit code. This is the only test that needs `unsafe` (`libc::fork` and `libc::_exit` are `unsafe fn`s), so it lives in its own file, `tests/fork.rs`, with `#![allow(unsafe_code)]` and a comment explaining why. Each `unsafe` block there explains why it is needed and why it is sound (CONTRIBUTING.md section 4).

### 5.9 `tests/follow.rs` (live, ignored by default)
- `follow()` on the system journal with a `TEST_ID` filter: 500 entries written by `LiveWriter` arrive in order, none missing, none twice.
- `SeekTo::Tail` + `follow()`: entries written before the seek are not returned; entries written after are.
- `follow()` with no seek starts at the head (libsystemd's default position), documented.
- A 1 MiB `MESSAGE` written through journald (which compresses it), sent by `LiveWriter` as a sealed memfd over the socket, as `sd_journal_send` does for entries too large for a datagram: `field()` reports `may_be_truncated() == true`, and `field_whole()` returns the whole message byte for byte.
- Cancel-safety while waiting: `tokio::time::timeout(5 ms, s.next())` in a loop while entries are written at random intervals; every entry arrives exactly once, in order.
- `follow()` on a folder: files moved into the folder are read; appends through `systemd-journal-remote`, if V10 confirmed they wake the reader.
- The stream never ends on its own: after the last entry, `next()` stays pending for 1 s.
- The held-back entry (DESIGN.md 4.3b, 6.19). Deterministic: on a folder, the count of entries of the data object `_SYSTEMD_UNIT=b.service` is set one too low in place (the state of the race), the stream reads what it can and finds nothing, the count is put right, and the last entry must arrive (it does not without the re-seek, on every version). By chance: the burst tests above, the tail test and `rotation.rs` rot1 read while journald writes, with no closing entry. On a folder, a wake-up that finds nothing (a file with an entry that the filter excludes is moved in) after entries were read from the head, a realtime, a cursor, a monotonic time or a tail seek, and before any entry was read (head, realtime, monotonic past the end of the boot), and after the file of the last delivered entry was deleted: nothing is delivered twice, from before the start, or lost, and no `Err` item appears.

### 5.10 `tests/rotation.rs` (live; each test has its own namespace)
- Namespace `rot1`: `follow()` while 2 000 entries are written with a `rotate("rot1")` after every 100: all entries in order, none missing, none twice.
- Namespace `rot2`: after rotations, `entries()` from `Head` returns every entry from the archived and the active files.
- Namespace `rot3`: archived files deleted while `follow()` is running: no panic, entries written afterwards still arrive.

### 5.11 `tests/namespaces.rs` (live)
- Entries written to `ns1` are returned by `Named("ns1")`, `NamedAndDefault("ns1")` and `All`, and not by `Default`.
- Entries written to the default namespace are returned by `Default`, `NamedAndDefault("ns1")` and `All`, and not by `Named("ns1")`.
- A namespace that does not exist: `open_system` succeeds and returns no entries (V3). An impossible name (A13) gives `InvalidArgument`.

### 5.12 `tests/permissions.rs` (live, child processes run as `tester`)
- Without extra groups, and with group `systemd-journal`: what `open_system` and the stream return matches the corrected 4.7 (A6).

### 5.13 `tests/fd_leak.rs` (its own binary)
- One test function, so nothing else in the binary opens fds at the same time: open and drop 300 `Journal`s; then, 300 times, build a `Follow` stream on an empty fixture folder, poll it once (with nothing to read it has to wait, so its watch is created and registered), and drop it. The number of entries in `/proc/self/fd` is the same before and after.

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

### 5.16 `tests/fd_trace.rs` (its own binary; runs on every image in `just test`, and alone with `just fd-trace`)

Memory tools do not see a misused file descriptor (an fd closed while still in epoll, or libsystemd's fd closed by this crate), so this test checks the fd lifecycle directly. It runs a child (`run_child`) under `strace -f -e trace=inotify_init1,dup,fcntl,epoll_ctl,close`. The child opens a fixture folder, polls `follow()` until a new file has been moved in and read, and then drops the stream. The parent parses the strace log and checks:
- the fd registered with epoll (`EPOLL_CTL_ADD`) is the watch's duplicate (it comes from a `dup`/`fcntl(F_DUPFD_CLOEXEC)` of libsystemd's inotify fd, not libsystemd's fd itself), and it is removed (`EPOLL_CTL_DEL`) before it is closed, and closed exactly once;
- libsystemd's inotify fd is closed exactly once, by `sd_journal_close` (A9 makes the order between this and dropping the watch irrelevant, so the test does not check it);
- every fd the crate opened is closed by the time the child exits.

### 5.17 `tests/examples.rs` (phase 5)
The programs in `examples/` are run for real: `entries` (an `entries()` read of a directory, with `--unit`, `--priority-at-most`, `--since-usec` and `--all-fields`) over a fixture, and `follow` (a `follow()` stream) over a directory with `--from-start`, then a file moved into the directory; both with bad arguments and a missing folder. `cargo test --all-targets` builds examples only in test mode, so the tests build the programs again with `cargo build --examples` into `<target>/examples-test` and run them. `just check` builds, lints and formats the examples (`cargo build`, `clippy` and `fmt` all use `--all-targets`).

## 6. Definition of done

- All unit, integration, compile-fail and doc tests pass on all three images, in CI on x86_64 and locally on aarch64, and no test was disabled, skipped, removed or weakened without the project owner's permission.
- `just check` passes on every image: default rustfmt formatting, no compiler or rustdoc warnings (pinned toolchain and 1.74), no clippy warnings, every `allow` commented, `unsafe` only where CONTRIBUTING.md permits it.
- Every test that needs the test container passes 20 runs in a row with no flaky failures (`just repeat 20`).
- Nightly fuzz: 20 000 cases per image, zero Rust panics, zero unexplained crashes or hangs.
- `ci-ok` green on `main`, with branch protection requiring it (`just check-branch-protection` passes, run by the owner); the latest nightly run (`fuzz-long`, `latest-deps`) green.
- `just asan` clean; `just valgrind` clean (no invalid accesses and no definite leaks; no fds left open, if V5 showed Valgrind can fail on that, otherwise 5.13 and 5.16 cover it); 5.16 passes on every image.
- Clippy with the lints from 2.3 is clean; no `unwrap`, `expect`, unchecked indexing or unchecked arithmetic in library code; the only `allow(clippy::panic)` is on `__private::new_static`.
- DESIGN.md updated with section 0 of this plan and with the Phase 0 results.
- Crate docs cover: permissions (4.7, corrected), the runtime requirements (Tokio IO and time drivers for `follow()`, none for `entries()`), cursor seek semantics, large values and `field_whole()` (D15, A11), the error rule (A10), multiple `add_filter` calls (B3), what libsystemd hides on corrupted data (6.4), SIGBUS on files truncated while open (B5), the SIGSEGV of systemd 245 on a damaged `data_hash_table_size` (DESIGN.md 6.20), one inotify instance per `Journal` (B6), and the `libsystemd-dev` build requirement.
