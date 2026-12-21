//! Decoder for the packed buffer that `getattrlistbulk(2)` writes.
//!
//! Each record begins with a `u32 length` (the size of that record
//! including the length field itself), then the requested attributes
//! in the order they were listed in `AttrList`, prefixed by an
//! `attribute_set_t` reporting which attributes were actually
//! present.
//!
//! All reads use `from_ne_bytes` on bounded slices — no `try_into`
//! followed by `unwrap`, because record boundaries that don't match
//! our expectations are recoverable: we stop decoding the rest of
//! the buffer and ask for more data.

use super::ffi::{
    ATTR_CMN_ACCTIME, ATTR_CMN_DEVID, ATTR_CMN_ERROR, ATTR_CMN_FILEID, ATTR_CMN_MODTIME, ATTR_CMN_NAME,
    ATTR_CMN_OBJTYPE, ATTR_FILE_LINKCOUNT, VDIR, VREG,
};

/// One decoded entry. Sizes are filled only for regular files;
/// timestamps are filled when the kernel returned them.
#[derive(Debug, Clone, Copy)]
pub(super) struct Entry<'a> {
    pub name: &'a [u8],
    pub is_file: bool,
    pub is_dir: bool,
    pub size: u64,
    /// Logical length (`ATTR_FILE_TOTALSIZE`).
    pub len: u64,
    pub mtime: u64,
    pub atime: u64,
    /// The device it's on (`0` when not returned).
    pub dev: u64,
    /// Its file id, the inode (`0` when not returned).
    pub inode: u64,
    /// Hard links to it, for files (`0` when not returned).
    pub nlink: u64,
}

/// Iterate the `count` records inside `buf`. The iterator borrows
/// from `buf`; entries' `name` slices are valid for the iterator's
/// lifetime.
pub(super) const fn iter(buf: &[u8], count: usize) -> Iter<'_> {
    Iter { buf, cursor: 0, remaining: count }
}

/// Iterator returned by [`iter`].
#[derive(Debug)]
pub(super) struct Iter<'a> {
    buf: &'a [u8],
    cursor: usize,
    remaining: usize,
}

impl<'a> Iterator for Iter<'a> {
    type Item = Entry<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        let entry = decode_one(self.buf, self.cursor)?;
        self.cursor = entry.next_cursor;
        self.remaining -= 1;
        Some(entry.entry)
    }
}

struct Decoded<'a> {
    entry: Entry<'a>,
    next_cursor: usize,
}

/// Decode one record starting at `start`. Returns `None` if the
/// record is truncated or malformed; the iterator stops gracefully.
fn decode_one(buf: &[u8], start: usize) -> Option<Decoded<'_>> {
    let length = read_u32(buf, start)? as usize;
    if length < 4 || start.checked_add(length)? > buf.len() {
        return None;
    }
    let end = start + length;
    let mut cur = start + 4;

    // attribute_set_t = 5 × u32: common, vol, dir, file, fork.
    let returned_common = read_u32(buf, cur)?;
    let returned_file = read_u32(buf, cur + 12)?;
    cur += 4 * 5;

    let name: &[u8] = if returned_common & ATTR_CMN_NAME != 0 {
        // `attrreference_t`: i32 offset (relative to this field) and
        // u32 length (includes the NUL).
        let nm_off = read_i32(buf, cur)?;
        let nm_len = read_u32(buf, cur + 4)? as usize;
        let nm_field_pos = cur as i64;
        cur += 8;
        let name_start = (nm_field_pos + i64::from(nm_off)) as usize;
        let name_end = name_start.checked_add(nm_len.saturating_sub(1)).unwrap_or(name_start);
        if name_end <= buf.len() && name_end >= name_start { &buf[name_start..name_end] } else { &[] }
    } else {
        &[]
    };

    // `dev_t` (i32), in bit order between the name and the type.
    let dev = if returned_common & ATTR_CMN_DEVID != 0 {
        let d = read_u32(buf, cur)?;
        cur += 4;
        u64::from(d)
    } else {
        0
    };

    let (is_file, is_dir) = if returned_common & ATTR_CMN_OBJTYPE != 0 {
        let vt = read_u32(buf, cur)?;
        cur += 4;
        (vt == VREG, vt == VDIR)
    } else {
        (false, false)
    };

    let mtime = if returned_common & ATTR_CMN_MODTIME != 0 {
        let sec = read_i64(buf, cur)?;
        // timespec on Darwin = 16 bytes (i64 sec + i64 nsec).
        cur += 16;
        sec.max(0) as u64
    } else {
        0
    };
    let atime = if returned_common & ATTR_CMN_ACCTIME != 0 {
        let sec = read_i64(buf, cur)?;
        cur += 16;
        sec.max(0) as u64
    } else {
        0
    };
    let inode = if returned_common & ATTR_CMN_FILEID != 0 {
        let id = read_u64(buf, cur)?;
        cur += 8;
        id
    } else {
        0
    };
    if returned_common & ATTR_CMN_ERROR != 0 {
        // Per-entry error code (u32). We skip it — if it's non-zero
        // the size attributes were not filled, which we handle via
        // the `is_file` guard below.
        cur += 4;
    }

    // File attributes, in bit order: the link count (u32), then
    // ATTR_FILE_TOTALSIZE and ATTR_FILE_ALLOCSIZE (u64 each).
    let mut nlink = 0;
    if is_file && returned_file & ATTR_FILE_LINKCOUNT != 0 {
        nlink = u64::from(read_u32(buf, cur)?);
        cur += 4;
    }
    // What's allocated on disk, as `st_blocks * 512` gives elsewhere: a sparse file counts
    // its written blocks, an online-only (dataless) file 0, never their logical length.
    let (len, size) = if is_file { (read_u64(buf, cur)?, read_u64(buf, cur + 8)?) } else { (0, 0) };

    Some(Decoded {
        entry: Entry { name, is_file, is_dir, size, len, mtime, atime, dev, inode, nlink },
        next_cursor: end,
    })
}

fn read_u32(buf: &[u8], at: usize) -> Option<u32> {
    let arr: [u8; 4] = buf.get(at..at + 4)?.try_into().ok()?;
    Some(u32::from_ne_bytes(arr))
}

fn read_i32(buf: &[u8], at: usize) -> Option<i32> {
    let arr: [u8; 4] = buf.get(at..at + 4)?.try_into().ok()?;
    Some(i32::from_ne_bytes(arr))
}

fn read_u64(buf: &[u8], at: usize) -> Option<u64> {
    let arr: [u8; 8] = buf.get(at..at + 8)?.try_into().ok()?;
    Some(u64::from_ne_bytes(arr))
}

fn read_i64(buf: &[u8], at: usize) -> Option<i64> {
    let arr: [u8; 8] = buf.get(at..at + 8)?.try_into().ok()?;
    Some(i64::from_ne_bytes(arr))
}
