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
| D3 | Runtime | Tokio only, **>= 1.47** (for `tokio::task::coop::poll_proceed`, see D17). |
| D4 | Backup format | Native journal files only (`*.journal`, `*.journal~`). Export format and externally compressed archives are out of scope. |
| D5 | Live vs. backup | Two separate use cases sharing all code. The only difference is the constructor (`open_system` vs. `open_directory`). No merging of sources into one stream. |
| D6 | Filters | Exact `FIELD=value` matches only. No exclusion, regex, prefix or range matching. |
| D7 | Unit filter | Exact `_SYSTEMD_UNIT=<unit>` match. Not `journalctl -u` semantics (systemd's own messages about the unit, user units and globs are not included). |
| D8 | Priority filter | "At most N" is expanded into `PRIORITY=0` OR … OR `PRIORITY=N`, as `journalctl -p` does. |
| D9 | Stream shape | Projection stream: the user passes a closure that gets a borrowed entry and returns an owned value of the user's type. |
| D10 | Follow end | `follow()` never ends on its own, on any source. `entries()` ends at the current end of the data. |
| D11 | Caught-up signal | Not provided. |
| D12 | Errors | Every error libsystemd reports is returned as an `Err` item, and the stream then continues with the next entry. The user decides whether to stop. See 6.4 for what libsystemd does and does not report. |
| D13 | Namespaces | Supported through `sd_journal_open_namespace` (v245). |
| D14 | FFI bindings | Custom hand-written `extern "C"` bindings for only the functions used. No third-party bindings crate. |
| D15 | Data threshold | Not exposed. libsystemd's default (64 KiB for compressed fields) applies. |
| D16 | Permissions | Not handled in code. Getting access to the journal (root, or membership in `systemd-journal`/`adm`) is the responsibility of the application and its developer or user. Documented prominently (see 4.7). |
| D17 | Cooperative scheduling | Streams take part in Tokio's per-task budget through `tokio::task::coop::poll_proceed`, so long backlogs don't starve other tasks (see 4.5). |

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
    pub fn field(self, name: impl Into<String>, value: impl Into<Vec<u8>>) -> Self;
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

pub struct EntryRef<'j> { /* borrows the Journal */ }

impl EntryRef<'_> {
    pub fn realtime_usec(&self) -> Result<u64>;
    pub fn monotonic_usec(&self) -> Result<(u64, BootId)>;
    /// libsystemd allocates this string itself.
    pub fn cursor(&self) -> Result<String>;
    /// First value of the field. Takes &mut self: only one field borrow can exist at a time.
    pub fn field(&mut self, name: &str) -> Result<Option<FieldRef<'_>>>;
    /// Every field, including repeated ones: (name, value).
    pub fn for_each_field(&mut self, f: impl FnMut(&[u8], &[u8])) -> Result<()>;
}

pub struct FieldRef<'e> { /* &'e [u8] */ }
impl FieldRef<'_> {
    /// Raw value bytes (without the "NAME=" prefix). Not guaranteed UTF-8.
    pub fn value(&self) -> &[u8];
}
```

### Filter semantics

`Filter` maps directly onto sd-journal matching: matches on the same field are ORed, matches on different fields are ANDed. Example: `.unit(a).unit(b).priority_at_most(Warning)` means `(unit = a OR unit = b) AND priority <= 4`. No `sd_journal_add_disjunction`/`add_conjunction` is needed for anything this API can express.

`add_filter` and `seek` can be called in either order (verified, 6.2).

### Example

```rust
use async_journal::{Journal, Filter, Namespace, Priority, SeekTo};
use futures::StreamExt;

struct Line {
    realtime_usec: u64,
    priority: Option<u8>,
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
            .field("PRIORITY")?
            .and_then(|f| std::str::from_utf8(f.value()).ok()?.parse().ok());
        let message = entry
            .field("MESSAGE")?
            .map(|f| String::from_utf8_lossy(f.value()).into_owned()) // explicit copy
            .unwrap_or_default();
        Ok(Line { realtime_usec, priority, message })
    });

    while let Some(line) = lines.next().await {
        let line = line?;
        println!("{} [{:?}] {}", line.realtime_usec, line.priority, line.message);
    }
    Ok(())
}
```

## 4. Behaviour

### 4.1 Copying
- The library makes no copies of journal data. All copies happen in the user's closure.
- Unavoidable copies made by libsystemd itself: compressed fields (XZ/LZ4/ZSTD) are decompressed into libsystemd's internal buffer, and `cursor()` strings are allocated by libsystemd.
- Data returned by `sd_journal_get_data` is valid only until the next `get_data`/`enumerate_data` call or until the read position moves. The API enforces this at compile time: `field()` takes `&mut self` and the borrow cannot escape the closure.

### 4.2 Stream ownership and threads
- `entries()` and `follow()` consume the `Journal`, so streams are `'static` and can be passed to `tokio::spawn` (requires `F: Send`).
- `Journal` is `Send` but not `Sync`: libsystemd allows a handle to be used from any thread, one thread at a time.
- A handle must not be used in a child process after `fork()`; libsystemd returns `-ECHILD`. This surfaces as an `Err`.

### 4.3 Following (`follow()`)
1. `sd_journal_get_fd()` is called once inside the constructor, right after opening, so no file-change events are missed between opening and the first wait.
2. The fd is registered with `tokio::io::unix::AsyncFd` lazily on the first poll of a `Follow` stream (constructors are synchronous and may run outside a Tokio runtime).
3. Loop: `sd_journal_next()`. On `> 0`, run the closure and yield its result. On `0` (end of data), wait for the fd to become ready (event mask from `sd_journal_get_events()`) or for the deadline from `sd_journal_get_timeout()` to pass, then call `sd_journal_process()` and go back to `sd_journal_next()`. `SD_JOURNAL_INVALIDATE` (files added or removed, e.g. rotation) needs no special handling beyond continuing the loop.
4. On a directory journal, `follow()` waits on the directory watch when the data runs out. It ends only when the stream is dropped (or wrapped in `tokio::time::timeout`).

### 4.4 Cancellation
- `next()` is cancel-safe. Advancing the read position and running the closure both happen inside one poll, so dropping a pending `next()` future never loses an entry.

### 4.5 Cooperative scheduling
`.await` only hands control back to the executor when the awaited future returns `Pending`. While entries are available, `poll_next` returns `Ready` every time, so a loop like `while let Some(x) = stream.next().await` over a large backlog never yields: other tasks on the same worker thread wait until the backlog is drained.

Tokio's own I/O types solve this with a per-task budget. The stream will take part in it: each `poll_next` calls `tokio::task::coop::poll_proceed(cx)` and marks progress when it yields an entry. When the task's budget is used up, the stream returns `Pending` and is woken immediately, exactly like Tokio's sockets and channels. No tuning is needed. If `poll_proceed` itself returns `Pending`, nothing has been read, so this stays cancel-safe (4.4). It requires **tokio >= 1.47** (where `poll_proceed` became public), feature `rt`.

### 4.6 Errors
- Every negative return code from libsystemd becomes an `Error` carrying the errno and the name of the failed call.
- Errors from the user's closure (including failed field reads) are passed through as the stream item.
- After an error the stream continues with the next entry. The user stops by breaking out of the loop.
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
- Development host is macOS; the crate is Linux-only (`#[cfg(target_os = "linux")]`). Tests run in a Linux container and in Linux CI, on systemd 245 and a current version.
- Fixture journal files are generated with `systemd-journal-remote` from export-format input (see `verification/make-journal.sh`).
- Rotation test: follow a live journal, force rotation with `journalctl --rotate`, check no entries are lost.
