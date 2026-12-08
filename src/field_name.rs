//! `FieldName`, the `field_name!` macro and the name check (DESIGN.md D18 and "Field names"
//! in section 3).

use std::ffi::CStr;
use std::fmt;
use std::hash::{Hash, Hasher};

use crate::error::{Error, Result};

/// The longest field name journald writes, and the longest this crate accepts.
const MAX_NAME_LEN: usize = 64;

/// The rule a name broke. A `const fn` cannot build an [`Error`] with a message, so the
/// check returns the rule, and the callers turn it into an error or a compile error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rule {
    Empty,
    TooLong,
    BadCharacter,
    LeadingDigit,
    LeadingUnderscores,
}

impl Rule {
    /// Why the name was rejected: the text of the `InvalidArgument` error.
    const fn reason(self) -> &'static str {
        match self {
            Rule::Empty => "is empty",
            Rule::TooLong => "is longer than 64 bytes",
            Rule::BadCharacter => "contains a character other than A-Z, 0-9 and _",
            Rule::LeadingDigit => "starts with a digit",
            Rule::LeadingUnderscores => "starts with two underscores",
        }
    }
}

/// Checks a name against the rule of DESIGN.md section 3: 1 to 64 bytes of `A`-`Z`, `0`-`9`
/// and `_`, not starting with a digit, and not starting with `__`.
const fn check(name: &[u8]) -> std::result::Result<(), Rule> {
    if name.is_empty() {
        return Err(Rule::Empty);
    }
    if name.len() > MAX_NAME_LEN {
        return Err(Rule::TooLong);
    }
    let mut rest = name;
    while let [byte, tail @ ..] = rest {
        match *byte {
            b'A'..=b'Z' | b'0'..=b'9' | b'_' => {}
            _ => return Err(Rule::BadCharacter),
        }
        rest = tail;
    }
    match name {
        [b'0'..=b'9', ..] => Err(Rule::LeadingDigit),
        [b'_', b'_', ..] => Err(Rule::LeadingUnderscores),
        _ => Ok(()),
    }
}

/// A [`FieldName`] checked at compile time.
///
/// `field_name!("NAME")` is a `FieldName<'static>`. It accepts only a string literal; an
/// invalid name (see [`FieldName`] for the rule), an empty string, a byte string, or
/// anything that is not a literal (a `const` or a variable) is a compile error. There is
/// no cost at run time, and the name already ends in the zero byte that libsystemd needs.
///
/// ```
/// use async_journal::{field_name, FieldName};
///
/// const PID: FieldName<'static> = field_name!("_PID");
/// assert_eq!(PID.as_bytes(), b"_PID");
/// assert_eq!(PID, FieldName::new("_PID").unwrap());
/// ```
#[macro_export]
macro_rules! field_name {
    ($s:literal) => {{
        const N: $crate::FieldName<'static> = $crate::__private::new_static(concat!($s, "\0"));
        N
    }};
}

/// A journal field name. It cannot be changed once built.
///
/// There are three ways to get one:
///
/// | Source | Checked | Cost |
/// |--------|---------|------|
/// | [`field_name!`](crate::field_name) and the constants on `FieldName` | At compile time | None at run time |
/// | The names that [`EntryRef::for_each_field`](crate::EntryRef::for_each_field) passes to its callback | Not checked: a name read from an entry is taken as valid | None |
/// | [`FieldName::new`] | At run time | One pass over at most 64 bytes |
///
/// A valid name is 1 to 64 bytes of `A`-`Z`, `0`-`9` and `_`, does not start with a digit,
/// and does not start with `__`. This is the rule journald applies when it writes fields.
/// libsystemd's reader is looser (it accepts a leading digit and has no length limit), so
/// this crate's rule is stricter, never looser.
///
/// `Eq`, `Hash` and `Debug` look only at the name bytes.
///
/// A name from `for_each_field` points into libsystemd's buffer and is valid only inside
/// the callback. To use it later, copy its bytes and build a `FieldName` with
/// [`FieldName::new`], which checks it again.
#[derive(Clone, Copy)]
pub struct FieldName<'a> {
    /// The name, without a zero byte.
    name: &'a [u8],
    /// The same name followed by a zero byte, when it is known at compile time
    /// (the macro and the constants): libsystemd can then use it as it is. Names from an
    /// entry or from `new()` have none, and are copied to the stack when needed.
    c_name: Option<&'a CStr>,
}

impl FieldName<'_> {
    /// The field `MESSAGE`.
    pub const MESSAGE: FieldName<'static> = field_name!("MESSAGE");
    /// The field `PRIORITY`.
    pub const PRIORITY: FieldName<'static> = field_name!("PRIORITY");
    /// The field `SYSLOG_IDENTIFIER`.
    pub const SYSLOG_IDENTIFIER: FieldName<'static> = field_name!("SYSLOG_IDENTIFIER");
    /// The field `_SYSTEMD_UNIT`.
    pub const SYSTEMD_UNIT: FieldName<'static> = field_name!("_SYSTEMD_UNIT");
}

impl<'a> FieldName<'a> {
    /// Checks the name at run time. Only for names that are not known until run time;
    /// use [`field_name!`](crate::field_name) for names written in code.
    ///
    /// The error says which rule the name broke.
    ///
    /// ```
    /// use async_journal::{Error, FieldName};
    ///
    /// // A name that is only known at run time, for example read from a configuration file.
    /// let name = String::from("MY_FIELD");
    /// assert_eq!(FieldName::new(&name)?.as_bytes(), b"MY_FIELD");
    ///
    /// let error = FieldName::new("my_field").unwrap_err();
    /// assert!(matches!(error, Error::InvalidArgument { what: "field name", .. }));
    /// # Ok::<(), Error>(())
    /// ```
    pub fn new(name: &'a str) -> Result<Self> {
        let bytes = name.as_bytes();
        match check(bytes) {
            Ok(()) => Ok(FieldName {
                name: bytes,
                c_name: None,
            }),
            Err(rule) => Err(Error::invalid_argument("field name", rule.reason())),
        }
    }

    /// The name, without the zero byte. ASCII for names from the macro, the constants and
    /// [`FieldName::new`]; for names from an entry, whatever bytes the entry holds.
    #[must_use]
    pub fn as_bytes(&self) -> &'a [u8] {
        self.name
    }

    /// A name read from an entry: taken as valid, not checked. It can be anything, even
    /// empty or longer than 64 bytes or containing a zero byte, so everything that passes
    /// it to libsystemd goes through [`FieldName::with_c_name`].
    pub(crate) fn from_entry(name: &'a [u8]) -> Self {
        FieldName { name, c_name: None }
    }

    /// Calls `f` with the name as a C string, for libsystemd.
    ///
    /// A name with a zero byte already behind it (from the macro and the constants) is
    /// passed as it is. Any other name is copied into a 65-byte buffer on the stack first;
    /// no heap allocation. A name longer than 64 bytes, or one containing a zero byte, can
    /// only come from damaged data: it gives `InvalidArgument` and `f` is not called, so
    /// libsystemd never sees it. (Without the zero byte check the C string would end at the
    /// zero byte, and libsystemd would look up a shorter, different name.)
    pub(crate) fn with_c_name<R>(&self, f: impl FnOnce(&CStr) -> R) -> Result<R> {
        if let Some(c_name) = self.c_name {
            return Ok(f(c_name));
        }
        let name = self.name;
        if name.len() > MAX_NAME_LEN {
            return Err(Error::invalid_argument(
                "field name",
                Rule::TooLong.reason(),
            ));
        }
        if name.contains(&0) {
            return Err(Error::invalid_argument("field name", "contains a NUL byte"));
        }
        // One byte longer than the longest name, for the zero byte that is already there.
        let mut buffer = [0_u8; MAX_NAME_LEN.saturating_add(1)];
        buffer
            .get_mut(..name.len())
            .ok_or(Error::invalid_argument(
                "field name",
                Rule::TooLong.reason(),
            ))?
            .copy_from_slice(name);
        let with_zero =
            buffer
                .get(..name.len().saturating_add(1))
                .ok_or(Error::invalid_argument(
                    "field name",
                    Rule::TooLong.reason(),
                ))?;
        let c_name = CStr::from_bytes_with_nul(with_zero)
            .map_err(|_| Error::invalid_argument("field name", "contains a NUL byte"))?;
        Ok(f(c_name))
    }
}

impl PartialEq for FieldName<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

impl Eq for FieldName<'_> {}

impl Hash for FieldName<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.name.hash(state);
    }
}

impl fmt::Debug for FieldName<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("FieldName")
            .field(&String::from_utf8_lossy(self.name))
            .finish()
    }
}

/// Support for the [`field_name!`] macro, which expands in the user's crate and so needs a
/// public function to call. Not public API and not covered by semver.
#[doc(hidden)]
pub mod __private {
    use std::ffi::CStr;

    use super::{check, FieldName, Rule};

    /// Builds a `FieldName` from a name followed by a zero byte, at compile time.
    ///
    /// The macro hands `concat!($s, "\0")` to this function inside a `const` item, so the
    /// `panic!` below is how an invalid name becomes a compile error. At run time it can
    /// only fire if someone calls this hidden function directly with a bad name, never
    /// because of journal data.
    // The one `panic!` in the library (CONTRIBUTING.md section 3): a `const fn` has no other
    // way to fail the compilation of the `const` item that calls it, and an `Err` would not
    // be a compile error.
    #[allow(clippy::panic)]
    #[must_use]
    pub const fn new_static(with_zero: &'static str) -> FieldName<'static> {
        let bytes = with_zero.as_bytes();
        let name = match bytes {
            [name @ .., 0] => name,
            _ => panic!("invalid journal field name: it must be followed by a zero byte"),
        };
        match check(name) {
            Ok(()) => {}
            Err(Rule::Empty) => panic!("invalid journal field name: it is empty"),
            Err(Rule::TooLong) => panic!("invalid journal field name: it is longer than 64 bytes"),
            Err(Rule::BadCharacter) => {
                panic!("invalid journal field name: it may contain only A-Z, 0-9 and _")
            }
            Err(Rule::LeadingDigit) => {
                panic!("invalid journal field name: it must not start with a digit")
            }
            Err(Rule::LeadingUnderscores) => {
                panic!("invalid journal field name: it must not start with two underscores")
            }
        }
        let c_name = match CStr::from_bytes_with_nul(bytes) {
            Ok(c_name) => c_name,
            Err(_) => panic!("invalid journal field name: it contains a zero byte"),
        };
        FieldName {
            name,
            c_name: Some(c_name),
        }
    }
}

#[cfg(test)]
// Tests use plain arithmetic; clippy has no test exemption for this lint, so the library
// denies it in src/lib.rs and the test modules allow it (CONTRIBUTING.md section 3).
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use std::collections::hash_map::DefaultHasher;
    use std::collections::HashSet;

    use super::*;

    fn hash_of(name: &FieldName<'_>) -> u64 {
        let mut hasher = DefaultHasher::new();
        name.hash(&mut hasher);
        hasher.finish()
    }

    fn reason(name: &str) -> &'static str {
        match FieldName::new(name) {
            Err(Error::InvalidArgument { what, reason }) => {
                assert_eq!(what, "field name");
                reason
            }
            other => panic!("{name:?} should be rejected, got {other:?}"),
        }
    }

    #[test]
    fn valid_names_are_accepted_by_new() {
        let long = "A".repeat(64);
        for name in [
            "X",
            "_X",
            "X1",
            "MESSAGE",
            "_SYSTEMD_UNIT",
            "A_1_B",
            "_",
            "_0",
            long.as_str(),
        ] {
            let built = FieldName::new(name).unwrap();
            assert_eq!(built.as_bytes(), name.as_bytes());
        }
    }

    #[test]
    fn invalid_names_are_rejected_by_new_and_the_error_names_the_rule() {
        let too_long = "A".repeat(65);
        let cases: [(&str, &str); 14] = [
            ("", "is empty"),
            ("message", "contains a character other than A-Z, 0-9 and _"),
            ("Message", "contains a character other than A-Z, 0-9 and _"),
            ("1X", "starts with a digit"),
            ("0", "starts with a digit"),
            ("__X", "starts with two underscores"),
            ("__", "starts with two underscores"),
            ("A=B", "contains a character other than A-Z, 0-9 and _"),
            ("A B", "contains a character other than A-Z, 0-9 and _"),
            ("A\0B", "contains a character other than A-Z, 0-9 and _"),
            ("ÄB", "contains a character other than A-Z, 0-9 and _"),
            ("A-B", "contains a character other than A-Z, 0-9 and _"),
            (too_long.as_str(), "is longer than 64 bytes"),
            ("A\n", "contains a character other than A-Z, 0-9 and _"),
        ];
        for (name, expected) in cases {
            assert_eq!(reason(name), expected, "{name:?}");
        }
    }

    #[test]
    fn the_macro_builds_names_in_const_items() {
        const PID: FieldName<'static> = field_name!("_PID");
        const UNDERSCORE_DIGIT: FieldName<'static> = field_name!("_0");
        const LONGEST: FieldName<'static> =
            field_name!("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA");
        assert_eq!(PID.as_bytes(), b"_PID");
        assert_eq!(UNDERSCORE_DIGIT.as_bytes(), b"_0");
        assert_eq!(LONGEST.as_bytes().len(), 64);
    }

    #[test]
    fn each_constant_has_the_name_it_documents() {
        assert_eq!(FieldName::MESSAGE.as_bytes(), b"MESSAGE");
        assert_eq!(FieldName::PRIORITY.as_bytes(), b"PRIORITY");
        assert_eq!(
            FieldName::SYSLOG_IDENTIFIER.as_bytes(),
            b"SYSLOG_IDENTIFIER"
        );
        assert_eq!(FieldName::SYSTEMD_UNIT.as_bytes(), b"_SYSTEMD_UNIT");
    }

    #[test]
    fn names_from_the_macro_and_the_constants_carry_a_zero_byte() {
        let from_macro = field_name!("_PID");
        for name in [
            from_macro,
            FieldName::MESSAGE,
            FieldName::PRIORITY,
            FieldName::SYSLOG_IDENTIFIER,
            FieldName::SYSTEMD_UNIT,
        ] {
            let c_name = name.c_name.expect("a name known at compile time has one");
            let mut expected = name.as_bytes().to_vec();
            expected.push(0);
            assert_eq!(c_name.to_bytes_with_nul(), expected.as_slice());
            // `as_bytes` never includes the zero byte.
            assert!(!name.as_bytes().contains(&0));
        }
    }

    #[test]
    fn names_from_new_and_from_an_entry_have_no_zero_byte_of_their_own() {
        assert!(FieldName::new("_PID").unwrap().c_name.is_none());
        assert!(FieldName::from_entry(b"_PID").c_name.is_none());
    }

    #[test]
    fn with_c_name_passes_a_static_name_as_it_is() {
        let name = field_name!("MESSAGE");
        let c_name_address = name.c_name.map(|c| c.as_ptr());
        let seen = name
            .with_c_name(|c| (c.to_bytes().to_vec(), c.as_ptr()))
            .unwrap();
        assert_eq!(seen.0, b"MESSAGE");
        // No copy: libsystemd gets the very bytes of the constant.
        assert_eq!(Some(seen.1), c_name_address);
    }

    #[test]
    fn with_c_name_copies_other_names_into_a_zero_terminated_buffer() {
        let checked = FieldName::new("MESSAGE").unwrap();
        let from_entry = FieldName::from_entry(b"_PID");
        assert_eq!(
            checked.with_c_name(|c| c.to_bytes_with_nul().to_vec()),
            Ok(b"MESSAGE\0".to_vec())
        );
        assert_eq!(
            from_entry.with_c_name(|c| c.to_bytes_with_nul().to_vec()),
            Ok(b"_PID\0".to_vec())
        );
    }

    #[test]
    fn with_c_name_accepts_a_name_of_64_bytes() {
        let name = [b'A'; 64];
        let from_entry = FieldName::from_entry(&name);
        let copy = from_entry
            .with_c_name(|c| c.to_bytes_with_nul().to_vec())
            .unwrap();
        assert_eq!(copy.len(), 65);
        assert_eq!(copy.last(), Some(&0));
        assert_eq!(copy.get(..64), Some(&name[..]));
    }

    #[test]
    fn with_c_name_rejects_a_name_of_65_bytes_without_calling_the_function() {
        let name = [b'A'; 65];
        let mut called = false;
        let result = FieldName::from_entry(&name).with_c_name(|_| called = true);
        assert!(matches!(
            result,
            Err(Error::InvalidArgument {
                what: "field name",
                ..
            })
        ));
        assert!(!called);
    }

    #[test]
    fn with_c_name_rejects_a_name_with_a_zero_byte_without_calling_the_function() {
        // Without the check the C string would end at the zero byte and name `AB`.
        let name = b"AB\0CD";
        let mut called = false;
        let result = FieldName::from_entry(name).with_c_name(|_| called = true);
        assert_eq!(
            result,
            Err(Error::invalid_argument("field name", "contains a NUL byte"))
        );
        assert!(!called);
    }

    #[test]
    fn with_c_name_gives_an_empty_entry_name_to_libsystemd_to_reject() {
        // An empty name cannot come from a valid entry, but it is not this function's
        // business: libsystemd answers EINVAL.
        let seen = FieldName::from_entry(b"")
            .with_c_name(|c| c.to_bytes_with_nul().to_vec())
            .unwrap();
        assert_eq!(seen, b"\0");
    }

    #[test]
    fn the_same_name_from_every_source_is_equal_and_hashes_the_same() {
        let from_macro = field_name!("MESSAGE");
        let from_constant = FieldName::MESSAGE;
        let from_new = FieldName::new("MESSAGE").unwrap();
        let from_entry = FieldName::from_entry(b"MESSAGE");
        for other in [from_constant, from_new, from_entry] {
            assert_eq!(from_macro, other);
            assert_eq!(hash_of(&from_macro), hash_of(&other));
        }
        assert_ne!(from_macro, FieldName::PRIORITY);
        let set: HashSet<FieldName<'_>> = [from_macro, from_constant, from_new, from_entry]
            .into_iter()
            .collect();
        assert_eq!(set.len(), 1);
    }

    #[test]
    fn debug_shows_the_name_and_not_the_zero_byte() {
        assert_eq!(
            format!("{:?}", FieldName::MESSAGE),
            format!("{:?}", FieldName::new("MESSAGE").unwrap())
        );
        assert_eq!(
            format!("{:?}", FieldName::MESSAGE),
            "FieldName(\"MESSAGE\")"
        );
    }
}
