//! `~/.spacebooster/config.toml`: any text parses to a config or an error, and every
//! accessor of a parsed config works on it.
#![no_main]

use spacebooster_core::config::Config;

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    if let Ok(config) = Config::from_toml(text) {
        let _ = config.quarantine_for("cargo-registry", None);
        let _ = config.quarantine_for("cargo-registry", Some(false));
        let _ = config.use_os_trash(None);
        let _ = format!("{config:?}");
    }
});
