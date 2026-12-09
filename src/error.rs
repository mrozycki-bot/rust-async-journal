//! The error type of the crate.

use std::fmt;

/// The result type of this crate.
pub type Result<T> = std::result::Result<T, Error>;

/// An error from libsystemd, from the operating system, or from an argument that was
/// rejected before libsystemd was called.
///
/// An `Error` never allocates, so it can be built in a child process after `fork()`.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// libsystemd or the operating system returned an error.
    Sys {
        /// The libsystemd (or system) function that failed, for example `"sd_journal_next"`.
        call: &'static str,
        /// The error number, as a positive `errno` value (`libc::ENOENT`, not `-ENOENT`).
        errno: i32,
    },
    /// An argument was rejected before any libsystemd call: it contains a NUL byte, it is
    /// an invalid field name, it is a namespace name that can never be one, or there is no
    /// Tokio runtime.
    InvalidArgument {
        /// What was rejected, for example `"path"`.
        what: &'static str,
        /// Why it was rejected, for example `"contains a NUL byte"`.
        reason: &'static str,
    },
}

impl Error {
    /// The error number, if this error came from libsystemd or the operating system.
    ///
    /// The number is positive: `Some(libc::ENOENT)` for "no such file or directory".
    /// An [`Error::InvalidArgument`] has none.
    #[must_use]
    pub fn errno(&self) -> Option<i32> {
        match self {
            Error::Sys { errno, .. } => Some(*errno),
            Error::InvalidArgument { .. } => None,
        }
    }

    /// An error reported by `call`, with a positive `errno`.
    pub(crate) const fn sys(call: &'static str, errno: i32) -> Self {
        Error::Sys { call, errno }
    }

    /// An argument rejected before any libsystemd call.
    pub(crate) const fn invalid_argument(what: &'static str, reason: &'static str) -> Self {
        Error::InvalidArgument { what, reason }
    }

    /// Turns the return value of a libsystemd call into a result: a negative value is
    /// `-errno`, and becomes an `Err`; anything else is returned unchanged.
    pub(crate) fn check(call: &'static str, ret: i32) -> Result<i32> {
        if ret < 0 {
            // `saturating_neg` because `-i32::MIN` does not exist; no libsystemd call
            // returns it, but a library never panics on what it is given.
            Err(Error::sys(call, ret.saturating_neg()))
        } else {
            Ok(ret)
        }
    }
}

/// The names of the error numbers that libsystemd and the system calls under it are known
/// to return. Other numbers are shown as `errno N`.
const ERRNO_NAMES: &[(i32, &str)] = &[
    (libc::EPERM, "EPERM"),
    (libc::ENOENT, "ENOENT"),
    (libc::ESRCH, "ESRCH"),
    (libc::EINTR, "EINTR"),
    (libc::EIO, "EIO"),
    (libc::ENXIO, "ENXIO"),
    (libc::E2BIG, "E2BIG"),
    (libc::EBADF, "EBADF"),
    (libc::ECHILD, "ECHILD"),
    (libc::EAGAIN, "EAGAIN"),
    (libc::ENOMEM, "ENOMEM"),
    (libc::EACCES, "EACCES"),
    (libc::EFAULT, "EFAULT"),
    (libc::EBUSY, "EBUSY"),
    (libc::EEXIST, "EEXIST"),
    (libc::ENODEV, "ENODEV"),
    (libc::ENOTDIR, "ENOTDIR"),
    (libc::EISDIR, "EISDIR"),
    (libc::EINVAL, "EINVAL"),
    (libc::ENFILE, "ENFILE"),
    (libc::EMFILE, "EMFILE"),
    (libc::EFBIG, "EFBIG"),
    (libc::ENOSPC, "ENOSPC"),
    (libc::ERANGE, "ERANGE"),
    (libc::ENAMETOOLONG, "ENAMETOOLONG"),
    (libc::ENOSYS, "ENOSYS"),
    (libc::ENOTEMPTY, "ENOTEMPTY"),
    (libc::ELOOP, "ELOOP"),
    (libc::ENODATA, "ENODATA"),
    (libc::EOVERFLOW, "EOVERFLOW"),
    (libc::EBADMSG, "EBADMSG"),
    (libc::EPROTO, "EPROTO"),
    (libc::ENOBUFS, "ENOBUFS"),
    (libc::EPROTONOSUPPORT, "EPROTONOSUPPORT"),
    (libc::EOPNOTSUPP, "EOPNOTSUPP"),
    (libc::EADDRNOTAVAIL, "EADDRNOTAVAIL"),
    (libc::ETIMEDOUT, "ETIMEDOUT"),
    (libc::EHOSTDOWN, "EHOSTDOWN"),
    (libc::ESTALE, "ESTALE"),
    (libc::EUCLEAN, "EUCLEAN"),
];

/// The name of an error number (`"EBADMSG"`), if it is a known one.
fn errno_name(errno: i32) -> Option<&'static str> {
    ERRNO_NAMES
        .iter()
        .find(|(number, _)| *number == errno)
        .map(|(_, name)| *name)
}

/// The system's description of an error number (`"Bad message"`), from `strerror`
/// through the standard library, without the trailing ` (os error N)` it adds.
fn errno_message(errno: i32) -> String {
    let full = std::io::Error::from_raw_os_error(errno).to_string();
    match full.rfind(" (os error ") {
        Some(end) => full.get(..end).unwrap_or(&full).to_owned(),
        None => full,
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Sys { call, errno } => {
                write!(f, "{call}: {}", errno_message(*errno))?;
                match errno_name(*errno) {
                    Some(name) => write!(f, " ({name})"),
                    None => write!(f, " (errno {errno})"),
                }
            }
            Error::InvalidArgument { what, reason } => {
                write!(f, "invalid argument {what}: {reason}")
            }
        }
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
// Tests use plain arithmetic; clippy has no test exemption for this lint, so the library
// denies it in src/lib.rs and the test modules allow it (CONTRIBUTING.md section 3).
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;

    #[test]
    fn errno_of_each_variant() {
        assert_eq!(
            Error::sys("sd_journal_next", libc::EBADMSG).errno(),
            Some(libc::EBADMSG)
        );
        assert_eq!(
            Error::invalid_argument("path", "contains a NUL byte").errno(),
            None
        );
    }

    #[test]
    fn display_names_the_call_and_the_errno() {
        assert_eq!(
            Error::sys("sd_journal_next", libc::EBADMSG).to_string(),
            "sd_journal_next: Bad message (EBADMSG)"
        );
        assert_eq!(
            Error::sys("sd_journal_open_directory", libc::ENOENT).to_string(),
            "sd_journal_open_directory: No such file or directory (ENOENT)"
        );
    }

    #[test]
    fn display_of_an_unknown_errno_shows_its_number() {
        let text = Error::sys("sd_journal_next", 4000).to_string();
        assert!(text.starts_with("sd_journal_next: "), "{text}");
        assert!(text.ends_with("(errno 4000)"), "{text}");
        assert!(!text.contains("os error"), "{text}");
    }

    #[test]
    fn display_of_an_invalid_argument() {
        assert_eq!(
            Error::invalid_argument("path", "contains a NUL byte").to_string(),
            "invalid argument path: contains a NUL byte"
        );
    }

    #[test]
    fn check_turns_negative_returns_into_errors() {
        assert_eq!(Error::check("c", 0), Ok(0));
        assert_eq!(Error::check("c", 5), Ok(5));
        assert_eq!(
            Error::check("c", -libc::ENOENT),
            Err(Error::sys("c", libc::ENOENT))
        );
        assert_eq!(Error::check("c", i32::MIN), Err(Error::sys("c", i32::MAX)));
    }

    #[test]
    fn error_names_are_unique() {
        for (index, (number, _)) in ERRNO_NAMES.iter().enumerate() {
            assert!(
                !ERRNO_NAMES
                    .iter()
                    .skip(index + 1)
                    .any(|(other, _)| other == number),
                "errno {number} is listed twice"
            );
        }
    }

    #[test]
    fn error_is_send_sync_and_static() {
        fn assert_traits<T: Send + Sync + 'static + std::error::Error>() {}
        assert_traits::<Error>();
    }
}
