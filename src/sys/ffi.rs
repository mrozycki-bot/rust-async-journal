//! The libsystemd declarations: the `extern "C"` block, the `sd_id128_t` union and the
//! constants. Private to `src/sys/`; the safe wrappers are in `mod.rs`.

use std::ffi::{c_char, c_int, c_void};

/// libsystemd's `sd_journal`, which is opaque: only pointers to it exist.
#[repr(C)]
pub struct SdJournal {
    _private: [u8; 0],
}

/// libsystemd's `sd_id128_t`: `union { uint8_t bytes[16]; uint64_t qwords[2]; }`, 16 bytes,
/// 8-byte aligned, passed by value to `sd_journal_seek_monotonic_usec`. A `[u8; 16]` would
/// be 1-byte aligned and passed differently on some architectures, so the union is
/// declared with both members, as in the C header.
#[repr(C)]
#[derive(Clone, Copy)]
pub union SdId128 {
    pub(super) bytes: [u8; 16],
    pub(super) qwords: [u64; 2],
}

// Open flags (`sd-journal.h`).
pub const SD_JOURNAL_LOCAL_ONLY: c_int = 1 << 0;
#[cfg(test)]
pub const SD_JOURNAL_RUNTIME_ONLY: c_int = 1 << 1;
pub const SD_JOURNAL_SYSTEM: c_int = 1 << 2;
#[cfg(test)]
pub const SD_JOURNAL_CURRENT_USER: c_int = 1 << 3;
#[cfg(test)]
pub const SD_JOURNAL_OS_ROOT: c_int = 1 << 4;
pub const SD_JOURNAL_ALL_NAMESPACES: c_int = 1 << 5;
pub const SD_JOURNAL_INCLUDE_DEFAULT_NAMESPACE: c_int = 1 << 6;

// Return values of `sd_journal_process` (`sd-journal.h`).
pub const SD_JOURNAL_NOP: c_int = 0;
pub const SD_JOURNAL_APPEND: c_int = 1;
pub const SD_JOURNAL_INVALIDATE: c_int = 2;

// The functions the crate uses, and no others (PLAN.md section 2.1). All of them are in
// libsystemd 245. Functions that return `int` return a negative errno on failure.
#[link(name = "systemd")]
extern "C" {
    pub fn sd_journal_open_namespace(
        ret: *mut *mut SdJournal,
        namespace: *const c_char,
        flags: c_int,
    ) -> c_int;
    pub fn sd_journal_open_directory(
        ret: *mut *mut SdJournal,
        path: *const c_char,
        flags: c_int,
    ) -> c_int;
    pub fn sd_journal_close(j: *mut SdJournal);

    pub fn sd_journal_add_match(j: *mut SdJournal, data: *const c_void, size: usize) -> c_int;
    pub fn sd_journal_flush_matches(j: *mut SdJournal);

    pub fn sd_journal_seek_head(j: *mut SdJournal) -> c_int;
    pub fn sd_journal_seek_tail(j: *mut SdJournal) -> c_int;
    pub fn sd_journal_seek_realtime_usec(j: *mut SdJournal, usec: u64) -> c_int;
    pub fn sd_journal_seek_monotonic_usec(j: *mut SdJournal, boot_id: SdId128, usec: u64) -> c_int;
    pub fn sd_journal_seek_cursor(j: *mut SdJournal, cursor: *const c_char) -> c_int;
    pub fn sd_journal_test_cursor(j: *mut SdJournal, cursor: *const c_char) -> c_int;

    pub fn sd_journal_next(j: *mut SdJournal) -> c_int;
    pub fn sd_journal_previous(j: *mut SdJournal) -> c_int;

    pub fn sd_journal_get_realtime_usec(j: *mut SdJournal, ret: *mut u64) -> c_int;
    pub fn sd_journal_get_monotonic_usec(
        j: *mut SdJournal,
        ret: *mut u64,
        ret_boot_id: *mut SdId128,
    ) -> c_int;
    pub fn sd_journal_get_cursor(j: *mut SdJournal, cursor: *mut *mut c_char) -> c_int;

    pub fn sd_journal_get_data(
        j: *mut SdJournal,
        field: *const c_char,
        data: *mut *const c_void,
        length: *mut usize,
    ) -> c_int;
    pub fn sd_journal_set_data_threshold(j: *mut SdJournal, sz: usize) -> c_int;
    pub fn sd_journal_get_data_threshold(j: *mut SdJournal, sz: *mut usize) -> c_int;
    pub fn sd_journal_restart_data(j: *mut SdJournal);
    pub fn sd_journal_enumerate_data(
        j: *mut SdJournal,
        data: *mut *const c_void,
        length: *mut usize,
    ) -> c_int;

    pub fn sd_journal_get_fd(j: *mut SdJournal) -> c_int;
    pub fn sd_journal_get_events(j: *mut SdJournal) -> c_int;
    pub fn sd_journal_get_timeout(j: *mut SdJournal, timeout_usec: *mut u64) -> c_int;
    pub fn sd_journal_process(j: *mut SdJournal) -> c_int;

    pub fn sd_id128_get_boot(ret: *mut SdId128) -> c_int;
}
