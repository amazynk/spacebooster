use anyhow::Result;
use owo_colors::OwoColorize;
use spacebooster_core::targets;

use crate::theme;

/// `spacebooster catalogue` dispatcher. Filesystem-only — no DB and
/// no scan. Operates on `~/.spacebooster/catalogue/*.toml`.
#[expect(
    clippy::too_many_lines,
    reason = "interactive flow moved unchanged out of main.rs in milestone 0; to be split when the Slint app shares it"
)]
pub(crate) fn cmd_catalogue(sub: crate::cli::CatalogueCmd) -> Result<()> {
    use crate::cli::CatalogueCmd::{Install, Path, Remove, Validate};
    let dir = dirs::home_dir()
        .ok_or_else(|| anyhow::anyhow!("no home dir"))?
        .join(".spacebooster")
        .join("catalogue");
    match sub {
        Path => {
            std::fs::create_dir_all(&dir).ok();
            theme::section("Catalogue overlay");
            println!("  {} {}", "Directory:".bright_white().bold(), dir.display().to_string().bright_cyan());
            let entries: Vec<_> = std::fs::read_dir(&dir)
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .filter(|e| e.path().extension().and_then(|s| s.to_str()).is_some_and(|x| x == "toml"))
                .collect();
            if entries.is_empty() {
                println!("  {} {}", "·".bright_black(), "No overlay files installed.".bright_white());
            } else {
                for e in &entries {
                    println!("  {} {}", "·".bright_black(), e.file_name().to_string_lossy().bright_white());
                }
                println!();
                println!(
                    "  {} {} file(s).",
                    "Total:".bright_white().bold(),
                    entries.len().to_string().bright_white()
                );
            }
        }
        Install { source, name } => {
            let text = std::fs::read_to_string(&source)
                .map_err(|e| anyhow::anyhow!("can't read {}: {}", source.display(), e))?;
            // Validate first so we never overwrite a working file
            // with a broken one.
            let parsed = spacebooster_core::targets::parse_overlay_file(&text)
                .map_err(|e| anyhow::anyhow!("invalid overlay: {e}"))?;
            std::fs::create_dir_all(&dir)?;
            let filename = name.unwrap_or_else(|| {
                source
                    .file_name()
                    .map_or_else(|| "overlay.toml".to_string(), |s| s.to_string_lossy().to_string())
            });
            let dest = dir.join(&filename);
            std::fs::write(&dest, text)?;
            println!(
                "  {} installed {} ({} entr{}) at {}",
                "✓".bright_green(),
                filename.bright_white(),
                parsed.len().to_string().bright_white(),
                if parsed.len() == 1 { "y" } else { "ies" },
                dest.display().to_string().bright_black()
            );
        }
        Validate { source } => {
            // Single-file mode if a path is given, otherwise sweep
            // the whole overlay directory.
            let files: Vec<std::path::PathBuf> = match source {
                Some(p) => vec![p],
                None => std::fs::read_dir(&dir)
                    .ok()
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().and_then(|s| s.to_str()).is_some_and(|x| x == "toml"))
                    .collect(),
            };
            if files.is_empty() {
                println!("  {} {}", "·".bright_black(), "Nothing to validate.".bright_white());
                return Ok(());
            }
            let mut bad = 0;
            for f in &files {
                let text = match std::fs::read_to_string(f) {
                    Ok(t) => t,
                    Err(e) => {
                        bad += 1;
                        println!("  {} {}: {}", "✗".bright_red(), f.display(), e.to_string().bright_red());
                        continue;
                    }
                };
                match spacebooster_core::targets::parse_overlay_file(&text) {
                    Ok(parsed) => println!(
                        "  {} {} — {} entry(ies)",
                        "✓".bright_green(),
                        f.display(),
                        parsed.len().to_string().bright_white()
                    ),
                    Err(e) => {
                        bad += 1;
                        println!("  {} {}: {}", "✗".bright_red(), f.display(), e.bright_red());
                    }
                }
            }
            if bad > 0 {
                anyhow::bail!("{bad} file(s) failed validation");
            }
        }
        Remove { name } => {
            let dest = dir.join(&name);
            if !dest.exists() {
                anyhow::bail!("{} doesn't exist", dest.display());
            }
            std::fs::remove_file(&dest)?;
            println!("  {} removed {}", "✓".bright_green(), dest.display().to_string().bright_white());
        }
    }
    Ok(())
}

pub(crate) fn list_catalogue() {
    // No banner here — `list` is a quick "show me what spacebooster
    // knows about" lookup, not a scan. Animating an ASCII splash
    // before printing a static table is just noise.
    theme::section("Built-in target catalogue");
    let cat = targets::builtin();
    let overlay = targets::user_overlay();
    for t in &cat {
        println!(
            "  {} {}  {}  {}",
            theme::risk_badge(t.risk),
            format!("[{}]", t.category.label()).bright_black(),
            t.name.bright_cyan(),
            format!("({})", t.id).bright_black()
        );
        println!("      {}", t.description.bright_black());
    }
    if !overlay.is_empty() {
        println!();
        theme::section("User catalogue overlay");
        for t in &overlay {
            println!(
                "  {} {}  {}  {}",
                theme::risk_badge(t.risk),
                format!("[{}]", t.category.label()).bright_black(),
                t.name.bright_cyan(),
                format!("({})", t.id).bright_black()
            );
            println!("      {}", t.description.bright_black());
        }
    }
    println!();
    println!(
        "  {} built-in entries, {} user overlay entries.",
        cat.len().to_string().bright_white().bold(),
        overlay.len().to_string().bright_white().bold()
    );
}
