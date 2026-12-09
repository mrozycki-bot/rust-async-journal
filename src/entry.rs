//! `EntryRef` and `FieldRef`: reading the entry a stream is on (DESIGN.md section 3, 4.1 and
//! "Large values").

use std::fmt;

use crate::error::{Error, Result};
use crate::field_name::FieldName;
use crate::seek::BootId;
use crate::sys::RawJournal;

/// The entry a stream is positioned on, lent to the closure that
/// [`Journal::entries`](crate::Journal::entries) takes.
///
/// Nothing is copied when reading: values are borrowed straight from libsystemd's buffers,
/// which are valid only until the next read from the entry or the next move of the read
/// position. The API enforces that at compile time: [`field`](Self::field) takes `&mut self`,
/// so only one value can be borrowed at a time, and no value can leave the closure. Copy
/// what you need to keep.
pub struct EntryRef<'j> {
    raw: &'j mut RawJournal,
    /// The data threshold the journal was opened with: values whose `NAME=value` data is at
    /// least this long may have been cut short.
    threshold: usize,
}

impl fmt::Debug for EntryRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EntryRef").finish_non_exhaustive()
    }
}

/// The value of the `NAME=value` data that `sd_journal_get_data` returned for `name`.
///
/// Data that is shorter than `NAME=`, or starts with something else, is `EBADMSG`, not a
/// panic: libsystemd's data is read from files that may be damaged.
fn value_of<'d>(data: &'d [u8], name: &[u8]) -> Result<&'d [u8]> {
    data.strip_prefix(name)
        .and_then(|rest| rest.strip_prefix(b"="))
        .ok_or(Error::sys("sd_journal_get_data", libc::EBADMSG))
}

/// Splits `NAME=value` data from `sd_journal_enumerate_data` at the first `=`. Data
/// without an `=` is `EBADMSG`.
fn split_field(data: &[u8]) -> Result<(&[u8], &[u8])> {
    let bad = || Error::sys("sd_journal_enumerate_data", libc::EBADMSG);
    let equals = data.iter().position(|byte| *byte == b'=').ok_or_else(bad)?;
    let name = data.get(..equals).ok_or_else(bad)?;
    let value = data.get(equals.saturating_add(1)..).ok_or_else(bad)?;
    Ok((name, value))
}

/// What `sd_journal_get_data` returned, as an optional field: a missing field
/// (`-ENOENT`) is `None`, every other error is an error. `threshold` is the one the data
/// was read with.
fn interpret<'d>(
    read: Result<&'d [u8]>,
    name: FieldName<'_>,
    threshold: usize,
) -> Result<Option<FieldRef<'d>>> {
    match read {
        Ok(data) => {
            let value = value_of(data, name.as_bytes())?;
            Ok(Some(FieldRef::new(value, data.len(), threshold)))
        }
        Err(error) if error.errno() == Some(libc::ENOENT) => Ok(None),
        Err(error) => Err(error),
    }
}

impl<'j> EntryRef<'j> {
    pub(crate) fn new(raw: &'j mut RawJournal, threshold: usize) -> Self {
        EntryRef { raw, threshold }
    }

    /// The time the entry was received, in microseconds since the Unix epoch
    /// (`sd_journal_get_realtime_usec`).
    pub fn realtime_usec(&self) -> Result<u64> {
        self.raw.realtime_usec()
    }

    /// The time the entry was received on the `CLOCK_MONOTONIC` clock of its boot, in
    /// microseconds, and the ID of that boot (`sd_journal_get_monotonic_usec`).
    pub fn monotonic_usec(&self) -> Result<(u64, BootId)> {
        let (usec, boot) = self.raw.monotonic_usec()?;
        Ok((usec, BootId::from(boot)))
    }

    /// The cursor of the entry: an opaque string that names it, to use with
    /// [`SeekTo::Cursor`](crate::SeekTo::Cursor). libsystemd allocates the string itself.
    pub fn cursor(&self) -> Result<String> {
        self.raw
            .cursor()?
            .into_string()
            .map_err(|_| Error::sys("sd_journal_get_cursor", libc::EBADMSG))
    }

    /// The first value of the field, or `None` if the entry has no such field.
    ///
    /// Takes `&mut self`: only one field borrow can exist at a time. On some systemd
    /// versions a compressed value longer than libsystemd's data threshold (64 KiB) comes
    /// back cut short, without an error (in practice systemd 245 reading XZ);
    /// [`FieldRef::may_be_truncated`] says whether that is possible, and
    /// [`field_whole`](Self::field_whole) reads the value whole.
    pub fn field(&mut self, name: FieldName<'_>) -> Result<Option<FieldRef<'_>>> {
        let threshold = self.threshold;
        let read = name.with_c_name(|c_name| self.raw.get_data(c_name))?;
        interpret(read, name, threshold)
    }

    /// Like [`field`](Self::field), but reads the value whole however long it is: sets
    /// libsystemd's data threshold to 0 for this one read, then restores it. The value is
    /// decompressed into libsystemd's internal buffer and returned borrowed, like any other
    /// value; copying it is the caller's choice.
    ///
    /// The returned [`FieldRef`] reports `may_be_truncated() == false`. If setting the
    /// threshold fails, the error is returned.
    pub fn field_whole(&mut self, name: FieldName<'_>) -> Result<Option<FieldRef<'_>>> {
        let restore = self.threshold;
        let read = name.with_c_name(|c_name| self.raw.get_data_whole(c_name, restore))?;
        // Read with threshold 0: nothing is cut short.
        interpret(read, name, 0)
    }

    /// Calls `f` with every field of the entry, including repeated ones: the name and the
    /// value, in the order libsystemd lists them.
    ///
    /// The names are not checked, and are valid only inside the callback (see
    /// [`FieldName`]). Each value carries [`FieldRef::may_be_truncated`], so a value found
    /// to be possibly cut short can be read whole with [`field_whole`](Self::field_whole)
    /// once the callback has returned.
    ///
    /// If libsystemd reports an error part-way through (a damaged field on systemd 245),
    /// the fields before it have been passed to `f`, and the error is returned.
    pub fn for_each_field(&mut self, mut f: impl FnMut(FieldName<'_>, FieldRef<'_>)) -> Result<()> {
        let threshold = self.threshold;
        self.raw.restart_data();
        while let Some(data) = self.raw.enumerate_data()? {
            let (name, value) = split_field(data)?;
            f(
                FieldName::from_entry(name),
                FieldRef::new(value, data.len(), threshold),
            );
        }
        Ok(())
    }
}

/// The value of one field of an entry, borrowed from libsystemd.
///
/// It is valid only until the next read from the entry, which the borrow checker enforces:
/// it borrows the [`EntryRef`] it came from, and cannot leave the closure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldRef<'e> {
    value: &'e [u8],
    may_be_truncated: bool,
}

impl<'e> FieldRef<'e> {
    /// A value that was read as part of `data_len` bytes of `NAME=value` data, with the
    /// data threshold `threshold` (0: no limit).
    fn new(value: &'e [u8], data_len: usize, threshold: usize) -> Self {
        FieldRef {
            value,
            may_be_truncated: threshold != 0 && data_len >= threshold,
        }
    }

    /// The raw value bytes, without the `NAME=` prefix. Not guaranteed to be UTF-8.
    #[must_use]
    pub fn value(&self) -> &'e [u8] {
        self.value
    }

    /// `true` if the value may have been cut short by libsystemd's data threshold; `false`
    /// means the value is certainly complete.
    ///
    /// `true` only means "possibly": libsystemd does not say whether a field is
    /// compressed, so a long value that is not compressed reports `true` too. Reading it
    /// again with [`EntryRef::field_whole`] is cheap then, as nothing needs decompressing.
    /// A value read with `field_whole` always reports `false`.
    #[must_use]
    pub fn may_be_truncated(&self) -> bool {
        self.may_be_truncated
    }
}

#[cfg(test)]
// Tests use plain arithmetic; clippy has no test exemption for this lint, so the library
// denies it in src/lib.rs and the test modules allow it (CONTRIBUTING.md section 3).
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;
    use crate::field_name;

    fn ebadmsg(call: &'static str) -> Error {
        Error::sys(call, libc::EBADMSG)
    }

    #[test]
    fn value_of_removes_the_prefix() {
        assert_eq!(value_of(b"MESSAGE=hello", b"MESSAGE"), Ok(&b"hello"[..]));
    }

    #[test]
    fn value_of_an_empty_value() {
        assert_eq!(value_of(b"MESSAGE=", b"MESSAGE"), Ok(&b""[..]));
    }

    #[test]
    fn value_of_a_value_containing_equals_signs() {
        assert_eq!(value_of(b"MESSAGE=a=b==c", b"MESSAGE"), Ok(&b"a=b==c"[..]));
        assert_eq!(value_of(b"MESSAGE==", b"MESSAGE"), Ok(&b"="[..]));
    }

    #[test]
    fn value_of_keeps_binary_values_byte_for_byte() {
        assert_eq!(
            value_of(b"BLOB=\x00\xff\n\x00", b"BLOB"),
            Ok(&b"\x00\xff\n\x00"[..])
        );
    }

    #[test]
    fn value_of_damaged_data_is_ebadmsg_and_does_not_panic() {
        let bad = Err(ebadmsg("sd_journal_get_data"));
        // Shorter than the prefix.
        assert_eq!(value_of(b"", b"MESSAGE"), bad);
        assert_eq!(value_of(b"MESS", b"MESSAGE"), bad);
        assert_eq!(value_of(b"MESSAGE", b"MESSAGE"), bad);
        // A different prefix.
        assert_eq!(value_of(b"OTHER=1234", b"MESSAGE"), bad);
        assert_eq!(value_of(b"MESSAGEX=1", b"MESSAGE"), bad);
        assert_eq!(value_of(b"message=1", b"MESSAGE"), bad);
        // The name but no equals sign.
        assert_eq!(value_of(b"MESSAGE:1", b"MESSAGE"), bad);
    }

    #[test]
    fn split_field_splits_at_the_first_equals_sign() {
        assert_eq!(
            split_field(b"MESSAGE=hello"),
            Ok((&b"MESSAGE"[..], &b"hello"[..]))
        );
        assert_eq!(
            split_field(b"MESSAGE=a=b"),
            Ok((&b"MESSAGE"[..], &b"a=b"[..]))
        );
        assert_eq!(split_field(b"EMPTY="), Ok((&b"EMPTY"[..], &b""[..])));
        assert_eq!(split_field(b"=x"), Ok((&b""[..], &b"x"[..])));
        assert_eq!(split_field(b"="), Ok((&b""[..], &b""[..])));
    }

    #[test]
    fn split_field_without_an_equals_sign_is_ebadmsg() {
        let bad = Err(ebadmsg("sd_journal_enumerate_data"));
        assert_eq!(split_field(b""), bad);
        assert_eq!(split_field(b"MESSAGE"), bad);
        assert_eq!(split_field(b"\x00\xff"), bad);
    }

    #[test]
    fn the_name_of_a_split_field_never_contains_an_equals_sign() {
        for data in [&b"A=B=C"[..], b"=", b"=="] {
            let (name, _) = split_field(data).unwrap();
            assert!(!name.contains(&b'='));
        }
    }

    #[test]
    fn may_be_truncated_is_decided_by_the_length_of_the_data() {
        // The data is `NAME=value`; the value alone is shorter.
        let threshold = 100;
        let value = [b'x'; 10];
        assert!(!FieldRef::new(&value, 99, threshold).may_be_truncated());
        assert!(FieldRef::new(&value, 100, threshold).may_be_truncated());
        assert!(FieldRef::new(&value, 101, threshold).may_be_truncated());
        assert!(FieldRef::new(&value, usize::MAX, threshold).may_be_truncated());
        assert!(!FieldRef::new(&value, 0, threshold).may_be_truncated());
    }

    #[test]
    fn anything_read_with_threshold_zero_is_whole() {
        let value = [b'x'; 10];
        for data_len in [0, 1, 65_536, usize::MAX] {
            assert!(!FieldRef::new(&value, data_len, 0).may_be_truncated());
        }
    }

    #[test]
    fn interpret_reads_a_value_and_reports_the_flag() {
        let name = field_name!("MESSAGE");
        let found = interpret(Ok(b"MESSAGE=hello"), name, 64).unwrap().unwrap();
        assert_eq!(found.value(), b"hello");
        assert!(!found.may_be_truncated());
        // 13 bytes of data and a threshold of 13: possibly cut short.
        let found = interpret(Ok(b"MESSAGE=hello"), name, 13).unwrap().unwrap();
        assert!(found.may_be_truncated());
        // The same data, read whole.
        let found = interpret(Ok(b"MESSAGE=hello"), name, 0).unwrap().unwrap();
        assert!(!found.may_be_truncated());
    }

    #[test]
    fn interpret_turns_enoent_into_none_and_keeps_every_other_error() {
        let name = field_name!("MESSAGE");
        assert_eq!(
            interpret(
                Err(Error::sys("sd_journal_get_data", libc::ENOENT)),
                name,
                64
            ),
            Ok(None)
        );
        for errno in [libc::EBADMSG, libc::EINVAL, libc::ECHILD, libc::ENOMEM] {
            let error = Error::sys("sd_journal_get_data", errno);
            assert_eq!(interpret(Err(error.clone()), name, 64).unwrap_err(), error);
        }
    }

    #[test]
    fn interpret_rejects_data_with_the_wrong_prefix() {
        let name = field_name!("MESSAGE");
        assert_eq!(
            interpret(Ok(b"OTHER=x"), name, 64).unwrap_err(),
            ebadmsg("sd_journal_get_data")
        );
    }
}
