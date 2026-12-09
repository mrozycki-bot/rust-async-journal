//! `Filter` and `Priority`: exact `FIELD=value` matches (DESIGN.md D6 to D8).

use crate::field_name::FieldName;

/// A syslog priority, as in the journal field `PRIORITY`. Lower is more severe.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Priority {
    /// 0: the system is unusable.
    Emerg = 0,
    /// 1: action must be taken immediately.
    Alert = 1,
    /// 2: critical conditions.
    Crit = 2,
    /// 3: error conditions.
    Err = 3,
    /// 4: warning conditions.
    Warning = 4,
    /// 5: normal but significant conditions.
    Notice = 5,
    /// 6: informational messages.
    Info = 6,
    /// 7: debug-level messages.
    Debug = 7,
}

/// A set of exact matches on journal fields, to pass to
/// [`Journal::add_filter`](crate::Journal::add_filter).
///
/// A `Filter` maps directly onto libsystemd's matching: matches on the same field are
/// ORed, matches on different fields are ANDed. For example
/// `Filter::new().unit(a).unit(b).priority_at_most(Priority::Warning)` means
/// `(_SYSTEMD_UNIT = a OR _SYSTEMD_UNIT = b) AND PRIORITY <= 4`.
///
/// Only exact matches exist: no exclusion, regular expressions, prefixes or ranges.
/// Several calls to `add_filter` combine as if they were one `Filter`.
///
/// ```
/// use async_journal::{Filter, Priority};
///
/// let filter = Filter::new()
///     .unit("nginx.service")
///     .unit("postgresql.service")
///     .priority_at_most(Priority::Warning);
/// # let _ = filter;
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    /// The matches, each `NAME=value`, in the order they were added.
    matches: Vec<Vec<u8>>,
}

impl Filter {
    /// An empty filter: it matches every entry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Entries of this systemd unit: the match `_SYSTEMD_UNIT=<unit>`.
    ///
    /// This is an exact match, not `journalctl -u`: systemd's own messages about the
    /// unit, user units and patterns are not included.
    #[must_use]
    pub fn unit(self, unit: impl Into<String>) -> Self {
        let unit: String = unit.into();
        self.with_match(FieldName::SYSTEMD_UNIT, unit.as_bytes())
    }

    /// Entries with a priority of at most `p`, which means as severe as `p` or more: the
    /// matches `PRIORITY=0` OR ... OR `PRIORITY=<p>`, as `journalctl -p` does.
    #[must_use]
    pub fn priority_at_most(mut self, p: Priority) -> Self {
        for level in 0..=(p as u8) {
            self = self.with_match(FieldName::PRIORITY, level.to_string().as_bytes());
        }
        self
    }

    /// An exact match on any field: `NAME=value`. The value is raw bytes, not necessarily
    /// UTF-8, and may be empty.
    #[must_use]
    pub fn field(self, name: FieldName<'_>, value: impl Into<Vec<u8>>) -> Self {
        let value: Vec<u8> = value.into();
        self.with_match(name, &value)
    }

    /// Adds the match `name=value`. The name is copied into the same buffer as the value
    /// whatever its source, because libsystemd needs both in one buffer, with no zero byte.
    fn with_match(mut self, name: FieldName<'_>, value: &[u8]) -> Self {
        self.matches
            .push([name.as_bytes(), b"=".as_slice(), value].concat());
        self
    }

    /// The matches, each `NAME=value`, in the order they were added.
    #[cfg(test)]
    pub(crate) fn matches(&self) -> &[Vec<u8>] {
        &self.matches
    }

    /// Takes the matches, each `NAME=value`, in the order they were added.
    pub(crate) fn into_matches(self) -> Vec<Vec<u8>> {
        self.matches
    }
}

#[cfg(test)]
// Tests use plain arithmetic; clippy has no test exemption for this lint, so the library
// denies it in src/lib.rs and the test modules allow it (CONTRIBUTING.md section 3).
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;
    use crate::field_name;

    fn texts(filter: &Filter) -> Vec<String> {
        filter
            .matches()
            .iter()
            .map(|m| String::from_utf8_lossy(m).into_owned())
            .collect()
    }

    #[test]
    fn a_new_filter_has_no_matches() {
        assert!(Filter::new().matches().is_empty());
        assert_eq!(Filter::new(), Filter::default());
    }

    #[test]
    fn unit_gives_a_systemd_unit_match() {
        assert_eq!(
            texts(&Filter::new().unit("x")),
            ["_SYSTEMD_UNIT=x".to_owned()]
        );
        assert_eq!(
            texts(&Filter::new().unit(String::from("nginx.service"))),
            ["_SYSTEMD_UNIT=nginx.service".to_owned()]
        );
    }

    #[test]
    fn priority_at_most_expands_every_level() {
        let levels = [
            Priority::Emerg,
            Priority::Alert,
            Priority::Crit,
            Priority::Err,
            Priority::Warning,
            Priority::Notice,
            Priority::Info,
            Priority::Debug,
        ];
        for (n, level) in levels.into_iter().enumerate() {
            let expected: Vec<String> = (0..=n).map(|i| format!("PRIORITY={i}")).collect();
            assert_eq!(texts(&Filter::new().priority_at_most(level)), expected);
        }
    }

    #[test]
    fn the_order_of_the_matches_is_kept() {
        let filter = Filter::new()
            .unit("b.service")
            .priority_at_most(Priority::Crit)
            .unit("a.service")
            .field(field_name!("TEST_ID"), "t");
        assert_eq!(
            texts(&filter),
            [
                "_SYSTEMD_UNIT=b.service",
                "PRIORITY=0",
                "PRIORITY=1",
                "PRIORITY=2",
                "_SYSTEMD_UNIT=a.service",
                "TEST_ID=t",
            ]
        );
    }

    #[test]
    fn field_passes_non_utf8_and_empty_values_unchanged() {
        let filter = Filter::new()
            .field(FieldName::MESSAGE, vec![0xff, 0xfe, 0x00, b'=', b'\n'])
            .field(FieldName::MESSAGE, Vec::new())
            .field(FieldName::MESSAGE, "a=b");
        assert_eq!(
            filter.matches(),
            [
                b"MESSAGE=\xff\xfe\x00=\n".to_vec(),
                b"MESSAGE=".to_vec(),
                b"MESSAGE=a=b".to_vec(),
            ]
        );
    }

    #[test]
    fn field_accepts_every_kind_of_byte_source() {
        let filter = Filter::new()
            .field(FieldName::MESSAGE, "str")
            .field(FieldName::MESSAGE, String::from("string"))
            .field(FieldName::MESSAGE, b"bytes".to_vec())
            .field(FieldName::MESSAGE, &b"slice"[..]);
        assert_eq!(
            texts(&filter),
            [
                "MESSAGE=str",
                "MESSAGE=string",
                "MESSAGE=bytes",
                "MESSAGE=slice"
            ]
        );
    }

    #[test]
    fn field_builds_the_same_match_from_a_name_of_every_source() {
        let from_macro = field_name!("_PID");
        let from_new = FieldName::new("_PID").unwrap();
        let from_entry = FieldName::from_entry(b"_PID");
        let matches: Vec<Vec<u8>> = [from_macro, from_new, from_entry]
            .into_iter()
            .map(|name| {
                Filter::new()
                    .field(name, "42")
                    .into_matches()
                    .pop()
                    .unwrap()
            })
            .collect();
        for built in &matches {
            // No zero byte, from the macro's names too.
            assert_eq!(built, b"_PID=42");
        }
    }

    #[test]
    fn the_constants_build_the_expected_matches() {
        let filter = Filter::new()
            .field(FieldName::PRIORITY, "3")
            .field(FieldName::SYSLOG_IDENTIFIER, "sshd")
            .field(FieldName::SYSTEMD_UNIT, "ssh.service");
        assert_eq!(
            texts(&filter),
            [
                "PRIORITY=3",
                "SYSLOG_IDENTIFIER=sshd",
                "_SYSTEMD_UNIT=ssh.service"
            ]
        );
    }
}
