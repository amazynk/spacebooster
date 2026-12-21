//! Project recipes (`.spacebooster.toml`), which come from any repository the scan walks:
//! any text parses to a recipe or an error, and turning a recipe into skip paths and scan
//! targets doesn't panic. Paths resolve against a directory that doesn't exist, so the
//! targets' existence checks never find anything.
#![no_main]

use std::path::PathBuf;

use spacebooster_core::project_config::parse_recipe;

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let anchor = PathBuf::from("/nonexistent/spacebooster-fuzz/project");
    if let Ok(recipe) = parse_recipe(text, anchor) {
        let _ = recipe.skip_paths();
        let _ = recipe.into_scan_targets();
    }
});
