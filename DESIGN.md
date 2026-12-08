# async-journal — design

An async Rust library for reading the systemd journal on Linux, built on libsystemd's `sd-journal` API.

Status: implemented (phases 0 to 5 of [PLAN.md](PLAN.md)); the checks that need GitHub are still to be done by the owner (for-owner-review.md). Section 6 records libsystemd behaviour verified on systemd 245, 255 and 261 in Docker containers (checks in [`verification/`](verification/), run with `just verify`).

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
| D12 | Errors | Every error libsystemd reports is returned as an `Err` item. The stream continues only if the read position moved: if a read error (from `sd_journal_next`, `sd_journal_process`, the tail step, the re-seek of 4.3b, or creating the watch) happens again at the same position, with no entry in between, the stream yields it and ends. The position is the cursor of the current entry, or "no current entry"; it is only computed after an error. Errors from the user's closure, including failed field reads, never end the stream. Otherwise the user decides whether to stop. See 4.6, and 6.4 for what libsystemd does and does not report. |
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

#[non_exhaustive]
pub enum Error {
    /// libsystemd or the OS returned an error.
    Sys { call: &'static str, errno: i32 },
    /// An argument was rejected before any libsystemd call: a NUL byte in a path,
    /// namespace, cursor or field name; an invalid field name; no Tokio runtime.
    InvalidArgument { what: &'static str, reason: &'static str },
}

pub struct Journal { /* sd_journal*, fd */ }
// Further derives, beyond what is shown: Filter: Debug, Clone, Default, PartialEq, Eq.
// Namespace and SeekTo: Debug, Clone, PartialEq, Eq. Priority: Debug, Clone, Copy,
// PartialEq, Eq, Hash, PartialOrd, Ord.

/// A name given to Named or NamedAndDefault that can never be a namespace (empty, ".",
/// "..", or containing '/' or a NUL byte) makes open_system return
/// Err(InvalidArgument). Any other name is passed to libsystemd; a namespace that
/// doesn't exist opens without an error and returns no entries (6.7).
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
    /// Start after the last entry that exists when the stream is first polled: only
    /// entries added later are returned. Implemented as sd_journal_seek_tail; on the
    /// first poll, after all filters are in place, sd_journal_previous, or
    /// sd_journal_seek_head if nothing matches yet (see 6.3 and 6.5).
    Tail,
    /// First entry at or after this time, in microseconds since the Unix epoch.
    Realtime(u64),
    /// The first entry of the given boot at or after this CLOCK_MONOTONIC time
    /// (microseconds), then onwards in time, into later boots too. If the boot has no
    /// entry at or after that time, reading starts right after the boot's last entry,
    /// so the first entry may be from a later boot. If the boot has no entries at all,
    /// the stream starts empty, like Tail. To read only one boot, add a _BOOT_ID filter.
    /// Resolved to an exact entry when the stream starts; see 4.3a.
    Monotonic { boot_id: BootId, usec: u64 },
    /// The entry with this cursor. A malformed cursor is an error. If no entry has this
    /// cursor (for example one from another journal), reading starts at the position in
    /// time the cursor names (6.12).
    Cursor(String),
}

/// Clone, Copy, PartialEq, Eq, Hash. Display and Debug both show the 32 lowercase hex
/// digits (the form of the journal field `_BOOT_ID`).
pub struct BootId([u8; 16]);
impl BootId {
    /// sd_id128_get_boot
    pub fn current() -> Result<Self>;
    /// A boot ID the caller knows, for `SeekTo::Monotonic`.
    pub fn from_bytes(bytes: [u8; 16]) -> Self;
    pub fn as_bytes(&self) -> &[u8; 16];
}
impl fmt::Display for BootId { /* 32 lowercase hex digits */ }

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
    /// and new(); for names from an entry, whatever bytes the entry holds. The result
    /// has the name's own lifetime `'a`, not the borrow of the `FieldName`.
    pub fn as_bytes(&self) -> &'a [u8];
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

/// Debug, Clone, Copy, PartialEq, Eq.
pub struct FieldRef<'e> { /* &'e [u8], and the may_be_truncated flag computed when it was read */ }
impl<'e> FieldRef<'e> {
    /// Raw value bytes (without the "NAME=" prefix). Not guaranteed UTF-8. Has the
    /// lifetime `'e` of the borrowed entry, not that of the `FieldRef`.
    pub fn value(&self) -> &'e [u8];
    /// true if the value may have been cut short by libsystemd's data threshold;
    /// false means the value is certainly complete. See "Large values".
    pub fn may_be_truncated(&self) -> bool;
}
```

### Filter semantics

`Filter` maps directly onto sd-journal matching: matches on the same field are ORed, matches on different fields are ANDed. Example: `.unit(a).unit(b).priority_at_most(Warning)` means `(unit = a OR unit = b) AND priority <= 4`. No `sd_journal_add_disjunction`/`add_conjunction` is needed for anything this API can express.

`add_filter` and `seek` can be called in either order (verified, 6.2).

### Field names

A valid name is 1 to 64 bytes of `A`–`Z`, `0`–`9` and `_`, does not start with a digit, and does not start with `__`. This is the rule journald applies when it writes fields. libsystemd's reader is looser (6.6, the same on 245, 255 and 261): it rejects lowercase names and names starting with `__` (both `sd_journal_add_match` and `sd_journal_get_data`), but accepts a leading digit and has no length limit. So the library's rule is stricter, never looser.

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
- **Re-verify on every new systemd version.** `field_whole()` restores the threshold while the borrowed value is still in use. That is sound only because `sd_journal_set_data_threshold` does nothing but check its arguments and store the number (read in the source of v245, v255, v259 and `main`): it does not touch the mapped data or the decompression buffer that the returned pointer refers to. libsystemd's documentation lists the calls that invalidate the pointer (the next `sd_journal_get_data`, `enumerate_data`, `restart_data`, `next`, `previous`), and `set_data_threshold` is not among them, but the documentation does not promise it stays that way. Before the crate supports a new systemd version, its `sd_journal_set_data_threshold` must be read again; if it ever does more than store the number, `field_whole()` has to copy the value or restore the threshold later (at the start of the next read). The same note is in the `SAFETY` comment of `RawJournal::get_data_whole`.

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
- A handle must not be used in a child process after `fork()`; libsystemd returns `-ECHILD` from every call (6.15). This surfaces as an `Err`, and the stream ends after the second one (D12).
- `Entries` and `Follow` are `Unpin` whatever the closure is (nothing in them is pin-projected; the timeout sleep is boxed), so `StreamExt::next()` works on them directly. Both implement `FusedStream`: `Entries` keeps returning `None` once it has ended, and `Follow` reports terminated only after the error rule of D12 ended it.
- `entries()` needs no runtime at all: it can be polled by any executor, for example `futures::executor::block_on`. `follow()` needs a Tokio runtime with the IO and time drivers enabled. Without any Tokio runtime it yields `Err(InvalidArgument)` instead of panicking; a runtime built without `enable_io()` or `enable_time()` cannot be detected without panicking, so that requirement is documented on `follow()`.

### 4.3 Following (`follow()`)
1. `sd_journal_get_fd()` is called once inside the constructor, right after opening, so the inotify watches exist before the first wait. (6.11 showed that even a late `get_fd` finds files added before it, because setting up the watches rescans the folders; the early call is kept as the simple, safe order.) If it fails (for example when the inotify instance limit is reached), the constructor closes the handle and returns the error. Each `Journal` therefore holds one inotify instance, also when only `entries()` is used; Linux limits these per user (`fs.inotify.max_user_instances`, often 128). The fd keeps its number and stays open until `sd_journal_close`, through files being added, rotated and deleted (6.11).
2. The fd is registered with `tokio::io::unix::AsyncFd` lazily, the first time a `Follow` stream has to wait because no entry is available (constructors are synchronous and may run outside a Tokio runtime). What is registered is a duplicate of libsystemd's fd (`try_clone_to_owned`), owned by the `AsyncFd`. Registration uses `AsyncFd::register_with_interest`, an `unsafe fn` whose caller promises the fd stays open while the `AsyncFd` exists; owning the duplicate keeps that promise by construction. Both fds refer to the same inotify instance, so `sd_journal_process` drains the same queue the watch reports on. This happens in `src/sys/`, and costs one extra fd per `Follow` stream.
3. Loop: `sd_journal_next()`. On `> 0`, run the closure and yield its result. On `0` (end of data), wait for the fd to become ready (event mask from `sd_journal_get_events()`) or for the deadline from `sd_journal_get_timeout()` to pass, then call `sd_journal_process()` and go back to `sd_journal_next()`. If that first `sd_journal_next()` after `sd_journal_process()` returns 0, the stream seeks again and reads once more (4.3b). `SD_JOURNAL_INVALIDATE` (files added or removed, e.g. rotation) needs no special handling beyond continuing the loop.
4. On a directory journal, `follow()` waits on the directory watch when the data runs out. It ends only when the stream is dropped (or wrapped in `tokio::time::timeout`).

### 4.3b The re-seek after a wake-up (a libsystemd race)
With a match set, libsystemd can fail to return the newest entry of a file until another entry is appended to it (6.19). `follow()` works around this; the owner approved the workaround and its documentation on `follow()`.

- **When.** Only after `sd_journal_process()` has run (an inotify wake-up, or the deadline of `sd_journal_get_timeout`), and only if the first `sd_journal_next()` after it returns 0. At most once per wake-up: the re-seek is followed by one more read, never by a loop, so an idle stream does not spin. **Only on a stream with a filter**, that is, one that has at least one match added through `add_filter` (the race needs a match, 6.19). A stream without a filter skips the re-seek and the `sd_journal_get_cursor` before the wait entirely, so it pays nothing for the workaround. The decision depends on the caller's matches only: the temporary `_BOOT_ID` match of a monotonic seek (4.3a) is removed again before the stream reads and does not count, and `add_filter` of an empty `Filter` adds no match.
- **Where to.** The stream keeps `resume`, the position it is at:
  - After an entry has been delivered: `After(cursor)`, the cursor of the last delivered entry. It is read with `sd_journal_get_cursor` just before the stream waits (once per wait that followed at least one entry), not after the wake-up: `sd_journal_process` may have dropped the current file (for example a rotation), and then the cursor cannot be read.
  - Before any entry has been delivered: the seek that started the stream, again. `Head` (no seek, `SeekTo::Head`, or a tail seek that found no entry yet), `Realtime(usec)`, or `At(cursor)` (`SeekTo::Cursor`, and a monotonic seek that resolved to an entry). A tail seek that landed on an entry (`sd_journal_previous`) and a monotonic seek that ended just after the boot's last entry (4.3a) are `After(cursor)` of that entry, which must not be delivered either.
- **How.** `sd_journal_seek_cursor(cursor)` (or `seek_head` or `seek_realtime_usec`), then `sd_journal_next()`. For `After(cursor)`, `sd_journal_test_cursor(cursor)` on the entry it returns says whether it is the one already delivered: if so, it is skipped and `sd_journal_next()` is called again, which finds the entry that was held back; if not (the entry's file is gone, or the cursor was only a boundary), that entry is new and is delivered. Nothing is delivered twice, and nothing is lost. The skip check also covers a failure in between: if `sd_journal_test_cursor` or the second `next` fails, the journal is on the delivered entry and the next read goes on after it.
- **Errors.** An error from `sd_journal_get_cursor`, the seek, or the reads of the re-seek is yielded as an `Err` item and is subject to the error rule (D12): a seek that fails leaves libsystemd's position unchanged.
- **Cancel safety and scheduling** are as before: the re-seek happens inside the poll that read nothing, and anything it finds is delivered in the same poll, so a dropped `next()` never loses an entry. The stream still takes part in Tokio's budget.
- **Cost.** On a stream with a filter, one `sd_journal_get_cursor` (a malloc and a copy) per wait that followed an entry, and one seek and one or two reads per wake-up that finds nothing; a stream without a filter pays nothing. libsystemd's seek to a cursor looks the position up in every journal file, so a stream with a match on a busy journal, woken by entries it does not want, pays that for each of them. This is documented on `follow()`. `entries()` does not wait and has no workaround; on a journal that is being written it can end before the newest entry.

### 4.3a Monotonic seeks
libsystemd's `sd_journal_seek_monotonic_usec` behaves differently on each supported version at the edges (6.12): past the boot's last entry it returns nothing (245), everything from the head (255) or the next boot (261); for a boot with no entries, everything (245, 255) or nothing (261). A boot filter alone doesn't fix this. So `seek(Monotonic)` only records the request, and the stream resolves it to an exact entry when it starts (where the tail step of `SeekTo::Tail` runs), using only behaviour that is the same on all three versions (verified by check V20, 6.18):

1. Set only the match `_BOOT_ID=<boot>`, call `sd_journal_seek_monotonic_usec(boot, usec)`, and read forward, skipping entries whose monotonic time is below `usec`. Every entry read belongs to that boot, and the skipping also undoes 255's jump to the head. The first remaining entry is the target.
2. If none is left: with the boot match still set, `sd_journal_seek_tail` and `sd_journal_previous` give the boot's last entry; the target is "just after" it.
3. If the boot has no entries at all: the stream continues exactly as for `SeekTo::Tail`.
4. Flush the matches, add the caller's filters again (the `Journal` keeps them; 6.2 shows their order relative to the seek doesn't matter), and `sd_journal_seek_cursor(target)`. When the target is "just after" the boot's last entry, the first entry read is skipped only if it is that entry (`sd_journal_test_cursor`): if the caller's filter excludes it, `sd_journal_next` already lands on the first matching entry after it, and skipping unconditionally would lose that entry (V20 shows this on all three versions).

The cost is a one-time lookup when the stream starts.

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
- Damaged data could in principle crash libsystemd itself (SIGSEGV, or `abort()` from an internal assertion); Rust cannot catch that. The corruption tests (PLAN.md 5.6) watch for it in child processes. One such crash is known and approved: systemd 245 dies with SIGSEGV when a journal file's `data_hash_table_size` header field is `u64::MAX` and a match is set (6.20). It is the only entry of `KNOWN_LIBSYSTEMD_CRASHES`, and it applies to 245 only.
- A journal file that is truncated *while* it is being read raises SIGBUS on systemd 245 and 261 (6.14). libsystemd's reader does not handle that, and neither can this library. Files already truncated when opened are handled: they return no entries, without an error.

### 4.7 Permissions (documentation)
The crate documentation states: the library does not check or obtain journal access. `open_system` reads only the system journal files (`SD_JOURNAL_SYSTEM`). Verified on 245, 255 and 261 (6.10):
- Without root or membership in the `systemd-journal` (or `adm`) group, `open_system` still succeeds, with no error, but returns **no entries at all**, not even the calling user's own: those are in the user's own journal file, which `SD_JOURNAL_SYSTEM` leaves out.
- With the `systemd-journal` group, it returns the system journal's entries, but still not entries from per-user journal files.

Providing access is the responsibility of the application and whoever deploys or runs it.

### 4.8 Implementation notes
- `sd_id128_t` is a C union of 16 bytes and two 64-bit words, 8-byte aligned, and is passed by value to `sd_journal_seek_monotonic_usec`. The binding uses a `#[repr(C)]` union with the same members, so the ABI matches on every architecture.
- Journal files written by systemd 252 and later use the "compact" format by default, which 245 cannot read; 255 and later also write keyed hashes, which 245 skips (6.17). Test fixtures are therefore generated inside each test container, never committed as binary files.

## 5. Limits from systemd v245
- No sequence numbers on entries (`sd_journal_get_seqnum` needs v254).
- `sd_journal_open_directory` accepts only `SD_JOURNAL_OS_ROOT` as a flag before v246; the library passes 0.

## 6. Verified libsystemd behaviour

Checked on systemd **245** (Ubuntu 20.04, the minimum), **255** (Ubuntu 24.04) and **261** (Ubuntu 26.10, the newest release), with small C programs in [`verification/`](verification/) run by `just verify` in the test images (`docker/Dockerfile`). Fixtures are written by `systemd-journal-remote`. The results are recorded in [`verification/results/`](verification/results/) (`expected-<image>.txt`, with random IDs, process IDs and the architecture removed), and `just verify` fails whenever a run differs from them, so a change in libsystemd's behaviour cannot pass unnoticed. **All results so far come from aarch64** (December 2026); the CI `verify` job runs the same checks on x86_64 from phase 1 (PLAN.md 3.6), and any difference there will be recorded here. Results are the same on all three versions unless a version is named. Where a statement comes from reading libsystemd's source (tags v245 and v255) rather than from a check, it says so. Section numbers 6.5 onwards name the check (V1 to V20, PLAN.md 1.1) they come from.

### 6.1 Namespace subfolders
`sd_journal_open_directory` on a parent folder reads `<parent>/<machine-id>/` but **not** `<parent>/<machine-id>.<namespace>/`. Pointing it directly at the namespace folder reads that namespace.

Consequence: to read a backed-up namespace, pass the namespace folder itself to `open_directory`. Documented on `open_directory`.

### 6.2 Filter before or after seek
For every seek kind (head, tail, realtime, monotonic, cursor), adding the match before or after the seek gave identical results. No ordering rule is needed in the API.

### 6.3 Seeking to the tail is version-dependent
`sd_journal_seek_tail` followed by `sd_journal_next` returns the **last existing entry** on 245, but **nothing** on 255 and 261. `seek_tail` + `sd_journal_previous` + `sd_journal_next` behaves the same on all three: `previous` lands on the last (matching) entry and `next` returns 0 until new entries arrive.

Consequence: `SeekTo::Tail` is built on `seek_tail` followed by `previous`; 6.5 completes the picture.

### 6.4 Corrupted data
Entry 5 of 10 was damaged in three ways.

| Damage | No filter | With a filter matching entries 1, 3, 5, 7, 9 |
|--------|-----------|-----------------------------------------------|
| Entry object type byte | Entry 5 silently skipped, all others returned, and fully readable. `sd_journal_next` never returns an error. | Entries 1, 3 returned, then the stream **ends**. 5, 7 and 9 are silently lost. |
| Entry object size field | Same as above. | Same as above. |
| A field (data object) of entry 5 | All entries returned. See below for the reads on entry 5. | Same: all matching entries returned. |

Reads on entry 5 when its `MESSAGE` data object is damaged (check V8):

| Call | 245 | 255, 261 |
|------|-----|----------|
| `sd_journal_get_data("MESSAGE")` | `-EBADMSG` | **`-ENOENT`** |
| `sd_journal_get_realtime_usec`, `sd_journal_get_monotonic_usec`, `sd_journal_get_cursor` | OK | OK |
| `sd_journal_enumerate_data` | 2 fields, then `-EBADMSG` | 3 of 4 fields, then the end: the damaged field is **silently skipped** |

The first version of V8 recorded `-EBADMSG` for `sd_journal_get_realtime_usec` on 245. That was a defect in the check, not in libsystemd: `verification/v08_damaged.c` printed five results through `rv()`, which rotates through four buffers, so the "realtime" column showed the `enumerate_data` result. Fixed and re-recorded: the timestamp, the monotonic time and the cursor of the entry are read fine on all three versions. Also on 245: `sd_journal_get_data` walks an entry's data objects in order, so a field stored *after* the damaged one (`PRIORITY` in the fixture entry) is unreadable too (`-EBADMSG`), while on 255 and later it reads normally.

Consequences:
- libsystemd never reports a damaged entry from `sd_journal_next`. It skips the entry, or, with a filter active, may silently stop reading that file early. The library cannot detect or report either case.
- On 245, damaged fields are reported, as errors from `field()` and `for_each_field()` (`realtime_usec()`, `monotonic_usec()` and `cursor()` still work), and so are fields stored after the damaged one. On 255 and later a damaged field is indistinguishable from a missing one: `field()` gives `Ok(None)`, and `for_each_field()` leaves it out.
- The "return the error, then continue" behaviour (D12, 4.6) therefore applies to errors libsystemd actually returns: field reads, cursor and timestamp reads, and errors from `sd_journal_next` or `sd_journal_process` in other situations (6.15).

### 6.5 Starting at the tail (V1)
A folder is opened, the position is set up as listed, then a new file with 4 entries (new-0 to new-3, units a and b alternating; filter b matches new-1 and new-3) is moved into the folder, and the rest is read.

| Scenario | 245 | 255, 261 |
|----------|-----|----------|
| Entries exist; `seek_tail`, `previous`, no filter | new-0 to new-3 | new-0 to new-3 |
| Entries exist; `seek_tail`, `previous`, then filter b (the order before A2) | new-1, new-3 | new-1, new-3 |
| Entries exist; `seek_tail`, filter b, `previous` (A2) | new-1, new-3 | new-1, new-3 |
| Empty folder; `seek_tail`, `previous` returns 0, no fallback | **only new-3** | **nothing** |
| Empty folder; as above, then `seek_head` (A2's fallback) | new-0 to new-3 | new-0 to new-3 |
| Filter matching nothing yet; `previous` returns 0, no fallback | **only new-3** | **nothing** |
| Filter matching nothing yet; then `seek_head` (fallback) | new-0 to new-3 | new-0 to new-3 |

Consequence: A2 is confirmed. `seek_tail`, then the filters, then on the first poll `previous`, or `seek_head` when `previous` returns 0, gives exactly the new matching entries on every version. Without the fallback, new entries are lost.

### 6.6 Field names (V2)
| Name | `sd_journal_add_match` | `sd_journal_get_data` |
|------|------------------------|------------------------|
| `X`, `_X`, `X1` | accepted | accepted |
| Leading digit (`1X`) | accepted | accepted |
| 65 and 300 characters | accepted | accepted (no length limit; the source has none) |
| Empty, `__X`, lowercase, mixed case, a space, non-ASCII | `-EINVAL` | `-EINVAL` |
| `A=B` | accepted, as field `A` with value `B=1` | `-EINVAL` |

Consequence: the `FieldName` rule (section 3, "Field names") is stricter than libsystemd's reader, never looser: it also rejects a leading digit and names over 64 bytes, as journald does when it writes fields. `A=B` in a match is exactly the silent misreading `FieldName` prevents.

### 6.7 Namespace names (V3)
`sd_journal_open_namespace` accepts any name: an empty name, `..`, `a/b`, 300 characters and a namespace that does not exist all open without an error and return no entries. `NULL` (default), `ns1`, `ns1` with `SD_JOURNAL_INCLUDE_DEFAULT_NAMESPACE`, and `SD_JOURNAL_ALL_NAMESPACES` return the expected entries.

Consequence (owner's decision): libsystemd gives no feedback on a wrong namespace name, so the library rejects names that can never be a namespace (empty, `.`, `..`, or containing `/` or NUL) with `InvalidArgument`. Any other name is passed through; one that doesn't exist returns no entries (section 3, `Namespace`).

### 6.8 `open_directory` on unusual paths (V4)
| Path | Result |
|------|--------|
| Missing | `-ENOENT` |
| A regular file | `-ENOTDIR` |
| An empty folder | Opens; no entries |
| A folder with only a garbage `*.journal` file | Opens; no entries, no error |
| A folder the caller cannot read | `-EACCES` |

### 6.9 journald in the test containers (V5)
journald runs in an unprivileged container without systemd as PID 1, for the default namespace and for named namespaces (`systemd-journald <namespace>`), with two conditions:
- `/run` must be a tmpfs, as on a real system. Otherwise journald refuses to delete its runtime journal from a disk file system ("we can't allow that") and keeps writing there.
- The default namespace starts in `/run/log/journal` and moves to `/var/log/journal` only when asked to flush; the harness sends SIGUSR1, which `systemd-journal-flush.service` would do on a real system. Named namespaces write to `/var` directly.

Then: entries sent to the native sockets appear; 20 000 entries sent at once all arrive with `RateLimitIntervalSec=0`; SIGUSR2 rotates every instance, the default namespace, `ns1` and `rot1` to `rot3` (each gets an archived `system@….journal`, and entries sent afterwards are all read back); `systemd-tmpfiles --create --prefix /var/log/journal` gives the folders the `systemd-journal` group (mode 2755, files 640 plus ACLs). strace works without extra capabilities. Valgrind's `--track-fds=yes` reports an fd left open, but only Valgrind 3.27 (in the 261 image) turns that into a failing exit code with `--error-exitcode`; 3.15 and 3.22 exit 0.

### 6.10 Permissions (V6)
Entries were written by root and by an unprivileged user, then counted as that user.

| Opened with | Without group | With `systemd-journal` group |
|-------------|---------------|-------------------------------|
| `LOCAL_ONLY \| SYSTEM` (`open_system`) | root's: 0; own: 0 | root's: all; own: 0 |
| `LOCAL_ONLY` | root's: 0; own: all | root's: all; own: all |
| `LOCAL_ONLY \| CURRENT_USER` | root's: 0; own: all | root's: 0; own: all |

The user's own entries are in `user-<uid>.journal`. 4.7 states the consequence.

### 6.11 The journal fd (V7, V16, V18)
- `sd_journal_get_fd` returns an inotify fd with `O_NONBLOCK` and `FD_CLOEXEC` set; `sd_journal_get_events` returns `POLLIN`.
- `sd_journal_get_timeout` returns `UINT64_MAX` (no deadline) for files on a local file system. Per the source (v245 and v255), it returns a finite deadline only when a journal file is on a network file system, which an unprivileged container cannot mount; that path cannot be exercised in the test containers.
- The fd keeps its number and stays open while files are added, rotated (renamed to an archive name, new file created) and deleted, and is closed by `sd_journal_close`.
- A file moved into the folder after `get_fd` but before the first wait makes the fd readable, and its entries are returned after `sd_journal_process`.
- If `get_fd` is called only after a file was moved in, no event is pending, but the file's entries are returned anyway: setting up the watches rescans the folders.

### 6.12 Seeks (V9, V17)
Fixture for V17: boot A, entries A-0 to A-4 (realtime +0 to +4 s, monotonic 1 to 5 s); boot B, entries B-0 to B-4 (realtime +100 to +104 s, monotonic 1 to 5 s).
- A freshly opened handle starts at the head.
- `seek_realtime_usec`: the first entry at or after the time, continuing across boots; exact, between two entries, before the first and between the boots all behave so; after the last entry nothing is returned.
- `seek_cursor`: a malformed cursor (`garbage`, empty, all fields empty) gives `-EINVAL` and leaves the position unchanged (at the head). A well-formed cursor that no entry has (one from another journal) is accepted, and reading continues at the position in time it names.
- `seek_monotonic_usec` continues into later boots: from boot A at 3.5 s it returns A-3, A-4, then B-0 to B-4. Its edge cases differ between versions:

| `seek_monotonic_usec` to | 245 | 255 | 261 |
|--------------------------|-----|-----|-----|
| Boot A, after its last entry | nothing | **everything, from the head** | B-0 to B-4 |
| A boot ID no entry has | everything, from the head | everything, from the head | nothing |

Consequence: the design's original meaning for `SeekTo::Monotonic`, "first entry at or after this time within the given boot", is not what libsystemd does on any version, and its edge cases differ by version. By the owner's decision, `SeekTo::Monotonic` now continues into later boots, and the library resolves the seek itself so that no version difference shows (4.3a, 6.18).

### 6.13 Appends to an existing file (V10)
Entries appended by a running `systemd-journal-remote` (stdin kept open) make the reader's fd readable within the 5 s wait, and are returned after `sd_journal_process`.

### 6.14 Truncated files (V11, V15)
- Truncated before opening, to any size from 0 bytes to 8 bytes short of the full file: opening succeeds, no entries are returned, no error, no crash.
- Truncated while a reader has it mapped and is reading: the reader is killed by **SIGBUS** on 245 and 261 (3 runs out of 3 each). On 255 the reader simply finds no further entries, without an error (3 out of 3).

### 6.15 Errors after `fork()` (V13)
In a forked child, every call on the parent's handle fails with `-ECHILD`: `next`, `get_cursor`, `get_data`, `seek_head`, `process`, on every repetition. The read position cannot be read at all. The parent's handle is unaffected. Consequence: D12's rule ends the stream after the second error (both positions are "no current entry").

### 6.16 Matches in several batches (V14)
Matches added in separate groups, as several `add_filter` calls would add them, combine exactly like one group: same field OR, different fields AND, in any order. `add_filter` calls therefore combine as if they were one `Filter`.

### 6.17 Large values (V19)
Entries with a field whose `NAME=value` data is 1 KiB, 64 KiB − 1, 64 KiB, 64 KiB + 1, 100 KiB and 1 MiB, read with the default data threshold (65 536 on every version) and with threshold 0.

| File | 245 | 255, 261 |
|------|-----|----------|
| Uncompressed | whole | whole |
| LZ4 | whole | whole |
| ZSTD | (245 cannot write it) | whole |
| XZ | **cut to exactly 65 536 bytes** above the threshold, as a correct prefix; whole with threshold 0 | whole |

- Per the source: LZ4 decompression ignores the threshold on both 245 and 255, and 255's reader ignores the threshold for every algorithm (it calls `decompress_blob(..., 0)`). Only 245 with XZ honours it, and its XZ code stops at or after the threshold, never before.
- The XZ file was written by 255 without the compact format and without keyed hashes (`SYSTEMD_JOURNAL_COMPACT=0`, `SYSTEMD_JOURNAL_KEYED_HASH=0`); 245 skips files that use either.

Consequence: the `may_be_truncated()` rule (section 3, "Large values") is sound on every version: a value that was cut is exactly as long as the threshold. In practice only XZ-compressed journals read with 245 are ever cut, and on 255 and later `field_whole()` costs nothing extra, since every read is whole.

### 6.18 Monotonic seeks resolved to an entry (V20)
The sequence of 4.3a, run on the V17 fixture. Every case gave the expected result on 245, 255 and 261:

| Seek | Caller's filter | Result |
|------|-----------------|--------|
| Boot A, 3.5 s | none | A-3, A-4, B-0 to B-4 |
| Boot B, 0 s | none | B-0 to B-4 |
| Boot B, 2 s | none | B-1 to B-4 |
| Boot A, 9 s (past A's last entry) | none | B-0 to B-4 |
| Boot B, 9 s (past B's last entry) | none | nothing |
| A boot ID no entry has | none | detected as "boot has no entries" (then handled as `Tail`) |
| Boot A, 3.5 s | `MESSAGE=A-4` or `MESSAGE=B-1` | A-4, B-1 |
| Boot A, 9 s | `MESSAGE=B-1` | B-1 |
| Boot A, 9 s | `MESSAGE=A-4` or `MESSAGE=B-1` | B-1 |

The first version of step 4 skipped the first entry after the cursor unconditionally whenever the target was "just after" the boot's last entry. It lost B-1 in the "boot A, 9 s, filter `MESSAGE=B-1`" case on all three versions, which is why step 4 checks the entry with `sd_journal_test_cursor`.

### 6.19 An entry held back with a match (race in libsystemd)
With a match set, `sd_journal_next()` can return 0 for an entry that is already in the file, while journald is appending it, and keeps returning 0 until **another entry is appended to the same file**; the entry is then returned first, so the order is kept. A fresh reader with the same match sees it at once, `sd_journal_process()` does not help, and without a match it never happens. Found when `tests/rotation.rs` stalled in about one run in a hundred. Reproduced with a plain C program, no part of this crate (`systemd-issue-match-race.md` in the repository root, a draft report for systemd that holds the program): a reader with a match busy-loops on `sd_journal_next()` while a child writes 60 batches of 20 entries to a journald namespace; it stalled in 59 of 60 runs on 245 (systemd 245.4, Ubuntu 20.04), 52 of 60 on 255 (Ubuntu 24.04) and 56 of 60 on 261 (Ubuntu 26.10), and in 0 of 60 without a match on each (aarch64, Docker). The busy loop only widens the window; a normal fd-waiting reader hit it about once per hundred runs of the rotation test.

Mechanism, read in the source of v245 and v255 (v261 was only measured):
- `next_beyond_location()` returns 0 at once if `f->last_direction == direction`, `f->location_type` is `LOCATION_TAIL` and the file's `header->n_entries == f->last_n_entries`; otherwise it stores `f->last_n_entries = n_entries` **before** it searches (v245 `sd-journal.c` ~738, v255 ~801). `real_journal_next()` sets `f->location_type = LOCATION_TAIL` whenever it returns 0.
- With a match, the search goes through the data objects' entry arrays (`next_with_matches()`, `next_for_match()`). journald's `journal_file_link_entry()` (v245 `journal-file.c` ~1730, v255 ~2213) first links the entry into the file's entry array and increments `header->n_entries`, and only then, in a loop, links it into the entry array of each of its data objects. A reader that runs in between sees the new `n_entries` but finds no matching entry; it caches the new number, returns 0, and from then on the early return matches until `n_entries` changes again.
- Without a match the search walks the file's own entry array, whose slot is written before `n_entries` is incremented, so there is no window.
- `sd_journal_process()` drains the inotify queue and sets `last_process_usec`; it does not reset `last_n_entries` or `location_type`. A seek does (`sd_journal_seek_cursor` to the last returned entry, then `next()` returns that entry and then the missing one; tried in C).

Consequence: `follow()` re-seeks once after a wake-up that finds nothing, on streams that have a filter (4.3b; without a match the race does not happen, so unfiltered streams skip it). Without that, the last entry of a burst that is read while it is written can be held back for as long as the file receives nothing else (`tests/follow.rs` has a deterministic regression test: it sets the count of entries of one data object in a fixture file one too low, which is the state the race leaves, lets the stream read and find nothing, and puts the count right; the entry then arrives only with the re-seek, on 245, 255 and the newest version. The tests that read a burst while journald writes are exposed to the race only by chance). The upstream report is a draft and has not been filed.

### 6.20 A damaged header can crash 245 (found by the fuzz run)
With the 8 bytes at file offset 112 (`data_hash_table_size` in the header) set to `0xFF…FF` (or `0xFF…F0`), systemd **245** dies with SIGSEGV in the first `sd_journal_next` after a match was added (`sd_journal_add_match`): it reads a wild address. Without a match the same file reads all its entries. 255 and 261 do not crash (they return no entries with the match). Values with the top bit clear (0, 4096, `0x100000000`, `0x7FFFFFFFFFFFFFFF`) do not crash 245, and the other hash-table fields (offsets 104, 120, 128) do not either. Valgrind 3.15 on 245 reports an invalid read of size 8 inside libsystemd. The source of 245 was not read; the dependence on the top bit suggests a hash-table slot computed from `data_hash_table_size` without a check against the file, but that is a guess. The library never parses the file, so it cannot guard against this, exactly as with the SIGBUS of 6.14.

Handling: `a_data_hash_table_size_of_u64_max_does_not_crash_libsystemd` (`tests/corrupt.rs`) is the dedicated reproducer. The owner approved one `KNOWN_LIBSYSTEMD_CRASHES` entry for it, for systemd 245 and signal 11 only (also in the approved list of `tests/standards.rs`), so on 255 and later a crash in that test still fails. The fuzz generator never touches bytes 112 to 119 (about 0.3 % of the seeds crashed 245 before that). With this exclusion 20 000 cases on 245 gave no crash, panic or timeout. The crate documentation says so (the "Limits of libsystemd" section of the crate docs, and the `Journal` docs).

## 7. Testing
- Development host is macOS; the crate is Linux-only (`#[cfg(target_os = "linux")]`). Tests run in Linux containers and in Linux CI, on systemd 245, 255 and the newest Ubuntu release (PLAN.md section 3).
- Fixture journal files are generated with `systemd-journal-remote` from export-format input, inside each test container (4.8; see the `_make-journal` recipe and `verification/common.h`).
- Rotation test: follow a live journal, force rotation by sending SIGUSR2 to journald (`journalctl --rotate` needs systemd as PID 1, which the test containers don't run), check no entries are lost.
