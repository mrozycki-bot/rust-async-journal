//! `Corrupt`: damages journal files for the corruption tests (PLAN.md 3.5 and 5.6).
//!
//! It is the logic of `verification/corrupt.c` (damage the entry object with a given
//! realtime timestamp: its type byte or its size field; damage a data object found by its
//! payload) ported to Rust, plus truncation, zeroing ranges, overwriting header fields and
//! random changes driven by a seed. A `Corrupt` holds the bytes of a file in memory, so one
//! fixture can be damaged many times without being read from disk again, and it writes its
//! result as a sparse file (a journal file is mostly zero bytes).

use std::os::unix::fs::FileExt;
use std::path::Path;

/// A field of the journal file header, found by its offset (`journal-def.h`, `Header`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderField {
    /// The 8 signature bytes `LPKSHHRH`.
    Magic,
    HeaderSize,
    ArenaSize,
    TailObjectOffset,
    NObjects,
    /// `data_hash_table_size`. Not in [`HeaderField::ALL`]: libsystemd 245 crashes when it
    /// is `u64::MAX` and a match is set, so `tests/corrupt.rs` tests it on its own, and the
    /// random changes keep out of it (for-owner-review.md, notes 71 and 72).
    DataHashTableSize,
}

impl HeaderField {
    /// The fields PLAN.md 5.6 overwrites, with 0 and with `u64::MAX`.
    pub const ALL: [HeaderField; 5] = [
        HeaderField::Magic,
        HeaderField::HeaderSize,
        HeaderField::ArenaSize,
        HeaderField::TailObjectOffset,
        HeaderField::NObjects,
    ];

    /// The offset of the field in the file, which is the same on every systemd version
    /// (later versions only add fields at the end of the header).
    pub fn offset(self) -> usize {
        match self {
            HeaderField::Magic => 0,
            HeaderField::HeaderSize => 88,
            HeaderField::ArenaSize => 96,
            HeaderField::TailObjectOffset => 136,
            HeaderField::NObjects => 144,
            HeaderField::DataHashTableSize => 112,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            HeaderField::Magic => "magic",
            HeaderField::HeaderSize => "header_size",
            HeaderField::ArenaSize => "arena_size",
            HeaderField::TailObjectOffset => "tail_object_offset",
            HeaderField::NObjects => "n_objects",
            HeaderField::DataHashTableSize => "data_hash_table_size",
        }
    }
}

/// The bytes of a journal file, to damage.
#[derive(Debug, Clone)]
pub struct Corrupt {
    bytes: Vec<u8>,
}

impl Corrupt {
    pub fn new(bytes: Vec<u8>) -> Self {
        Corrupt { bytes }
    }

    pub fn from_file(path: &Path) -> Self {
        Self::new(std::fs::read(path).expect("read the journal file"))
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// The `header_size` the file says it has (240 on systemd 245, 272 on 255 and later).
    pub fn header_size(&self) -> usize {
        self.u64_at(HeaderField::HeaderSize.offset()) as usize
    }

    /// The part of the file that is the header, for aiming damage at it: `header_size` as
    /// the file says it, but never more than the file has, and what is there when the file
    /// is too short to have the field (or an earlier change made it nonsense).
    fn header_len(&self) -> usize {
        let at = HeaderField::HeaderSize.offset();
        match self.bytes.get(at..at + 8) {
            Some(field) => {
                let size = u64::from_le_bytes(field.try_into().expect("eight bytes"));
                usize::try_from(size)
                    .unwrap_or(usize::MAX)
                    .min(self.bytes.len())
            }
            None => self.bytes.len(),
        }
    }

    pub fn u64_at(&self, offset: usize) -> u64 {
        u64::from_le_bytes(
            self.bytes[offset..offset + 8]
                .try_into()
                .expect("eight bytes"),
        )
    }

    /// The offset of the one entry object whose realtime timestamp is `realtime_usec`. An
    /// entry object starts with a header of 16 bytes (type, flags, 6 reserved bytes, size),
    /// then `seqnum` and `realtime`, so the timestamp is 24 bytes after the start.
    pub fn entry_offset(&self, realtime_usec: u64) -> usize {
        let wanted = realtime_usec.to_le_bytes();
        let mut hits = Vec::new();
        // The header (256 bytes at least) holds the head and tail timestamps; skip it.
        for at in (256..self.bytes.len().saturating_sub(7)).step_by(8) {
            if self.bytes[at..at + 8] == wanted && self.bytes[at - 24] == 3 {
                hits.push(at - 24);
            }
        }
        assert_eq!(
            hits.len(),
            1,
            "expected one entry object with realtime {realtime_usec}, found {hits:?}"
        );
        hits[0]
    }

    /// The size field of the object at `offset`.
    pub fn object_size(&self, offset: usize) -> usize {
        self.u64_at(offset + 8) as usize
    }

    /// Overwrites the type byte of the entry with this realtime timestamp, so that
    /// libsystemd finds a damaged object where the entry should be (DESIGN.md 6.4).
    pub fn damage_entry_type(&mut self, realtime_usec: u64) {
        let at = self.entry_offset(realtime_usec);
        self.bytes[at] = 0x7f;
    }

    /// Sets the size field of the entry with this realtime timestamp to 1.
    pub fn damage_entry_size(&mut self, realtime_usec: u64) {
        let at = self.entry_offset(realtime_usec);
        self.set_u64(at + 8, 1);
    }

    /// Overwrites the type byte of the data object whose payload (`NAME=value`) is exactly
    /// `payload`. A data object is a header and five 8-byte fields before the payload (64
    /// bytes), or 72 in the compact format of systemd 252 and later; an offset counts only
    /// if the object there is a data object (type 1) whose size is header plus payload. The
    /// payload must be in exactly one data object.
    pub fn damage_data_object(&mut self, payload: &[u8]) {
        let at = self.data_object_offset(payload);
        self.bytes[at] = 0x7f;
    }

    /// The offset of the `n_entries` field (8 bytes) of the data object whose payload is
    /// exactly `payload`: the number of entries that refer to the data, at 56 bytes into the
    /// object in both formats.
    pub fn data_object_n_entries_offset(&self, payload: &[u8]) -> usize {
        self.data_object_offset(payload) + 56
    }

    /// The offset of the one data object whose payload is exactly `payload`; see
    /// [`damage_data_object`](Self::damage_data_object) for how it is found.
    fn data_object_offset(&self, payload: &[u8]) -> usize {
        let first_byte = *payload.first().expect("a payload");
        let mut hits = Vec::new();
        for start in 72..self.bytes.len().saturating_sub(payload.len()) {
            // The cheap test first: the file is mostly zero bytes, and this runs under Valgrind too.
            if self.bytes[start] != first_byte
                || self.bytes.get(start..start + payload.len()) != Some(payload)
            {
                continue;
            }
            for payload_offset in [64_usize, 72] {
                let Some(object) = start.checked_sub(payload_offset) else {
                    continue;
                };
                let size = self
                    .bytes
                    .get(object + 8..object + 16)
                    .map(|size| u64::from_le_bytes(size.try_into().expect("eight bytes")));
                let is_data_object = self.bytes.get(object) == Some(&1);
                if object % 8 == 0
                    && is_data_object
                    && size == Some((payload_offset + payload.len()) as u64)
                {
                    hits.push(object);
                }
            }
        }
        assert_eq!(hits.len(), 1, "expected one data object, found {hits:?}");
        hits[0]
    }

    /// Cuts the file to `len` bytes (it stays as it is if it is shorter).
    pub fn truncate(&mut self, len: usize) {
        self.bytes.truncate(len);
    }

    /// Sets `len` bytes from `start` to zero.
    pub fn zero_range(&mut self, start: usize, len: usize) {
        let end = (start + len).min(self.bytes.len());
        if let Some(range) = self.bytes.get_mut(start..end) {
            range.fill(0);
        }
    }

    /// Writes `value` as 8 bytes little-endian at `offset`.
    pub fn set_u64(&mut self, offset: usize, value: u64) {
        self.bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }

    /// Overwrites a header field with `value`.
    pub fn set_header_field(&mut self, field: HeaderField, value: u64) {
        self.set_u64(field.offset(), value);
    }

    /// The offsets of the 8-byte words that are not zero. Random damage aims at these first,
    /// because a journal file is mostly zero bytes, and damage to the middle of the empty
    /// hash tables rarely reaches anything libsystemd reads.
    pub fn live_words(&self) -> Vec<usize> {
        (0..self.bytes.len() / 8)
            .map(|word| word * 8)
            .filter(|at| self.bytes[*at..*at + 8].iter().any(|byte| *byte != 0))
            .collect()
    }

    /// An offset to damage, picked from `rng`: 20 % in the header, 70 % at (or just after)
    /// a non-zero word in `live_words`, 10 % anywhere in the file. An offset inside
    /// `data_hash_table_size` moves to the first byte after it (no extra draw, so a seed
    /// keeps making the same kind of change), because libsystemd 245 crashes on some values
    /// of that field (note 72).
    fn pick_offset(&self, rng: &mut fastrand::Rng, live_words: &[usize]) -> usize {
        let len = self.bytes.len();
        if len == 0 {
            return 0;
        }
        let at = match rng.u8(0..10) {
            0..=1 => rng.usize(0..self.header_len().max(1)),
            2..=8 if !live_words.is_empty() => {
                live_words[rng.usize(0..live_words.len())] + rng.usize(0..8)
            }
            _ => rng.usize(0..len),
        };
        let field = HeaderField::DataHashTableSize.offset();
        let in_field = |at: usize| (field..field + 8).contains(&at);
        let at = if in_field(at) { field + 8 } else { at };
        let at = at.min(len - 1);
        // A file that ends inside the field: the byte before it.
        if in_field(at) {
            field - 1
        } else {
            at
        }
    }

    /// Applies 1 to 8 random changes driven by `rng`: flip a bit, write a random byte, write 8
    /// bytes of 0x00, 0xFF or random data at an 8-byte-aligned offset, or truncate. Returns
    /// a description of each change, for the failure message. `live_words` is
    /// [`live_words`](Self::live_words) of the undamaged file.
    pub fn random_changes(&mut self, rng: &mut fastrand::Rng, live_words: &[usize]) -> Vec<String> {
        let mut described = Vec::new();
        for _ in 0..rng.usize(1..=8) {
            if self.bytes.is_empty() {
                described.push("file is empty already".to_owned());
                break;
            }
            let at = self.pick_offset(rng, live_words);
            let aligned = at & !7;
            // Weights: flip 3, random byte 3, 8 zero bytes 2, 8 0xFF bytes 2, 8 random bytes 2,
            // truncate 1.
            let text = match rng.u8(0..13) {
                0..=2 => {
                    let bit = rng.u8(0..8);
                    self.bytes[at] ^= 1 << bit;
                    format!("flip bit {bit} of byte {at}")
                }
                3..=5 => {
                    let value = rng.u8(..);
                    self.bytes[at] = value;
                    format!("set byte {at} to {value:#04x}")
                }
                6..=7 => self.write_eight(aligned, [0; 8], "zeros"),
                8..=9 => self.write_eight(aligned, [0xff; 8], "0xFF"),
                10..=11 => {
                    let mut random = [0_u8; 8];
                    rng.fill(&mut random);
                    self.write_eight(aligned, random, &format!("random bytes {random:02x?}"))
                }
                _ => {
                    self.bytes.truncate(at);
                    format!("truncate to {at} bytes")
                }
            };
            described.push(text);
        }
        described
    }

    fn write_eight(&mut self, at: usize, data: [u8; 8], what: &str) -> String {
        match self.bytes.get_mut(at..at + 8) {
            Some(target) => {
                target.copy_from_slice(&data);
                format!("write 8 {what} at {at}")
            }
            None => format!("write 8 {what} at {at}: beyond the end, skipped"),
        }
    }

    /// Writes the file as a sparse file: only the 4 KiB blocks that are not all zero are
    /// written, so a case costs a few pages of I/O instead of the whole file.
    pub fn write_to(&self, path: &Path) {
        let file = std::fs::File::create(path).expect("create the damaged file");
        file.set_len(self.bytes.len() as u64)
            .expect("set the length of the damaged file");
        for (index, block) in self.bytes.chunks(4096).enumerate() {
            if block.iter().any(|byte| *byte != 0) {
                file.write_all_at(block, (index * 4096) as u64)
                    .expect("write a block of the damaged file");
            }
        }
    }
}
