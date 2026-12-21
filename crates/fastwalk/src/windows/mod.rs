//! Windows fastpath: `FindFirstFileExW` with `FindExInfoBasic` +
//! `FIND_FIRST_EX_LARGE_FETCH`.
//!
//! `WIN32_FIND_DATAW` carries name + size + timestamps + attributes,
//! so we skip the `CreateFile` + `GetFileInformationByHandle` +
//! `CloseHandle` round-trip that `std::fs::metadata` would do for
//! every file. `FindExInfoBasic` (Windows 7+) tells the kernel not
//! to populate the 8.3 short-name field, which is wasted bytes on
//! modern systems.
//!
//! Compiled only on `cfg(target_os = "windows")`.

#![cfg(target_os = "windows")]

mod findfile;
mod walker;

pub use walker::{is_supported, walk};
