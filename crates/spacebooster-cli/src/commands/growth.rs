use owo_colors::OwoColorize;

use crate::theme;

/// `spacebooster growth` — surface which targets are growing fastest
/// based on existing scan history. No filesystem scan; pure read of
/// the SQLite history table. The interesting work all happens in the
/// `growth` module.
pub(crate) fn cmd_growth(root: &std::path::Path, top_n: usize) {
    let rows = spacebooster_core::growth::compute(root);
    theme::section(&format!("Growth rates at {} (last ~60 days)", root.display()));
    if rows.is_empty() {
        println!(
            "  {} {}",
            "·".bright_black(),
            "Not enough history yet — run a few scans, then check back.".bright_white()
        );
        theme::print_sponsor_ad();
        return;
    }

    println!(
        "  {:<48} {:>14} {:>14} {:>14} {:>6}",
        "Target".bright_white().bold(),
        "Start".bright_white().bold(),
        "Now".bright_white().bold(),
        "Δ / day".bright_white().bold(),
        "Scans".bright_white().bold(),
    );
    for r in rows.iter().take(top_n) {
        let arrow = if r.bytes_per_day > 0.0 {
            "↑".bright_red().to_string()
        } else if r.bytes_per_day < 0.0 {
            "↓".bright_green().to_string()
        } else {
            "·".bright_black().to_string()
        };
        let trimmed: String = r.name.chars().take(46).collect();
        println!(
            "  {} {:<46} {:>14} {:>14} {:>14} {:>6}",
            arrow,
            trimmed,
            theme::human_bytes(r.start_bytes),
            theme::human_bytes(r.end_bytes),
            format_signed_rate(r.bytes_per_day),
            r.samples,
        );
    }
    theme::print_sponsor_ad();
}

pub(crate) fn format_signed_rate(bytes_per_day: f64) -> String {
    let sign = if bytes_per_day >= 0.0 { "+" } else { "-" };
    format!("{}{}/day", sign, theme::human_bytes(spacebooster_core::num::f64_to_u64(bytes_per_day.abs())))
}

/// `spacebooster growth --json` — same data as `cmd_growth`, but as a
/// JSON array suitable for consumption by monitoring scripts. Always
/// emits an object with `root`, `as_of`, and `rows`; `rows` may be
/// empty when there isn't enough history.
pub(crate) fn cmd_growth_json(root: &std::path::Path, top_n: usize) {
    let rows = spacebooster_core::growth::compute(root);
    let arr: Vec<serde_json::Value> = rows
        .iter()
        .take(top_n)
        .map(|r| {
            serde_json::json!({
                "target": r.name,
                "start_bytes": r.start_bytes,
                "end_bytes": r.end_bytes,
                "delta_bytes": spacebooster_core::num::u64_to_i64(r.end_bytes) - spacebooster_core::num::u64_to_i64(r.start_bytes),
                "bytes_per_day": r.bytes_per_day,
                "samples": r.samples,
            })
        })
        .collect();
    let now_ts =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let body = serde_json::json!({
        "root": root.display().to_string(),
        "as_of_unix": now_ts,
        "rows": arr,
    });
    println!("{body}");
}
