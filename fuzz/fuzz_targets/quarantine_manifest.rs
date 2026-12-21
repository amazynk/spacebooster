//! Quarantine `MANIFEST.json` sidecars, which `doctor --reconstruct` reads back after the
//! state database is lost and which may be damaged or hand-edited: any input parses to a
//! manifest or an error, and summing its sizes can't overflow.
#![no_main]

use spacebooster_core::quarantine::ImportedManifest;

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    if let Ok(manifest) = ImportedManifest::parse(text) {
        let total = manifest.total_bytes();
        assert!(manifest.items.iter().all(|i| i.original_bytes <= total));
    }
});
