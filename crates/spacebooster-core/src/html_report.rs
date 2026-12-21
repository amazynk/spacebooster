//! Self-contained HTML report. One file you can `scp` or email.
//!
//! No external CSS/JS — everything is inlined so the file works offline,
//! served from a USB drive, or pasted into a Slack DM. Tables are plain
//! HTML with a tiny bit of style so they're readable on dark and light
//! browser themes. The table is sortable by clicking column headers
//! (single inline script, no jQuery / no React).
//!
//! Output by `spacebooster report --html <PATH>` or as a side effect of
//! the regular report subcommand when `--html` is passed.

use std::{fs, path::Path};

use anyhow::Result;

use crate::models::{RiskLevel, ScanReport, ScanTarget};

/// Serialise `report` into a self-contained HTML file at `path`.
pub fn write(report: &ScanReport, path: &Path) -> Result<()> {
    let html = render(report);
    fs::write(path, html.as_bytes())?;
    Ok(())
}

#[expect(clippy::too_many_lines, reason = "one HTML template, written top to bottom")]
fn render(report: &ScanReport) -> String {
    use std::fmt::Write;

    let total_bytes: u64 = report.targets.iter().map(|t| t.size).sum();
    let scan_time = chrono::DateTime::from_timestamp(report.started_at, 0)
        .map_or_else(|| report.started_at.to_string(), |dt| dt.format("%Y-%m-%d %H:%M UTC").to_string());

    let mut h = String::with_capacity(64 * 1024);
    let _ = write!(
        h,
        "<!doctype html>\n\
         <html lang=\"en\">\n\
         <head>\n\
         <meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\n\
         <title>Spacebooster scan · {}</title>\n",
        html_escape(&report.root.display().to_string())
    );
    h.push_str(STYLE);
    h.push_str("</head>\n<body>\n");

    // Header
    let _ = write!(
        h,
        "<header>\n  <h1>Spacebooster <small>cleaner on steroids</small></h1>\n  \
         <p class=\"meta\">\n    \
           <span>root <code>{}</code></span>\n    \
           <span>scanned <code>{}</code></span>\n    \
           <span>reclaimable <strong>{}</strong></span>\n    \
           <span>targets <strong>{}</strong></span>\n  \
         </p>\n  \
         <p class=\"made-by\">made by <a href=\"https://zynk.it\">Zynk</a> · \
         unlimited transfers between machines &amp; users</p>\n\
         </header>\n",
        html_escape(&report.root.display().to_string()),
        scan_time,
        human_bytes(total_bytes),
        report.targets.len(),
    );

    // Per-category breakdown
    let mut by_cat: std::collections::BTreeMap<&'static str, (u64, usize)> =
        std::collections::BTreeMap::new();
    for t in &report.targets {
        let e = by_cat.entry(t.category.label()).or_insert((0, 0));
        e.0 += t.size;
        e.1 += 1;
    }
    let mut cats: Vec<_> = by_cat.into_iter().collect();
    cats.sort_by_key(|c| std::cmp::Reverse(c.1.0));

    h.push_str("<section>\n  <h2>By category</h2>\n  <table class=\"plain\">\n    <thead><tr><th>Category</th><th>Items</th><th>Reclaimable</th></tr></thead>\n    <tbody>\n");
    for (cat, (bytes, n)) in &cats {
        let _ = writeln!(
            h,
            "      <tr><td>{}</td><td>{}</td><td>{}</td></tr>",
            html_escape(cat),
            n,
            human_bytes(*bytes)
        );
    }
    h.push_str("    </tbody>\n  </table>\n</section>\n");

    // Full targets table (sortable)
    h.push_str(
        "<section>\n  <h2>Targets</h2>\n  \
         <p class=\"hint\">Click any column header to sort.</p>\n  \
         <table id=\"targets\" class=\"sortable\">\n    \
           <thead><tr>\n      \
             <th data-sort=\"num\">Size (bytes)</th>\n      \
             <th data-sort=\"text\">Risk</th>\n      \
             <th data-sort=\"text\">Category</th>\n      \
             <th data-sort=\"text\">Name</th>\n      \
             <th data-sort=\"num\">Files</th>\n      \
             <th data-sort=\"num\">Last used (epoch)</th>\n      \
             <th data-sort=\"text\">Cleanup</th>\n    \
           </tr></thead>\n    <tbody>\n",
    );
    let mut sorted: Vec<&ScanTarget> = report.targets.iter().collect();
    sorted.sort_by_key(|t| std::cmp::Reverse(t.size));
    for t in sorted {
        let risk_class = match t.risk {
            RiskLevel::Safe => "risk-safe",
            RiskLevel::Low => "risk-low",
            RiskLevel::Moderate => "risk-mod",
            RiskLevel::High => "risk-high",
            RiskLevel::Danger => "risk-danger",
        };
        let _ = write!(
            h,
            "      <tr>\n        \
               <td data-v=\"{bytes}\">{bytes_human}</td>\n        \
               <td class=\"{risk_class}\">{risk}</td>\n        \
               <td>{cat}</td>\n        \
               <td>{name}</td>\n        \
               <td>{files}</td>\n        \
               <td data-v=\"{last_used}\">{last_used_str}</td>\n        \
               <td><code>{cleanup}</code></td>\n      \
             </tr>\n",
            bytes = t.size,
            bytes_human = human_bytes(t.size),
            risk_class = risk_class,
            risk = risk_label(t.risk),
            cat = html_escape(t.category.label()),
            name = html_escape(&t.name),
            files = t.file_count,
            last_used = t.last_used,
            last_used_str = format_epoch(t.last_used),
            cleanup = html_escape(&cleanup_descr(t)),
        );
    }
    h.push_str("    </tbody>\n  </table>\n</section>\n");

    if !report.big_folders.is_empty() {
        h.push_str("<section>\n  <h2>Top big folders</h2>\n  <table class=\"plain\">\n    <thead><tr><th>Size</th><th>Path</th><th>Note</th></tr></thead>\n    <tbody>\n");
        for f in &report.big_folders {
            let _ = writeln!(
                h,
                "      <tr><td>{}</td><td><code>{}</code></td><td>{}</td></tr>",
                human_bytes(f.size),
                html_escape(&f.path.display().to_string()),
                html_escape(f.note.as_deref().unwrap_or("")),
            );
        }
        h.push_str("    </tbody>\n  </table>\n</section>\n");
    }

    h.push_str(FOOTER);
    h.push_str(SORT_SCRIPT);
    h.push_str("</body>\n</html>\n");
    h
}

fn cleanup_descr(t: &ScanTarget) -> String {
    match &t.cleanup {
        crate::models::CleanupMethod::Delete => "delete".into(),
        crate::models::CleanupMethod::EmptyDir => "empty dir".into(),
        crate::models::CleanupMethod::Command { program, args, .. } => {
            format!("{} {}", program, args.join(" "))
        }
    }
}

fn human_bytes(b: u64) -> String {
    humansize::format_size(b, humansize::DECIMAL)
}

fn risk_label(r: RiskLevel) -> &'static str {
    match r {
        RiskLevel::Safe => "SAFE",
        RiskLevel::Low => "LOW",
        RiskLevel::Moderate => "MODERATE",
        RiskLevel::High => "HIGH",
        RiskLevel::Danger => "DANGER",
    }
}

fn format_epoch(e: u64) -> String {
    if e == 0 {
        return "—".into();
    }
    chrono::DateTime::from_timestamp(crate::num::u64_to_i64(e), 0)
        .map_or_else(|| e.to_string(), |dt| dt.format("%Y-%m-%d").to_string())
}

/// Cheap HTML escaper covering the four chars that matter for our content.
fn html_escape(s: &str) -> String {
    s.chars()
        .flat_map(|c| match c {
            '<' => "&lt;".chars().collect::<Vec<_>>(),
            '>' => "&gt;".chars().collect::<Vec<_>>(),
            '&' => "&amp;".chars().collect::<Vec<_>>(),
            '"' => "&quot;".chars().collect::<Vec<_>>(),
            c => vec![c],
        })
        .collect()
}

const STYLE: &str = r"<style>
  :root {
    color-scheme: light dark;
    --bg: #0f1115;
    --fg: #e8eaed;
    --muted: #8a8f99;
    --row-bg: #15181f;
    --row-bg-alt: #1a1d26;
    --accent: #5dd6ff;
    --magenta: #d264ff;
    --safe: #6fdc8c;
    --low: #c8e44e;
    --mod: #ffd166;
    --high: #ff7b54;
    --danger: #ff4d6d;
  }
  @media (prefers-color-scheme: light) {
    :root {
      --bg: #fafafa;
      --fg: #222;
      --muted: #6a6e76;
      --row-bg: #fff;
      --row-bg-alt: #f1f3f5;
      --accent: #006a96;
      --magenta: #a02bb8;
      --safe: #1a7f37;
      --low: #5b7e1f;
      --mod: #a07000;
      --high: #cc4a00;
      --danger: #b3001b;
    }
  }
  * { box-sizing: border-box; }
  body { font-family: -apple-system,BlinkMacSystemFont,Segoe UI,Roboto,sans-serif; background: var(--bg); color: var(--fg); margin: 0; padding: 2rem; max-width: 1200px; margin-left: auto; margin-right: auto; }
  header h1 { margin: 0 0 0.2rem 0; font-size: 1.75rem; }
  header h1 small { font-weight: normal; font-size: 1rem; color: var(--muted); margin-left: 0.5rem; }
  .meta { display: flex; flex-wrap: wrap; gap: 1.2rem; color: var(--muted); font-size: 0.9rem; margin: 0.5rem 0 0.2rem 0; }
  .meta strong { color: var(--fg); }
  .meta code { color: var(--accent); }
  .made-by { color: var(--muted); font-size: 0.85rem; margin: 0.4rem 0 1.5rem 0; }
  .made-by a { color: var(--magenta); text-decoration: none; }
  .made-by a:hover { text-decoration: underline; }
  h2 { font-size: 1.1rem; margin: 2rem 0 0.5rem 0; border-bottom: 1px solid var(--row-bg-alt); padding-bottom: 0.25rem; }
  .hint { color: var(--muted); font-size: 0.85rem; margin: 0.2rem 0 0.75rem; }
  table { border-collapse: collapse; width: 100%; font-size: 0.85rem; }
  th, td { padding: 0.4rem 0.75rem; text-align: left; border: none; }
  th { font-weight: 600; color: var(--muted); border-bottom: 1px solid var(--row-bg-alt); cursor: pointer; user-select: none; }
  th:hover { color: var(--accent); }
  tbody tr:nth-child(odd) { background: var(--row-bg); }
  tbody tr:nth-child(even) { background: var(--row-bg-alt); }
  td code { color: var(--accent); font-family: 'SF Mono', Menlo, Consolas, monospace; font-size: 0.8rem; }
  .risk-safe { color: var(--safe); font-weight: 600; }
  .risk-low { color: var(--low); font-weight: 600; }
  .risk-mod { color: var(--mod); font-weight: 600; }
  .risk-high { color: var(--high); font-weight: 600; }
  .risk-danger { color: var(--danger); font-weight: 700; }
  footer { color: var(--muted); font-size: 0.8rem; margin-top: 2rem; border-top: 1px solid var(--row-bg-alt); padding-top: 1rem; }
  footer a { color: var(--magenta); }
</style>";

const FOOTER: &str = r#"<footer>
  Generated by <strong>Spacebooster</strong> — <a href="https://zynk.it">made by Zynk</a>.
  Self-contained file: no external dependencies, safe to email, paste, or archive.
</footer>
"#;

const SORT_SCRIPT: &str = r"<script>
(function () {
  var t = document.getElementById('targets');
  if (!t) return;
  var ths = t.tHead.rows[0].cells;
  for (var i = 0; i < ths.length; i++) {
    (function (idx) {
      ths[idx].addEventListener('click', function () {
        var rows = Array.prototype.slice.call(t.tBodies[0].rows);
        var asc = ths[idx].getAttribute('data-dir') !== 'asc';
        var kind = ths[idx].getAttribute('data-sort') || 'text';
        rows.sort(function (a, b) {
          var av = a.cells[idx].getAttribute('data-v') || a.cells[idx].textContent;
          var bv = b.cells[idx].getAttribute('data-v') || b.cells[idx].textContent;
          if (kind === 'num') { av = +av; bv = +bv; }
          if (av < bv) return asc ? -1 : 1;
          if (av > bv) return asc ? 1 : -1;
          return 0;
        });
        for (var j = 0; j < ths.length; j++) ths[j].removeAttribute('data-dir');
        ths[idx].setAttribute('data-dir', asc ? 'asc' : 'desc');
        rows.forEach(function (r) { t.tBodies[0].appendChild(r); });
      });
    })(i);
  }
})();
</script>
";
