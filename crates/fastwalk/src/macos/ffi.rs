//! FFI declarations for `getattrlistbulk(2)` and its attribute
//! bitmasks. `libc::getattrlistbulk` is exposed but the `attrlist`
//! and packed-buffer layouts are not, so we define them here.

use std::os::raw::c_uint;

/// `struct attrlist` from `<sys/attr.h>`. Five 32-bit attribute
/// bitmaps preceded by a count and a reserved field.
#[repr(C)]
pub(super) struct AttrList {
    pub bitmapcount: u16,
    pub reserved: u16,
    pub commonattr: u32,
    pub volattr: u32,
    pub dirattr: u32,
    pub fileattr: u32,
    pub forkattr: u32,
}

/// Sentinel for `attrlist::bitmapcount` — always 5.
pub(super) const ATTR_BIT_MAP_COUNT: u16 = 5;

// Common attributes — `<sys/attr.h>` ATTR_CMN_*.
pub(super) const ATTR_CMN_RETURNED_ATTRS: u32 = 0x8000_0000;
pub(super) const ATTR_CMN_NAME: u32 = 0x0000_0001;
pub(super) const ATTR_CMN_DEVID: u32 = 0x0000_0002;
pub(super) const ATTR_CMN_OBJTYPE: u32 = 0x0000_0008;
pub(super) const ATTR_CMN_MODTIME: u32 = 0x0000_0400;
pub(super) const ATTR_CMN_ACCTIME: u32 = 0x0000_1000;
pub(super) const ATTR_CMN_FILEID: u32 = 0x0200_0000;
pub(super) const ATTR_CMN_ERROR: u32 = 0x2000_0000;

// File-specific attributes — ATTR_FILE_*.
pub(super) const ATTR_FILE_LINKCOUNT: u32 = 0x0000_0001;
pub(super) const ATTR_FILE_TOTALSIZE: u32 = 0x0000_0002;
pub(super) const ATTR_FILE_ALLOCSIZE: u32 = 0x0000_0004;

// vnode_type — matches `enum vtype` in XNU.
pub(super) const VREG: c_uint = 1;
pub(super) const VDIR: c_uint = 2;
