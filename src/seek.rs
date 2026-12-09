//! `SeekTo` and `BootId` (DESIGN.md section 3, 4.3a).

use std::fmt;

use crate::error::Result;
use crate::sys;

/// A boot ID: the 128-bit identifier that systemd assigns to each boot of the machine,
/// stored in the journal field `_BOOT_ID`.
///
/// ```
/// use async_journal::{BootId, SeekTo};
///
/// let boot = BootId::from_bytes([0xab; 16]);
/// assert_eq!(boot.to_string(), "abababababababababababababababab");
/// // The first entry of that boot at or after 5 seconds of its clock, and onwards.
/// let _seek = SeekTo::Monotonic { boot_id: boot, usec: 5_000_000 };
/// // The ID of the running system: `BootId::current()?`.
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct BootId([u8; 16]);

impl BootId {
    /// The ID of the current boot (`sd_id128_get_boot`).
    pub fn current() -> Result<Self> {
        Ok(BootId(sys::boot_id()?.to_bytes()))
    }

    /// A boot ID from its 16 bytes.
    #[must_use]
    pub fn from_bytes(bytes: [u8; 16]) -> Self {
        BootId(bytes)
    }

    /// The 16 bytes of the ID.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }

    /// The ID as 32 lowercase hexadecimal digits, which is how journald writes it in the
    /// field `_BOOT_ID`.
    pub(crate) fn to_hex(self) -> String {
        self.to_string()
    }

    /// The ID as the bindings module wants it.
    pub(crate) fn to_sys(self) -> sys::SdId128 {
        sys::SdId128::from_bytes(self.0)
    }
}

impl fmt::Display for BootId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

/// Shows the 32 hexadecimal digits of the ID, like [`Display`](fmt::Display).
impl fmt::Debug for BootId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl From<sys::SdId128> for BootId {
    fn from(id: sys::SdId128) -> Self {
        BootId(id.to_bytes())
    }
}

/// Where a stream starts reading, for [`Journal::seek`](crate::Journal::seek).
///
/// A freshly opened journal starts at its head. Calling `seek` twice is the same as
/// calling it once with the second value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeekTo {
    /// Start at the first entry.
    Head,
    /// Start after the last entry that exists when the stream is first polled: only
    /// entries added later are returned. "From now on" means "from the first poll", after
    /// all filters are in place.
    ///
    /// Implemented as `sd_journal_seek_tail`; on the first poll, `sd_journal_previous`, or
    /// `sd_journal_seek_head` if nothing matches yet, so that every matching entry added
    /// later is returned on every libsystemd version. With
    /// [`entries()`](crate::Journal::entries) this gives an empty stream.
    Tail,
    /// The first entry at or after this time, in microseconds since the Unix epoch.
    Realtime(u64),
    /// The first entry of the given boot at or after this `CLOCK_MONOTONIC` time
    /// (microseconds), then onwards in time, into later boots too.
    ///
    /// If the boot has no entry at or after that time, reading starts right after the
    /// boot's last entry, so the first entry may be from a later boot. If the boot has no
    /// entries at all, the stream starts empty, like [`SeekTo::Tail`]. To read only one
    /// boot, add a `_BOOT_ID` filter.
    ///
    /// The seek is resolved to an exact entry when the stream starts, because libsystemd's
    /// own monotonic seek behaves differently on each version at the edges.
    Monotonic {
        /// The boot the time belongs to.
        boot_id: BootId,
        /// The time, in microseconds.
        usec: u64,
    },
    /// The entry with this cursor (see [`EntryRef::cursor`](crate::EntryRef::cursor)). A
    /// malformed cursor is an error. If no entry has this cursor (for example one from
    /// another journal), reading starts at the position in time the cursor names.
    Cursor(String),
}

#[cfg(test)]
// Tests use plain arithmetic; clippy has no test exemption for this lint, so the library
// denies it in src/lib.rs and the test modules allow it (CONTRIBUTING.md section 3).
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;
    use crate::filter::Priority;

    #[test]
    fn priority_values_are_0_to_7() {
        let expected = [
            (Priority::Emerg, 0_u8),
            (Priority::Alert, 1),
            (Priority::Crit, 2),
            (Priority::Err, 3),
            (Priority::Warning, 4),
            (Priority::Notice, 5),
            (Priority::Info, 6),
            (Priority::Debug, 7),
        ];
        for (priority, value) in expected {
            assert_eq!(priority as u8, value);
        }
        assert!(Priority::Emerg < Priority::Debug);
    }

    #[test]
    fn boot_id_debug_shows_32_hex_digits() {
        let id = BootId::from_bytes([
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x00, 0xff, 0x10, 0x20, 0x30, 0x40,
            0x50, 0x60,
        ]);
        let text = format!("{id:?}");
        assert_eq!(text, "0123456789abcdef00ff102030405060");
        assert_eq!(text.len(), 32);
        assert!(text.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(id.to_string(), text);
        assert_eq!(id.to_hex(), text);
    }

    #[test]
    fn boot_id_round_trips_through_its_bytes_and_the_bindings() {
        let bytes: [u8; 16] = std::array::from_fn(|i| u8::try_from(i).unwrap() * 3);
        let id = BootId::from_bytes(bytes);
        assert_eq!(id.as_bytes(), &bytes);
        assert_eq!(BootId::from(id.to_sys()), id);
        assert_ne!(id, BootId::from_bytes([0; 16]));
    }

    #[test]
    fn the_current_boot_id_is_not_zero_and_does_not_change() {
        // `sd_id128_get_boot` reads /proc/sys/kernel/random/boot_id.
        let first = BootId::current().unwrap();
        assert_ne!(first, BootId::from_bytes([0; 16]));
        assert_eq!(BootId::current().unwrap(), first);
    }
}
