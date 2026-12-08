# async-journal — design

An async Rust library for reading the systemd journal on Linux, built on libsystemd's `sd-journal` API.

Status: design agreed, not implemented yet. Section 6 records libsystemd behaviour verified in Docker containers (scripts in [`verification/`](verification/)).

## 1. Requirements

1. Read entries from the live system journal, and from directories of backup journal files.
2. Follow new entries continuously, including across journald file rotation.
3. Seek to a wall-clock (realtime) or monotonic time.
4. Filter by exact field values, at least priority and systemd unit.
5. Deliver matching entries through a standard `futures::Stream`.
6. Make no internal copies of journal data; let the user copy explicitly when needed.

## 2. Decisions

| # | Topic | Decision |
|---|-------|----------|
| D1 | Backend | FFI binding to libsystemd (`sd-journal`). No pure-Rust parser. |
| D2 | Minimum systemd | **v245** (needed for journal namespaces). Rules out RHEL 8 (239) and Debian 10 (241); Ubuntu 20.04 (245), Debian 11 (247), RHEL 9 (252) are supported. |
| D3 | Runtime | Tokio only, **>= 1.53.3**, features `rt`, `net` and `time`. Needs `tokio::task::coop::poll_proceed` (public since 1.47, see D17) and `AsyncFd::register_with_interest` (1.53.3; the older `AsyncFd` constructors are deprecated as unsound). |
| D4 | Backup format | Native journal files only (`*.journal`, `*.journal~`). Export format and externally compressed archives are out of scope. |
| D5 | Live vs. backup | Two separate use cases sharing all code. The only difference is the constructor (`open_system` vs. `open_directory`). No merging of sources into one stream. |
| D6 | Filters | Exact `FIELD=value` matches only. No exclusion, regex, prefix or range matching. |
| D7 | Unit filter | Exact `_SYSTEMD_UNIT=<unit>` match. Not `journalctl -u` semantics (systemd's own messages about the unit, user units and globs are not included). |
| D8 | Priority filter | "At most N" is expanded into `PRIORITY=0` OR … OR `PRIORITY=N`, as `journalctl -p` does. |
| D9 | Stream shape | Projection stream: the user passes a closure that gets a borrowed entry and returns an owned value of the user's type. |
| D10 | Follow end | `follow()` never ends on its own, on any source, except after a repeated error (D12). `entries()` ends at the current end of the data, or after a repeated error. |
| D11 | Caught-up signal | Not provided. |
| D12 | Errors | Every error libsystemd reports is returned as an `Err` item. The stream continues only if the read position moved: if a read error (from `sd_journal_next`, `sd_journal_process`, the tail step, or creating the watch) happens again at the same position, with no entry in between, the stream yields it and ends. The position is the cursor of the current entry, or "no current entry"; it is only computed after an error. Errors from the user's closure, including failed field reads, never end the stream. Otherwise the user decides whether to stop. See 4.6, and 6.4 for what libsystemd does and does not report. |
| D13 | Namespaces | Supported through `sd_journal_open_namespace` (v245). |
| D14 | FFI bindings | Custom hand-written `extern "C"` bindings for only the functions used. No third-party bindings crate. All `unsafe` code in the library is confined to the bindings module `src/sys/` (libsystemd, plus libc `free` and `clock_gettime`, plus `BorrowedFd::borrow_raw` and tokio's `AsyncFd::register_with_interest` for watching a duplicate of libsystemd's fd), which exposes only safe items; the rest of the crate has `deny(unsafe_code)`. See CONTRIBUTING.md. |
| D15 | Large values | libsystemd's data threshold stays at its default (64 KiB), so reading a field never decompresses more than that by itself. Every value reports whether it may have been cut short (`FieldRef::may_be_truncated`), and the caller decides whether to read that field whole (`EntryRef::field_whole`, threshold 0 for that one read). Whether a field is compressed cannot be known: libsystemd's API doesn't expose it. See "Large values" in section 3. |
| D16 | Permissions | Not handled in code. Getting access to the journal (root, or membership in `systemd-journal`/`adm`) is the responsibility of the application and its developer or user. Documented prominently (see 4.7). |
| D17 | Cooperative scheduling | Streams take part in Tokio's per-task budget through `tokio::task::coop::poll_proceed`, so long backlogs don't starve other tasks (see 4.5). |
| D18 | Field names | A `FieldName` type that cannot be changed once built. Names written in code are checked at compile time by the `field_name!` macro (or are predefined constants), at no run-time cost. Names read from an entry are taken as valid and not checked. Names known only at run time go through `FieldName::new`, which checks them; this is the fallback, not the intended use. See "Field names" in section 3. |
| D19 | Minimum Rust | **1.74**, because the lint configuration lives in `Cargo.toml`'s `[lints]` table (see CONTRIBUTING.md). Verified with a prototype on Rust 1.74 and systemd 245 (PLAN.md section 0). |

## 3. Public API

```rust
pub type Result<T> = std::result::Result<T, Error>;

pub struct Journal { /* sd_journal*, fd */ }

pub enum Namespace {
    /// The default journal.
    Default,
    /// Only this namespace (journald instance systemd-journald@NAME).
    Named(String),
    /// This namespace plus the default one (SD_JOURNAL_INCLUDE_DEFAULT_NAMESPACE).
    NamedAndDefault(String),
    /// Every namespace (SD_JOURNAL_ALL_NAMESPACES).
    All,
}

impl Journal {
    /// Live journal: sd_journal_open_namespace(…, SD_JOURNAL_LOCAL_ONLY | SD_JOURNAL_SYSTEM | <namespace flags>).
    pub fn open_system(ns: Namespace) -> Result<Self>;

    /// Backup journal files: sd_journal_open_directory(path, 0).
    /// Reads journal files in `path` and in machine-ID subfolders, but not in
    /// namespace subfolders (`<machine-id>.<namespace>/`); see 6.1.
    pub fn open_directory(path: impl AsRef<Path>) -> Result<Self>;

    pub fn add_filter(&mut self, filter: Filter) -> Result<()>;
    pub fn seek(&mut self, to: SeekTo) -> Result<()>;

    /// Ends when the current end of the journal is reached.
    pub fn entries<T, F>(self, f: F) -> Entries<F>
    where
        F: FnMut(&mut EntryRef<'_>) -> Result<T>;

    /// Never ends: waits for new entries and keeps going through rotations.
    pub fn follow<T, F>(self, f: F) -> Follow<F>
    where
        F: FnMut(&mut EntryRef<'_>) -> Result<T>;
}

// Entries<F> and Follow<F> implement futures::Stream<Item = Result<T>>.

pub struct Filter { /* … */ }

impl Filter {
    pub fn new() -> Self;
    /// _SYSTEMD_UNIT=<unit>
    pub fn unit(self, unit: impl Into<String>) -> Self;
    /// PRIORITY=0 | … | PRIORITY=<p>
    pub fn priority_at_most(self, p: Priority) -> Self;
    /// Any exact match, FIELD=value. Value is raw bytes.
    pub fn field(self, name: FieldName<'_>, value: impl Into<Vec<u8>>) -> Self;
}

#[repr(u8)]
pub enum Priority { Emerg = 0, Alert, Crit, Err, Warning, Notice, Info, Debug }

pub enum SeekTo {
    /// Start at the first entry.
    Head,
    /// Start after the last entry that exists now: only entries added later are returned.
    /// Implemented as sd_journal_seek_tail + sd_journal_previous (see 6.3).
    Tail,
    /// First entry at or after this time, in microseconds since the Unix epoch.
    Realtime(u64),
    /// First entry at or after this CLOCK_MONOTONIC time (microseconds) within the given boot.
    Monotonic { boot_id: BootId, usec: u64 },
    /// The entry with this cursor.
    Cursor(String),
}

pub struct BootId([u8; 16]);
impl BootId {
    /// sd_id128_get_boot
    pub fn current() -> Result<Self>;
}

/// A journal field name. Cannot be changed once built.
/// Eq, Hash and Debug look only at the name bytes.
#[derive(Clone, Copy)]
pub struct FieldName<'a> { /* name bytes, and whether a zero byte follows them */ }

impl FieldName<'_> {
    pub const MESSAGE: FieldName<'static>;           // MESSAGE
    pub const PRIORITY: FieldName<'static>;          // PRIORITY
    pub const SYSLOG_IDENTIFIER: FieldName<'static>; // SYSLOG_IDENTIFIER
    pub const SYSTEMD_UNIT: FieldName<'static>;      // _SYSTEMD_UNIT

    /// The name, without the zero byte. ASCII for names from the macro, the constants
    /// and new(); for names from an entry, whatever bytes the entry holds.
    pub fn as_bytes(&self) -> &[u8];
}

impl<'a> FieldName<'a> {
    /// Checks the name at run time. Only for names not known until run time;
    /// use field_name! for names written in code.
    pub fn new(name: &'a str) -> Result<Self>;
}

/// field_name!("NAME") is a FieldName<'static> checked at compile time.
/// Accepts only a string literal; an invalid name is a compile error.
#[macro_export]
macro_rules! field_name {
    ($s:literal) => {{
        const N: $crate::FieldName<'static> = $crate::__private::new_static(concat!($s, "\0"));
        N
    }};
}

pub struct EntryRef<'j> { /* borrows the Journal */ }

impl EntryRef<'_> {
    pub fn realtime_usec(&self) -> Result<u64>;
    pub fn monotonic_usec(&self) -> Result<(u64, BootId)>;
    /// libsystemd allocates this string itself.
    pub fn cursor(&self) -> Result<String>;
    /// First value of the field. Takes &mut self: only one field borrow can exist at a time.
    pub fn field(&mut self, name: FieldName<'_>) -> Result<Option<FieldRef<'_>>>;
    /// Like field(), but reads the value whole however long it is: sets libsystemd's
    /// data threshold to 0 for this one read, then restores it. See "Large values".
    pub fn field_whole(&mut self, name: FieldName<'_>) -> Result<Option<FieldRef<'_>>>;
    /// Every field, including repeated ones: (name, value). The names are not checked
    /// and are valid only inside the callback.
    pub fn for_each_field(&mut self, f: impl FnMut(FieldName<'_>, FieldRef<'_>)) -> Result<()>;
}

pub struct FieldRef<'e> { /* &'e [u8], and the threshold it was read with */ }
impl FieldRef<'_> {
    /// Raw value bytes (without the "NAME=" prefix). Not guaranteed UTF-8.
    pub fn value(&self) -> &[u8];
    /// true if the value may have been cut short by libsystemd's data threshold;
    /// false means the value is certainly complete. See "Large values".
    pub fn may_be_truncated(&self) -> bool;
}
```

### Filter semantics

`Filter` maps directly onto sd-journal matching: matches on the same field are ORed, matches on different fields are ANDed. Example: `.unit(a).unit(b).priority_at_most(Warning)` means `(unit = a OR unit = b) AND priority <= 4`. No `sd_journal_add_disjunction`/`add_conjunction` is needed for anything this API can express.

`add_filter` and `seek` can be called in either order (verified, 6.2).

### Field names

A valid name is 1 to 64 bytes of `A`–`Z`, `0`–`9` and `_`, does not start with a digit, and does not start with `__`. This is the rule journald applies when it writes fields. libsystemd's reader is slightly looser: on 245 and 255 it rejects lowercase names and names starting with `__` (both `sd_journal_add_match` and `sd_journal_get_data`), but accepts a leading digit. So the library's rule is stricter, never looser. The length limit is still to be confirmed (PLAN.md, check V2).

There are three ways to get a `FieldName`:

| Source | Checked | Cost |
|--------|---------|------|
| `field_name!("…")` and the constants on `FieldName` | At compile time. An invalid name, an empty string or a byte string is a compile error; so is anything that is not a string literal (a `const` or a variable), because the macro needs the literal for `concat!`. | None at run time. |
| The names `for_each_field` passes to its callback | Not checked: a name read from an entry is taken as valid. It is split off at the first `=`, so it can never contain `=`. If damaged data produces an odd name and it is passed back to libsystemd, the result is an `Err`, never a panic or a wrong match (a name containing a NUL byte is rejected before libsystemd sees it; see below). | None. |
| `FieldName::new(&str)` | At run time; the `Err` says which rule was broken. | One pass over at most 64 bytes. |

libsystemd needs the name as a C string, ending in a zero byte. The macro hands `concat!($s, "\0")` to the support function, so names from the macro and the constants carry that zero byte from compile time and are passed to libsystemd as they are. Names from an entry or from `new()` have no zero byte: `EntryRef::field` copies them into a 65-byte buffer on the stack first (no heap allocation). A name longer than 64 bytes, or one containing a NUL byte, can only come from damaged data; it gives `Err` without calling libsystemd. The NUL check matters: without it, the C string would end at the NUL, and libsystemd would look up a shorter, different name. `Filter::field` copies the name into its own `FIELD=value` buffer in every case, because `sd_journal_add_match` needs the name and value in one buffer.

Because names from an entry are not checked, `sd_journal_add_match` can still reject one (only with damaged or unusual data) after `add_filter` has already added earlier matches. `add_filter` then returns `Err`; the `Journal`'s filters are unspecified from that point and it should be dropped. The same applies if `add_match` fails with `-ENOMEM`.

A name from `for_each_field` points into libsystemd's buffer and is valid only inside the callback. To use it later, copy its bytes and build a `FieldName` with `new()`, which checks it again.

The macro expands in the user's crate, so the function it calls must be public. It lives in a hidden module, the pattern serde and other crates use for macro support, so `FieldName`'s docs stay clean:

```rust
#[doc(hidden)]
pub mod __private {
    // Not public API and not covered by semver; used only by field_name!.
    #[allow(clippy::panic)] // see below
    pub const fn new_static(s: &'static str) -> FieldName<'static> { /* check, or panic */ }
}
```

The `panic!` in `new_static` is the only exception to the library's no-panic rule, so it needs the explicit `#[allow(clippy::panic)]` and a comment saying why. It fires as a compile error inside the macro's `const` item. At run time it can only fire if someone calls the hidden function directly with a bad name, never because of journal data. A prototype (built with rustc 1.100) confirmed that an invalid name, a byte string and a non-literal are all rejected at compile time. The macro uses a `const` item rather than an inline `const { }` block, which would need Rust 1.79. The whole pattern, including the compile error for an invalid name, was also verified on Rust 1.70, and on 1.74, the crate's minimum (PLAN.md section 0).

### Large values

libsystemd decompresses a compressed field only up to a size threshold, 64 KiB by default (`sd_journal_set_data_threshold`), and returns the value cut short there. journald compresses large fields by default, so a long `MESSAGE` from a live journal can be affected. Uncompressed values are never cut: libsystemd returns them straight from the mapped file.

The library leaves the threshold at libsystemd's default (it reads the actual value with `sd_journal_get_data_threshold` when the journal is opened) and lets the caller decide, per field:

```rust
if let Some(msg) = entry.field(FieldName::MESSAGE)? {
    if msg.may_be_truncated() {
        // Decompresses the whole value, however long. Copy it out if you need to keep it.
        let whole = entry.field_whole(FieldName::MESSAGE)?;
    }
}
```

- `may_be_truncated()` is `true` when the data libsystemd returned (`NAME=value`) is at least as long as the threshold, and `false` otherwise. `false` is a guarantee that the value is complete. `true` only means "possibly": libsystemd's API does not say whether a field is compressed, so a long uncompressed value reports `true` too. Re-reading such a value with `field_whole()` is cheap, since nothing needs decompressing. This rule is sound only if libsystemd never cuts a value below the threshold; PLAN.md check V19 confirms that on every supported version and compression algorithm before it is implemented.
- `field_whole()` sets the threshold to 0, reads the field, and sets the threshold back. The whole value is decompressed into libsystemd's internal buffer and returned borrowed, like any other value; copying it into a buffer of the caller's own is the caller's choice. libsystemd cannot decompress into a buffer the caller provides. If setting the threshold fails, the error is returned.
- `for_each_field` passes each value as a `FieldRef`, so the flag is there too. A value found to be possibly cut short can be read whole afterwards with `field_whole()`, once the callback has returned.
- A value read with `field_whole()` reports `may_be_truncated() == false`.

### Example

```rust
use async_journal::{field_name, FieldName, Filter, Journal, Namespace, Priority, SeekTo};
use futures::StreamExt;

struct Line {
    realtime_usec: u64,
    priority: Option<u8>,
    pid: Option<u32>,
    message: String,
}

#[tokio::main]
async fn main() -> async_journal::Result<()> {
    // For backups: Journal::open_directory("/backup/journal")?
    let mut journal = Journal::open_system(Namespace::Default)?;

    journal.add_filter(
        Filter::new()
            .unit("nginx.service")
            .unit("postgresql.service")
            .priority_at_most(Priority::Warning),
    )?;
    journal.seek(SeekTo::Realtime(1_765_000_000_000_000))?;

    let mut lines = journal.follow(|entry| {
        let realtime_usec = entry.realtime_usec()?;
        let priority = entry
            .field(FieldName::PRIORITY)?
            .and_then(|f| std::str::from_utf8(f.value()).ok()?.parse().ok());
        let pid = entry
            .field(field_name!("_PID"))? // checked at compile time
            .and_then(|f| std::str::from_utf8(f.value()).ok()?.parse().ok());
        let message = entry
            .field(FieldName::MESSAGE)?
            .map(|f| String::from_utf8_lossy(f.value()).into_owned()) // explicit copy
            .unwrap_or_default();
        Ok(Line { realtime_usec, priority, pid, message })
    });

    while let Some(line) = lines.next().await {
        let line = line?;
        println!("{} [{:?}] {:?} {}", line.realtime_usec, line.priority, line.pid, line.message);
    }
    Ok(())
}
```

## 4. Behaviour

### 4.1 Copying
- The library makes no copies of journal data. All copies happen in the user's closure. The one exception is small: a field name taken from an entry (or built with `FieldName::new`) is copied, at most 64 bytes on the stack, when it is passed to `field()`, because libsystemd needs a zero-terminated name (see "Field names" in section 3).
- Unavoidable copies made by libsystemd itself: compressed fields (XZ/LZ4/ZSTD) are decompressed into libsystemd's internal buffer (up to the data threshold, or whole with `field_whole()`; see "Large values" in section 3), and `cursor()` strings are allocated by libsystemd.
- Data returned by `sd_journal_get_data` is valid only until the next `get_data`/`enumerate_data` call or until the read position moves. The API enforces this at compile time: `field()` takes `&mut self` and the borrow cannot escape the closure.

### 4.2 Stream ownership and threads
- `entries()` and `follow()` consume the `Journal`, so streams are `'static` and can be passed to `tokio::spawn` (requires `F: Send`).
- `Journal` is `Send` but not `Sync`: libsystemd allows a handle to be used from any thread, one thread at a time.
- A handle must not be used in a child process after `fork()`; libsystemd returns `-ECHILD`. This surfaces as an `Err`.

### 4.3 Following (`follow()`)
1. `sd_journal_get_fd()` is called once inside the constructor, right after opening, so no file-change events are missed between opening and the first wait (to be confirmed by PLAN.md check V16). If it fails (for example when the inotify instance limit is reached), the constructor closes the handle and returns the error.
2. The fd is registered with `tokio::io::unix::AsyncFd` lazily, the first time a `Follow` stream has to wait because no entry is available (constructors are synchronous and may run outside a Tokio runtime). What is registered is a duplicate of libsystemd's fd (`try_clone_to_owned`), owned by the `AsyncFd`. Registration uses `AsyncFd::register_with_interest`, an `unsafe fn` whose caller promises the fd stays open while the `AsyncFd` exists; owning the duplicate keeps that promise by construction. Both fds refer to the same inotify instance, so `sd_journal_process` drains the same queue the watch reports on. This happens in `src/sys/`, and costs one extra fd per `Follow` stream.
3. Loop: `sd_journal_next()`. On `> 0`, run the closure and yield its result. On `0` (end of data), wait for the fd to become ready (event mask from `sd_journal_get_events()`) or for the deadline from `sd_journal_get_timeout()` to pass, then call `sd_journal_process()` and go back to `sd_journal_next()`. `SD_JOURNAL_INVALIDATE` (files added or removed, e.g. rotation) needs no special handling beyond continuing the loop.
4. On a directory journal, `follow()` waits on the directory watch when the data runs out. It ends only when the stream is dropped (or wrapped in `tokio::time::timeout`).

### 4.4 Cancellation
- `next()` is cancel-safe. Advancing the read position and running the closure both happen inside one poll, so dropping a pending `next()` future never loses an entry.

### 4.5 Cooperative scheduling
`.await` only hands control back to the executor when the awaited future returns `Pending`. While entries are available, `poll_next` returns `Ready` every time, so a loop like `while let Some(x) = stream.next().await` over a large backlog never yields: other tasks on the same worker thread wait until the backlog is drained.

Tokio's own I/O types solve this with a per-task budget. The stream will take part in it: each `poll_next` calls `tokio::task::coop::poll_proceed(cx)` and marks progress when it yields an entry. When the task's budget is used up, the stream returns `Pending` and is woken immediately, exactly like Tokio's sockets and channels. No tuning is needed. If `poll_proceed` itself returns `Pending`, nothing has been read, so this stays cancel-safe (4.4). `poll_proceed` became public in tokio 1.47 (feature `rt`); the crate needs tokio 1.53.3 anyway (D3).

### 4.6 Errors
- Every negative return code from libsystemd becomes an `Error` carrying the errno and the name of the failed call.
- Errors from the user's closure (including failed field reads) are passed through as the stream item.
- After an error the stream continues with the next entry, as long as the read position moved. A read error that happens again at the same position, with no entry in between, is yielded and then ends the stream (D12). This covers errors that cannot go away by retrying at the same place, such as `-ECHILD` after `fork()` or polling `follow()` without a Tokio runtime. Otherwise the user stops by breaking out of the loop.
- libsystemd hides some corruption completely; this library cannot report what libsystemd does not. See 6.4.

### 4.7 Permissions (documentation)
The crate documentation will state: the library does not check or obtain journal access. Without root or membership in the `systemd-journal` (or `adm`) group, `open_system` still succeeds but only returns the calling user's own entries, with no error. Providing access is the responsibility of the application and whoever deploys or runs it.

## 5. Limits from systemd v245
- No sequence numbers on entries (`sd_journal_get_seqnum` needs v254).
- `sd_journal_open_directory` accepts only `SD_JOURNAL_OS_ROOT` as a flag before v246; the library passes 0.

## 6. Verified libsystemd behaviour

Checked on systemd 245 (Ubuntu 20.04, the minimum) and systemd 255 (Ubuntu 24.04), with minimal C programs against fixture journal files written by `systemd-journal-remote`. Reproduce with `verification/run.sh`.

### 6.1 Namespace subfolders
`sd_journal_open_directory` on a parent folder reads `<parent>/<machine-id>/` but **not** `<parent>/<machine-id>.<namespace>/`. Pointing it directly at the namespace folder reads that namespace. Same on 245 and 255.

Consequence: to read a backed-up namespace, pass the namespace folder itself to `open_directory`. Documented on `open_directory`.

### 6.2 Filter before or after seek
For every seek kind (head, tail, realtime, monotonic, cursor), adding the match before or after the seek gave identical results. Same on 245 and 255. No ordering rule is needed in the API.

### 6.3 Seeking to the tail is version-dependent
`sd_journal_seek_tail` followed by `sd_journal_next` returns the **last existing entry** on 245, but **nothing** on 255. `seek_tail` + `sd_journal_previous` + `sd_journal_next` behaves the same on both: `previous` lands on the last (matching) entry and `next` returns 0 until new entries arrive.

Consequence: `SeekTo::Tail` is implemented as `seek_tail` followed by `previous`, giving "only entries added from now on" on every supported version.

### 6.4 Corrupted data
Entry 5 of 10 was damaged in three ways. Results were the same on 245 and 255 unless noted.

| Damage | No filter | With a filter matching entries 1, 3, 5, 7, 9 |
|--------|-----------|-----------------------------------------------|
| Entry object type byte | Entry 5 silently skipped, all others returned. `sd_journal_next` never returns an error. | Entries 1, 3 returned, then the stream **ends**. 5, 7 and 9 are silently lost. |
| Entry object size field | Same as above. | Same as above. |
| A field (data object) of entry 5 | All entries returned. Reading that field fails: `-EBADMSG` on 245, **`-ENOENT` on 255**. | Same: all matching entries returned, field read fails the same way. |

Consequences:
- The assumption that iteration moves on after an error holds, but in a different form than expected: libsystemd never reports a damaged entry from `sd_journal_next` at all. It skips the entry, or, with a filter active, may silently stop reading that file early. The library cannot detect or report either case.
- Damaged fields are reported, as errors from `field()` / `for_each_field()`. On systemd >= 255 (at least) a damaged field is indistinguishable from a missing field: `-ENOENT` maps to `Ok(None)`.
- The "return the error, then continue" behaviour (D12, 4.6) therefore applies to errors libsystemd actually returns: field reads, cursor/timestamp reads, and any errors from `sd_journal_next` or `sd_journal_process` in other situations.

## 7. Testing
- Development host is macOS; the crate is Linux-only (`#[cfg(target_os = "linux")]`). Tests run in Linux containers and in Linux CI, on systemd 245, 255 and the newest Ubuntu release (PLAN.md section 3).
- Fixture journal files are generated with `systemd-journal-remote` from export-format input (see `verification/make-journal.sh`).
- Rotation test: follow a live journal, force rotation by sending SIGUSR2 to journald (`journalctl --rotate` needs systemd as PID 1, which the test containers don't run), check no entries are lost.
