//! Progress-bar styles for the bars the scanner, cleaner and big-folder sweep drive.

use indicatif::ProgressStyle;

/// An indicatif style from a template. Templates are string constants, so a parse error is a
/// bug: it panics in debug builds (and tests), and falls back to the default bar in release
/// builds rather than taking a scan down.
pub fn style(template: &str) -> ProgressStyle {
    ProgressStyle::with_template(template).unwrap_or_else(|e| {
        debug_assert!(false, "bad progress template {template:?}: {e}");
        ProgressStyle::default_bar()
    })
}
