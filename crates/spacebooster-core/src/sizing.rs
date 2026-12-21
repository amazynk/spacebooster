//! Shared "how much disk does this thing really use" helper.
//!
//! On Unix we read `st_blocks * 512` because that's the *actual* disk
//! consumption, which differs from `st_size` for sparse files, files with
//! lots of holes, and compressed filesystems. The classic gotcha is
//! something like an extracted package that contains 11 TiB worth of
//! sparse zero-fill but really only occupies 228 GB.
//!
//! On Windows we don't have an equivalent without an ioctl, so we fall back
//! to file length, which is "right enough" for almost everything outside of
//! sparse VHDX images.

use std::fs::Metadata;

#[cfg(unix)]
pub fn actual_size(meta: &Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.blocks() * 512
}

#[cfg(not(unix))]
pub fn actual_size(meta: &Metadata) -> u64 {
    meta.len()
}
