//! `LiveWriter`: sends entries to a running journald, as `sd_journal_send` does (PLAN.md 3.5).
//!
//! Each writer has its own `TEST_ID=<random>` field on every entry it sends, so tests that
//! share a journald only see their own entries, through a filter on that field.

// Passing a memfd to journald (for an entry too large for one datagram) needs `memfd_create`,
// `fcntl` and `sendmsg` with a control message, which are `unsafe` calls of the libc crate;
// std has no safe way to send a file descriptor over a socket on a stable compiler.
#![allow(unsafe_code)]

use std::ffi::CString;
use std::fs::File;
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixDatagram;

use async_journal::{field_name, Filter};

/// Entries longer than this are sent in a sealed memfd instead of a datagram. A datagram
/// can be larger (the socket's buffer is about 200 KiB), but journald's own clients switch
/// to a memfd at a similar size, and the memfd path is the one a test of large values needs.
const DATAGRAM_LIMIT: usize = 64 * 1024;

/// A connection to the native socket of one journald instance.
#[derive(Debug)]
pub struct LiveWriter {
    socket: UnixDatagram,
    test_id: String,
}

impl LiveWriter {
    /// A writer for the default journald (`None`) or the named namespace.
    pub fn new(namespace: Option<&str>) -> Self {
        let path = match namespace {
            None => "/run/systemd/journal/socket".to_owned(),
            Some(name) => format!("/run/systemd/journal.{name}/socket"),
        };
        let socket = UnixDatagram::unbound().expect("create a datagram socket");
        socket
            .connect(&path)
            .unwrap_or_else(|error| panic!("connect to {path} (is journald running?): {error}"));
        LiveWriter {
            socket,
            test_id: format!("{:08x}{:016x}", std::process::id(), fastrand::u64(..)),
        }
    }

    /// The `TEST_ID` value of every entry this writer sends.
    pub fn test_id(&self) -> &str {
        &self.test_id
    }

    /// A filter that matches exactly the entries of this writer.
    pub fn filter(&self) -> Filter {
        Self::filter_for(&self.test_id)
    }

    /// A filter that matches the entries with this `TEST_ID`: for a test that learns the
    /// ID of a writer in another process.
    pub fn filter_for(test_id: &str) -> Filter {
        Filter::new().field(field_name!("TEST_ID"), test_id.as_bytes())
    }

    /// Sends one entry with `MESSAGE=<message>`.
    pub fn send_message(&self, message: &str) {
        self.send(&[("MESSAGE", message.as_bytes())]);
    }

    /// Sends one entry made of `fields` (and `TEST_ID`). Values may be any bytes.
    pub fn send(&self, fields: &[(&str, &[u8])]) {
        let mut entry = Vec::new();
        for (name, value) in fields
            .iter()
            .copied()
            .chain([("TEST_ID", self.test_id.as_bytes())])
        {
            encode_field(&mut entry, name, value);
        }
        if entry.len() <= DATAGRAM_LIMIT {
            self.socket
                .send(&entry)
                .expect("send the entry to journald");
        } else {
            self.send_in_memfd(&entry);
        }
    }

    /// Sends the entry in a sealed memfd, in an otherwise empty datagram: what
    /// `sd_journal_send` does when the entry is too large for a datagram.
    fn send_in_memfd(&self, entry: &[u8]) {
        let name = CString::new("journal-entry").expect("no NUL byte");
        // SAFETY: `name` is a valid C string that lives for the whole call.
        let raw = unsafe {
            libc::memfd_create(name.as_ptr(), libc::MFD_ALLOW_SEALING | libc::MFD_CLOEXEC)
        };
        assert!(
            raw >= 0,
            "memfd_create failed: {}",
            std::io::Error::last_os_error()
        );
        // SAFETY: `raw` is a new, open file descriptor that nothing else owns.
        let memfd = unsafe { OwnedFd::from_raw_fd(raw) };
        let mut file = File::from(memfd);
        file.write_all(entry).expect("write the entry to the memfd");
        let seals =
            libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_WRITE | libc::F_SEAL_SEAL;
        // SAFETY: `fcntl(F_ADD_SEALS)` on an open memfd, with an integer argument.
        let sealed = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_ADD_SEALS, seals) };
        assert_eq!(
            sealed,
            0,
            "sealing failed: {}",
            std::io::Error::last_os_error()
        );
        send_fd(&self.socket, file.as_raw_fd());
    }
}

/// Appends one field in the native protocol: `NAME=value\n`, or, for a value with a
/// newline, `NAME\n<length as 8 bytes, little-endian><value>\n`.
fn encode_field(out: &mut Vec<u8>, name: &str, value: &[u8]) {
    out.extend_from_slice(name.as_bytes());
    if value.contains(&b'\n') {
        out.push(b'\n');
        out.extend_from_slice(&(value.len() as u64).to_le_bytes());
    } else {
        out.push(b'=');
    }
    out.extend_from_slice(value);
    out.push(b'\n');
}

/// Sends `fd` over `socket` in the control message of an empty datagram.
fn send_fd(socket: &UnixDatagram, fd: i32) {
    // The control buffer is made of `u64`s so that it is aligned for `cmsghdr`.
    let mut control = [0_u64; 8];
    // SAFETY: `msghdr` is a plain C struct for which all-zero is a valid value.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    let int_size = std::mem::size_of::<libc::c_int>() as u32;
    message.msg_control = control.as_mut_ptr().cast();
    // SAFETY: `CMSG_SPACE`, `CMSG_FIRSTHDR`, `CMSG_LEN` and `CMSG_DATA` only compute offsets
    // in the control buffer. `message.msg_control` points to `control`, which is large
    // enough for one control message with an int (`CMSG_SPACE(4)` is 24 bytes, `control`
    // has 64) and suitably aligned, so the first header and its data are inside `control`.
    unsafe {
        message.msg_controllen = libc::CMSG_SPACE(int_size) as _;
        let header = libc::CMSG_FIRSTHDR(&message);
        assert!(!header.is_null());
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(int_size) as _;
        std::ptr::copy_nonoverlapping(
            std::ptr::addr_of!(fd).cast::<u8>(),
            libc::CMSG_DATA(header),
            std::mem::size_of::<libc::c_int>(),
        );
    }
    // SAFETY: `socket` is open, and `message` is fully initialised: no name, no iovec, and
    // the control message above, which lives in `control` for the whole call.
    let sent = unsafe { libc::sendmsg(socket.as_raw_fd(), &message, libc::MSG_NOSIGNAL) };
    assert!(
        sent >= 0,
        "sendmsg of the memfd failed: {}",
        std::io::Error::last_os_error()
    );
}
