//! The bindings module: the only place in the library with `unsafe` code
//! (CONTRIBUTING.md section 4).
//!
//! It holds the libsystemd declarations (`ffi`), the two libc calls the bindings need
//! (`free`, for strings libsystemd allocates, and `clock_gettime`, to read the clock that
//! `sd_journal_get_timeout` refers to) and the journal watch used by `follow()`
//! (`BorrowedFd::borrow_raw` and tokio's `AsyncFd::register_with_interest`). It exposes
//! only safe items: `RawJournal`, `JournalWatch`, `SdId128` and a few functions.

// This module is the one place where `unsafe_code`, denied for every target in
// Cargo.toml's [lints], is allowed: it declares and calls libsystemd, and nothing outside
// it may contain `unsafe` (tests/standards.rs checks this).
#![allow(unsafe_code)]

mod ffi;
mod watch;

#[cfg(test)]
// Tests use plain arithmetic; clippy has no test exemption for this lint, so the library
// denies it in src/lib.rs and the test modules allow it (CONTRIBUTING.md section 3).
#[allow(clippy::arithmetic_side_effects)]
mod tests;

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::fmt;
use std::os::fd::{BorrowedFd, RawFd};
use std::ptr::{self, NonNull};

use crate::error::{Error, Result};

pub use ffi::SdId128;
pub use watch::JournalWatch;

/// `sd_journal_open_*` flags, as in `<systemd/sd-journal.h>`.
///
/// `RUNTIME_ONLY`, `CURRENT_USER` and `OS_ROOT` are declared for the tests of the bindings
/// only (the library opens journals with the other four), so they exist only in test builds.
pub const LOCAL_ONLY: c_int = ffi::SD_JOURNAL_LOCAL_ONLY;
#[cfg(test)]
pub const RUNTIME_ONLY: c_int = ffi::SD_JOURNAL_RUNTIME_ONLY;
pub const SYSTEM: c_int = ffi::SD_JOURNAL_SYSTEM;
#[cfg(test)]
pub const CURRENT_USER: c_int = ffi::SD_JOURNAL_CURRENT_USER;
#[cfg(test)]
pub const OS_ROOT: c_int = ffi::SD_JOURNAL_OS_ROOT;
pub const ALL_NAMESPACES: c_int = ffi::SD_JOURNAL_ALL_NAMESPACES;
pub const INCLUDE_DEFAULT_NAMESPACE: c_int = ffi::SD_JOURNAL_INCLUDE_DEFAULT_NAMESPACE;

impl SdId128 {
    /// An ID from its 16 bytes.
    pub fn from_bytes(bytes: [u8; 16]) -> Self {
        SdId128 { bytes }
    }

    /// The 16 bytes of the ID.
    pub fn to_bytes(self) -> [u8; 16] {
        // SAFETY: both members of the union are plain integers, and every bit pattern is a
        // valid `[u8; 16]`.
        unsafe { self.bytes }
    }
}

impl fmt::Debug for SdId128 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.to_bytes() {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl PartialEq for SdId128 {
    fn eq(&self, other: &Self) -> bool {
        self.to_bytes() == other.to_bytes()
    }
}

impl Eq for SdId128 {}

/// What `sd_journal_process` found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Process {
    /// `SD_JOURNAL_NOP`: nothing changed.
    Nop,
    /// `SD_JOURNAL_APPEND`: new entries were appended.
    Append,
    /// `SD_JOURNAL_INVALIDATE`: files were added, removed or rotated.
    Invalidate,
    /// A value this crate does not know.
    Other(c_int),
}

/// The ID of the current boot (`sd_id128_get_boot`).
pub fn boot_id() -> Result<SdId128> {
    let mut id = SdId128::from_bytes([0; 16]);
    // SAFETY: `id` is a valid, writable `sd_id128_t`.
    let ret = unsafe { ffi::sd_id128_get_boot(&mut id) };
    Error::check("sd_id128_get_boot", ret)?;
    Ok(id)
}

/// The current time of `CLOCK_MONOTONIC` in microseconds: the clock that the deadline from
/// `sd_journal_get_timeout` refers to.
pub fn monotonic_now_usec() -> Result<u64> {
    const CALL: &str = "clock_gettime";
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `now` is a valid, writable `timespec`.
    let ret = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    if ret != 0 {
        let errno = std::io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or(libc::EIO);
        return Err(Error::sys(CALL, errno));
    }
    let overflow = || Error::sys(CALL, libc::EOVERFLOW);
    let secs = u64::try_from(now.tv_sec).map_err(|_| overflow())?;
    let nanos = u64::try_from(now.tv_nsec).map_err(|_| overflow())?;
    secs.checked_mul(1_000_000)
        .and_then(|usec| usec.checked_add(nanos / 1000))
        .ok_or_else(overflow)
}

/// The deadline that `sd_journal_get_timeout` wrote: `UINT64_MAX` means "no deadline".
pub fn timeout_from_raw(usec: u64) -> Option<u64> {
    if usec == u64::MAX {
        None
    } else {
        Some(usec)
    }
}

/// What `RawJournal::process` reports.
fn process_result(ret: c_int) -> Process {
    match ret {
        ffi::SD_JOURNAL_NOP => Process::Nop,
        ffi::SD_JOURNAL_APPEND => Process::Append,
        ffi::SD_JOURNAL_INVALIDATE => Process::Invalidate,
        other => Process::Other(other),
    }
}

/// Builds a slice from a pointer and a length that libsystemd returned.
///
/// A null pointer with length 0 is an empty slice; a null pointer with a length, or a
/// length that no slice can have, is `EBADMSG`: never a panic or undefined behaviour.
///
/// # Safety
///
/// If `ptr` is not null, it must be valid for reads of `len` bytes for the whole of `'a`,
/// and the memory must not be changed during `'a`.
unsafe fn slice_from_libsystemd<'a>(
    call: &'static str,
    ptr: *const c_void,
    len: usize,
) -> Result<&'a [u8]> {
    if ptr.is_null() {
        return if len == 0 {
            Ok(&[])
        } else {
            Err(Error::sys(call, libc::EBADMSG))
        };
    }
    if len > isize::MAX as usize {
        return Err(Error::sys(call, libc::EBADMSG));
    }
    // SAFETY: `ptr` is not null, `len` is at most `isize::MAX`, and the caller promises
    // that the memory is valid and unchanged for `'a`.
    Ok(unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len) })
}

/// An open journal: a safe wrapper over libsystemd's `sd_journal *`.
///
/// It closes the handle when dropped, and has one method per libsystemd call the crate
/// uses. Every method takes `&mut self`, even where libsystemd only reads, so the borrow
/// checker keeps data borrowed from libsystemd (`get_data`, `enumerate_data`) from being
/// used after a call that invalidates it. The exceptions are the three that return owned
/// values and are not on libsystemd's list of calls that invalidate that data
/// (`realtime_usec`, `monotonic_usec` and `cursor`): they take `&self`, so the entry that a
/// stream lends to the user's closure can read them through a shared reference, as
/// DESIGN.md section 3 says. `RawJournal` is not `Sync`, so a shared reference never
/// reaches a second thread.
pub struct RawJournal {
    handle: NonNull<ffi::SdJournal>,
}

// SAFETY: libsystemd allows a journal handle to be used from any thread, as long as only
// one thread uses it at a time. `RawJournal` has no `Sync` impl (it holds a `NonNull`), so a
// `&RawJournal`, which is all that the three read-only methods take, cannot reach a second
// thread; every other method takes `&mut self`. One thread at a time is what Rust enforces.
unsafe impl Send for RawJournal {}

impl fmt::Debug for RawJournal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawJournal").finish_non_exhaustive()
    }
}

impl Drop for RawJournal {
    fn drop(&mut self) {
        // SAFETY: `handle` came from a successful `sd_journal_open_*`, and is closed only
        // here, once: `RawJournal` is not `Clone`.
        unsafe { ffi::sd_journal_close(self.handle.as_ptr()) }
    }
}

impl RawJournal {
    fn from_open(call: &'static str, ret: c_int, handle: *mut ffi::SdJournal) -> Result<Self> {
        Error::check(call, ret)?;
        match NonNull::new(handle) {
            Some(handle) => Ok(RawJournal { handle }),
            // libsystemd reported success but gave no handle. It never does; refuse
            // instead of assuming.
            None => Err(Error::sys(call, libc::EBADMSG)),
        }
    }

    fn ptr(&self) -> *mut ffi::SdJournal {
        self.handle.as_ptr()
    }

    /// `sd_journal_open_namespace`. `None` is the default namespace (a null pointer).
    pub fn open_namespace(namespace: Option<&CStr>, flags: c_int) -> Result<Self> {
        let mut handle: *mut ffi::SdJournal = ptr::null_mut();
        let name: *const c_char = namespace.map_or(ptr::null(), CStr::as_ptr);
        // SAFETY: `handle` is a valid out-pointer, and `name` is null or points to a
        // NUL-terminated string that lives for the whole call.
        let ret = unsafe { ffi::sd_journal_open_namespace(&mut handle, name, flags) };
        Self::from_open("sd_journal_open_namespace", ret, handle)
    }

    /// `sd_journal_open_directory`.
    pub fn open_directory(path: &CStr, flags: c_int) -> Result<Self> {
        let mut handle: *mut ffi::SdJournal = ptr::null_mut();
        // SAFETY: `handle` is a valid out-pointer, and `path` is a NUL-terminated string
        // that lives for the whole call.
        let ret = unsafe { ffi::sd_journal_open_directory(&mut handle, path.as_ptr(), flags) };
        Self::from_open("sd_journal_open_directory", ret, handle)
    }

    /// `sd_journal_add_match`, with `data` of the form `NAME=value`.
    ///
    /// An empty `data` is rejected: libsystemd would read it as a C string and call
    /// `strlen` on a pointer that need not point to anything.
    pub fn add_match(&mut self, data: &[u8]) -> Result<()> {
        if data.is_empty() {
            return Err(Error::invalid_argument("match", "is empty"));
        }
        // SAFETY: `handle` is open, and `data` is valid for `data.len()` bytes, which is
        // not 0, so libsystemd does not treat it as a C string.
        let ret = unsafe {
            ffi::sd_journal_add_match(self.ptr(), data.as_ptr().cast::<c_void>(), data.len())
        };
        Error::check("sd_journal_add_match", ret).map(drop)
    }

    /// `sd_journal_flush_matches`.
    pub fn flush_matches(&mut self) {
        // SAFETY: `handle` is open.
        unsafe { ffi::sd_journal_flush_matches(self.ptr()) }
    }

    /// `sd_journal_seek_head`.
    pub fn seek_head(&mut self) -> Result<()> {
        // SAFETY: `handle` is open.
        let ret = unsafe { ffi::sd_journal_seek_head(self.ptr()) };
        Error::check("sd_journal_seek_head", ret).map(drop)
    }

    /// `sd_journal_seek_tail`.
    pub fn seek_tail(&mut self) -> Result<()> {
        // SAFETY: `handle` is open.
        let ret = unsafe { ffi::sd_journal_seek_tail(self.ptr()) };
        Error::check("sd_journal_seek_tail", ret).map(drop)
    }

    /// `sd_journal_seek_realtime_usec`.
    pub fn seek_realtime_usec(&mut self, usec: u64) -> Result<()> {
        // SAFETY: `handle` is open.
        let ret = unsafe { ffi::sd_journal_seek_realtime_usec(self.ptr(), usec) };
        Error::check("sd_journal_seek_realtime_usec", ret).map(drop)
    }

    /// `sd_journal_seek_monotonic_usec`.
    pub fn seek_monotonic_usec(&mut self, boot_id: SdId128, usec: u64) -> Result<()> {
        // SAFETY: `handle` is open, and the ID is passed by value as the C union.
        let ret = unsafe { ffi::sd_journal_seek_monotonic_usec(self.ptr(), boot_id, usec) };
        Error::check("sd_journal_seek_monotonic_usec", ret).map(drop)
    }

    /// `sd_journal_seek_cursor`.
    pub fn seek_cursor(&mut self, cursor: &CStr) -> Result<()> {
        // SAFETY: `handle` is open, and `cursor` is NUL-terminated and outlives the call.
        let ret = unsafe { ffi::sd_journal_seek_cursor(self.ptr(), cursor.as_ptr()) };
        Error::check("sd_journal_seek_cursor", ret).map(drop)
    }

    /// `sd_journal_test_cursor`: does the current entry have this cursor?
    pub fn test_cursor(&mut self, cursor: &CStr) -> Result<bool> {
        // SAFETY: `handle` is open, and `cursor` is NUL-terminated and outlives the call.
        let ret = unsafe { ffi::sd_journal_test_cursor(self.ptr(), cursor.as_ptr()) };
        Error::check("sd_journal_test_cursor", ret).map(|found| found > 0)
    }

    /// `sd_journal_next`: `true` if it moved to an entry, `false` at the end.
    pub fn next(&mut self) -> Result<bool> {
        // SAFETY: `handle` is open.
        let ret = unsafe { ffi::sd_journal_next(self.ptr()) };
        Error::check("sd_journal_next", ret).map(|moved| moved > 0)
    }

    /// `sd_journal_previous`: `true` if it moved to an entry, `false` at the start.
    pub fn previous(&mut self) -> Result<bool> {
        // SAFETY: `handle` is open.
        let ret = unsafe { ffi::sd_journal_previous(self.ptr()) };
        Error::check("sd_journal_previous", ret).map(|moved| moved > 0)
    }

    /// `sd_journal_get_realtime_usec` of the current entry.
    pub fn realtime_usec(&self) -> Result<u64> {
        let mut usec = 0_u64;
        // SAFETY: `handle` is open, and `usec` is a valid, writable `u64`.
        let ret = unsafe { ffi::sd_journal_get_realtime_usec(self.ptr(), &mut usec) };
        Error::check("sd_journal_get_realtime_usec", ret)?;
        Ok(usec)
    }

    /// `sd_journal_get_monotonic_usec` of the current entry: the time and the boot ID.
    pub fn monotonic_usec(&self) -> Result<(u64, SdId128)> {
        let mut usec = 0_u64;
        let mut boot = SdId128::from_bytes([0; 16]);
        // SAFETY: `handle` is open, and `usec` and `boot` are valid, writable values.
        let ret = unsafe { ffi::sd_journal_get_monotonic_usec(self.ptr(), &mut usec, &mut boot) };
        Error::check("sd_journal_get_monotonic_usec", ret)?;
        Ok((usec, boot))
    }

    /// `sd_journal_get_cursor` of the current entry. The string libsystemd allocates is
    /// copied, then freed.
    pub fn cursor(&self) -> Result<CString> {
        const CALL: &str = "sd_journal_get_cursor";
        let mut raw: *mut c_char = ptr::null_mut();
        // SAFETY: `handle` is open, and `raw` is a valid out-pointer.
        let ret = unsafe { ffi::sd_journal_get_cursor(self.ptr(), &mut raw) };
        Error::check(CALL, ret)?;
        if raw.is_null() {
            return Err(Error::sys(CALL, libc::EBADMSG));
        }
        // SAFETY: on success libsystemd gives a NUL-terminated string allocated with
        // `malloc`, and `raw` is not null.
        let copy = unsafe { CStr::from_ptr(raw) }.to_owned();
        // SAFETY: `raw` was allocated by libsystemd with `malloc`, is not used after this,
        // and is freed exactly once. This runs on every path that got a string.
        unsafe { libc::free(raw.cast::<c_void>()) };
        Ok(copy)
    }

    /// `sd_journal_get_data`: the `NAME=value` data of `field` in the current entry.
    ///
    /// The slice is valid until the next call on this journal, which the borrow of `self`
    /// enforces. A field the entry does not have is `Err` with `ENOENT`.
    pub fn get_data(&mut self, field: &CStr) -> Result<&[u8]> {
        const CALL: &str = "sd_journal_get_data";
        let mut data: *const c_void = ptr::null();
        let mut len = 0_usize;
        // SAFETY: `handle` is open, `field` is NUL-terminated, and `data` and `len` are
        // valid out-pointers.
        let ret =
            unsafe { ffi::sd_journal_get_data(self.ptr(), field.as_ptr(), &mut data, &mut len) };
        Error::check(CALL, ret)?;
        // SAFETY: on success libsystemd gives `len` readable bytes at `data`, valid until
        // the next call that uses this handle. The returned slice borrows `self`
        // mutably, so no such call can happen while it lives.
        unsafe { slice_from_libsystemd(CALL, data, len) }
    }

    /// Like `get_data`, but reads the value whole: sets the data threshold to 0, reads, and
    /// sets it to `restore` again before returning (DESIGN.md "Large values").
    ///
    /// If setting either threshold fails, that error is returned; when it is the second
    /// one, the threshold stays 0 (a later `get_data` then reads whole, which only makes a
    /// "may be cut short" flag more cautious than it needs to be).
    pub fn get_data_whole(&mut self, field: &CStr, restore: usize) -> Result<&[u8]> {
        const CALL: &str = "sd_journal_get_data";
        const SET: &str = "sd_journal_set_data_threshold";
        // SAFETY: `handle` is open.
        let ret = unsafe { ffi::sd_journal_set_data_threshold(self.ptr(), 0) };
        Error::check(SET, ret)?;
        let mut data: *const c_void = ptr::null();
        let mut len = 0_usize;
        // SAFETY: `handle` is open, `field` is NUL-terminated, and `data` and `len` are
        // valid out-pointers.
        let read =
            unsafe { ffi::sd_journal_get_data(self.ptr(), field.as_ptr(), &mut data, &mut len) };
        // SAFETY: `handle` is open.
        let ret = unsafe { ffi::sd_journal_set_data_threshold(self.ptr(), restore) };
        Error::check(SET, ret)?;
        Error::check(CALL, read)?;
        // SAFETY: on success libsystemd gives `len` readable bytes at `data`, valid until
        // the next call that reads data or moves the read position (the documentation
        // lists `sd_journal_get_data`, `sd_journal_enumerate_data`, `sd_journal_restart_data`,
        // `sd_journal_next` and `sd_journal_previous`). `sd_journal_set_data_threshold`,
        // the one call made since `get_data`, is not among them, and the source confirms
        // it: in systemd v245, v255, v259 and main, its whole body is the argument checks
        // and `j->data_threshold = sz`, so it touches neither the mmap cache nor the
        // decompression buffer that `data` points into. The returned slice borrows `self`
        // mutably, so no call that could invalidate `data` can happen while it lives.
        //
        // This rests on libsystemd's implementation, not on a guarantee in its documentation,
        // so it must be re-verified against every new systemd version (read that version's
        // `sd_journal_set_data_threshold`; DESIGN.md, "Large values") before the crate
        // claims to support it.
        unsafe { slice_from_libsystemd(CALL, data, len) }
    }

    /// `sd_journal_set_data_threshold`. The library sets the threshold only through
    /// `get_data_whole`; this is for the tests of the bindings.
    #[cfg(test)]
    pub fn set_data_threshold(&mut self, threshold: usize) -> Result<()> {
        // SAFETY: `handle` is open.
        let ret = unsafe { ffi::sd_journal_set_data_threshold(self.ptr(), threshold) };
        Error::check("sd_journal_set_data_threshold", ret).map(drop)
    }

    /// `sd_journal_get_data_threshold`.
    pub fn data_threshold(&mut self) -> Result<usize> {
        let mut threshold = 0_usize;
        // SAFETY: `handle` is open, and `threshold` is a valid, writable `usize`.
        let ret = unsafe { ffi::sd_journal_get_data_threshold(self.ptr(), &mut threshold) };
        Error::check("sd_journal_get_data_threshold", ret)?;
        Ok(threshold)
    }

    /// `sd_journal_restart_data`: start `enumerate_data` over.
    pub fn restart_data(&mut self) {
        // SAFETY: `handle` is open.
        unsafe { ffi::sd_journal_restart_data(self.ptr()) }
    }

    /// `sd_journal_enumerate_data`: the next `NAME=value` data of the current entry, or
    /// `None` after the last. The slice is valid until the next call on this journal.
    pub fn enumerate_data(&mut self) -> Result<Option<&[u8]>> {
        const CALL: &str = "sd_journal_enumerate_data";
        let mut data: *const c_void = ptr::null();
        let mut len = 0_usize;
        // SAFETY: `handle` is open, and `data` and `len` are valid out-pointers.
        let ret = unsafe { ffi::sd_journal_enumerate_data(self.ptr(), &mut data, &mut len) };
        if Error::check(CALL, ret)? == 0 {
            return Ok(None);
        }
        // SAFETY: as in `get_data`: `len` readable bytes at `data` until the next call on
        // this handle, which the mutable borrow of `self` rules out.
        unsafe { slice_from_libsystemd(CALL, data, len) }.map(Some)
    }

    /// `sd_journal_get_fd`: libsystemd's inotify fd, lent for as long as `self` is borrowed.
    ///
    /// The fd belongs to libsystemd and stays open, with the same number, until
    /// `sd_journal_close` (DESIGN.md 6.11).
    pub fn fd(&mut self) -> Result<BorrowedFd<'_>> {
        // SAFETY: `handle` is open.
        let ret = unsafe { ffi::sd_journal_get_fd(self.ptr()) };
        let fd: RawFd = Error::check("sd_journal_get_fd", ret)?;
        // SAFETY: `fd` is not negative, and libsystemd keeps it open until
        // `sd_journal_close`, which runs only in `Drop`. The returned borrow cannot outlive
        // the borrow of `self`, so the fd is open for as long as the borrow lives.
        Ok(unsafe { BorrowedFd::borrow_raw(fd) })
    }

    /// `sd_journal_get_events`: the `poll` events to wait for on the fd.
    pub fn events(&mut self) -> Result<c_int> {
        // SAFETY: `handle` is open.
        let ret = unsafe { ffi::sd_journal_get_events(self.ptr()) };
        Error::check("sd_journal_get_events", ret)
    }

    /// `sd_journal_get_timeout`: the `CLOCK_MONOTONIC` deadline in microseconds after
    /// which `process` must be called even if the fd stays quiet, or `None` if there is no
    /// such deadline (libsystemd reports `UINT64_MAX`).
    pub fn timeout_usec(&mut self) -> Result<Option<u64>> {
        let mut usec = 0_u64;
        // SAFETY: `handle` is open, and `usec` is a valid, writable `u64`.
        let ret = unsafe { ffi::sd_journal_get_timeout(self.ptr(), &mut usec) };
        Error::check("sd_journal_get_timeout", ret)?;
        Ok(timeout_from_raw(usec))
    }

    /// `sd_journal_process`: handle changes reported through the fd.
    pub fn process(&mut self) -> Result<Process> {
        // SAFETY: `handle` is open.
        let ret = unsafe { ffi::sd_journal_process(self.ptr()) };
        Error::check("sd_journal_process", ret).map(process_result)
    }
}
