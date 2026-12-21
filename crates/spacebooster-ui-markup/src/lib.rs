//! Generated bindings for Spacebooster's `.slint` files, and the translation catalogs they
//! bundle.
//!
//! The catalogs hold both the markup's strings and the engine's messages (one `msgctxt` per
//! engine message id), so the app has a single translation system: gettext `.po` files.

#![allow(clippy::all, clippy::pedantic)]

slint::include_modules!();

/// The bundled catalogs as (language, `.po` text), for strings the app builds in Rust and for
/// the engine's messages.
pub const CATALOGS: [(&str, &str); 4] = [
    ("de", include_str!("../translations/de/LC_MESSAGES/spacebooster-ui-markup.po")),
    ("es", include_str!("../translations/es/LC_MESSAGES/spacebooster-ui-markup.po")),
    ("fr", include_str!("../translations/fr/LC_MESSAGES/spacebooster-ui-markup.po")),
    ("nl", include_str!("../translations/nl/LC_MESSAGES/spacebooster-ui-markup.po")),
];

/// The template every catalog translates.
pub const TEMPLATE: &str = include_str!("../translations/spacebooster-ui-markup.pot");
