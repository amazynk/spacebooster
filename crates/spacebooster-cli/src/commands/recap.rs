use owo_colors::OwoColorize;

use crate::theme;

/// `spacebooster recap` — lifetime stats card from the history DB.
/// Reads only; never touches the filesystem.
pub(crate) fn cmd_recap() {
    let entries = spacebooster_core::history::load_all();
    if entries.is_empty() {
        theme::section("Recap");
        println!(
            "  {} {}",
            "·".bright_black(),
            "No scan history yet — run a few scans first.".bright_white()
        );
        return;
    }

    // Aggregate stats.
    let total_scans = entries.len();
    let lifetime_freed: u64 = entries.iter().map(|e| e.bytes_cleaned_this_session).sum();
    let (biggest_clean_bytes, biggest_clean_ts) = entries
        .iter()
        .map(|e| (e.bytes_cleaned_this_session, e.timestamp))
        .max_by_key(|(b, _)| *b)
        .unwrap_or((0, 0));
    let mut roots_seen: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for e in &entries {
        *roots_seen.entry(e.root.display().to_string()).or_insert(0) += 1;
    }
    let most_scanned_root = roots_seen.iter().max_by_key(|(_, c)| **c);

    // Cleanup-streak: longest run of consecutive UTC-days that had at
    // least one scan with bytes_cleaned > 0.
    let mut cleanup_days: std::collections::BTreeSet<i64> = std::collections::BTreeSet::new();
    for e in &entries {
        if e.bytes_cleaned_this_session > 0 {
            cleanup_days.insert(e.timestamp / 86_400);
        }
    }
    let mut longest_streak = 0usize;
    let mut current_streak = 0usize;
    let mut prev_day: Option<i64> = None;
    for &day in &cleanup_days {
        match prev_day {
            Some(p) if p + 1 == day => current_streak += 1,
            _ => current_streak = 1,
        }
        if current_streak > longest_streak {
            longest_streak = current_streak;
        }
        prev_day = Some(day);
    }

    // Per-month freed bytes for a compact bar.
    let mut by_month: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
    for e in &entries {
        if e.bytes_cleaned_this_session == 0 {
            continue;
        }
        let dt = chrono::DateTime::from_timestamp(e.timestamp, 0).unwrap_or_else(chrono::Utc::now);
        let key = dt.format("%Y-%m").to_string();
        *by_month.entry(key).or_insert(0) += e.bytes_cleaned_this_session;
    }
    let max_month_bytes = by_month.values().copied().max().unwrap_or(1);

    // Render.
    theme::section("Recap");
    theme::info("Total scans recorded", &total_scans.to_string());
    theme::info("Lifetime bytes freed", &theme::bytes_coloured(lifetime_freed));
    if biggest_clean_bytes > 0 {
        let dt = chrono::DateTime::from_timestamp(biggest_clean_ts, 0)
            .map_or_else(|| "unknown".into(), |d| d.format("%Y-%m-%d").to_string());
        theme::info(
            "Biggest single clean",
            &format!("{} on {}", theme::bytes_coloured(biggest_clean_bytes), dt),
        );
    }
    if let Some((root, count)) = most_scanned_root {
        theme::info("Most-scanned root", &format!("{root} ({count} scans)"));
    }
    if longest_streak > 1 {
        theme::info("Longest cleanup streak", &format!("{longest_streak} consecutive days"));
    }
    if !by_month.is_empty() {
        println!();
        theme::section("Monthly trend");
        for (month, &bytes) in &by_month {
            let bar_width: usize = 36;
            let filled = spacebooster_core::num::f64_to_usize(
                (spacebooster_core::num::u64_to_f64(bytes)
                    / spacebooster_core::num::u64_to_f64(max_month_bytes))
                    * spacebooster_core::num::usize_to_f64(bar_width),
            );
            let bar: String = "█".repeat(filled);
            let dim: String = "░".repeat(bar_width.saturating_sub(filled));
            println!(
                "  {}  {}{}  {}",
                month.bright_white().bold(),
                bar.bright_cyan(),
                dim.bright_black(),
                theme::bytes_coloured(bytes),
            );
        }
    }
    println!();
    println!(
        "  {} {}",
        "·".bright_black(),
        "All stats local — read from ~/.spacebooster/state.db. Never sent anywhere.".bright_black().italic()
    );
}

/// `spacebooster recap --json` — same aggregates as `cmd_recap`, but
/// emitted as a JSON object. Field names are stable and `snake_cased`;
/// `monthly` is an array of `{month, freed_bytes}` so the consumer
/// can drive their own bar / chart rendering.
pub(crate) fn cmd_recap_json() {
    let entries = spacebooster_core::history::load_all();
    if entries.is_empty() {
        let body = serde_json::json!({
            "available": false,
            "reason": "no scan history yet",
        });
        println!("{body}");
        return;
    }

    let total_scans = entries.len();
    let lifetime_freed: u64 = entries.iter().map(|e| e.bytes_cleaned_this_session).sum();
    let (biggest_clean_bytes, biggest_clean_ts) = entries
        .iter()
        .map(|e| (e.bytes_cleaned_this_session, e.timestamp))
        .max_by_key(|(b, _)| *b)
        .unwrap_or((0, 0));
    let mut roots_seen: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for e in &entries {
        *roots_seen.entry(e.root.display().to_string()).or_insert(0) += 1;
    }
    let most_scanned_root = roots_seen.iter().max_by_key(|(_, c)| **c).map(|(r, c)| (r.clone(), *c));

    // Same streak math as the text variant — kept duplicated for now.
    // Promoting it to a shared helper would be premature; the JSON
    // path is the only second consumer.
    let mut cleanup_days: std::collections::BTreeSet<i64> = std::collections::BTreeSet::new();
    for e in &entries {
        if e.bytes_cleaned_this_session > 0 {
            cleanup_days.insert(e.timestamp / 86_400);
        }
    }
    let mut longest_streak = 0usize;
    let mut current_streak = 0usize;
    let mut prev_day: Option<i64> = None;
    for &day in &cleanup_days {
        match prev_day {
            Some(p) if p + 1 == day => current_streak += 1,
            _ => current_streak = 1,
        }
        if current_streak > longest_streak {
            longest_streak = current_streak;
        }
        prev_day = Some(day);
    }

    let mut by_month: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
    for e in &entries {
        if e.bytes_cleaned_this_session == 0 {
            continue;
        }
        let dt = chrono::DateTime::from_timestamp(e.timestamp, 0).unwrap_or_else(chrono::Utc::now);
        let key = dt.format("%Y-%m").to_string();
        *by_month.entry(key).or_insert(0) += e.bytes_cleaned_this_session;
    }
    let monthly: Vec<serde_json::Value> =
        by_month.iter().map(|(m, b)| serde_json::json!({ "month": m, "freed_bytes": b })).collect();

    let body = serde_json::json!({
        "available": true,
        "total_scans": total_scans,
        "lifetime_freed_bytes": lifetime_freed,
        "biggest_clean_bytes": biggest_clean_bytes,
        "biggest_clean_unix": biggest_clean_ts,
        "most_scanned_root": most_scanned_root.as_ref().map(|(r, _)| r),
        "most_scanned_root_scans": most_scanned_root.as_ref().map(|(_, c)| *c),
        "longest_cleanup_streak_days": longest_streak,
        "monthly": monthly,
    });
    println!("{body}");
}
