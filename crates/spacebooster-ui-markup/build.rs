//! Compiles `ui/app.slint` with the translation catalogs bundled, so the markup's `@tr` strings
//! switch language at run time without loading files.

fn main() {
    // The accessibility tests query elements, which needs Slint's debug info in the bindings.
    println!("cargo:rerun-if-env-changed=SLINT_EMIT_DEBUG_INFO");
    println!("cargo:rerun-if-changed=ui");
    println!("cargo:rerun-if-changed=translations");
    let debug_info = std::env::var("SLINT_EMIT_DEBUG_INFO").is_ok_and(|v| v == "1");
    // The few built-in widgets still in use (scroll bars, the list on the space map) follow
    // the platform: macOS's look on macOS, Fluent elsewhere.
    let style = match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("macos") => "cupertino",
        _ => "fluent",
    };
    let config = slint_build::CompilerConfiguration::new()
        .with_style(style.into())
        .with_bundled_translations("translations")
        .with_default_translation_context(slint_build::DefaultTranslationContext::None)
        .with_debug_info(debug_info);
    if let Err(e) = slint_build::compile_with_config("ui/app.slint", config) {
        panic!("ui/app.slint: {e}");
    }
}
