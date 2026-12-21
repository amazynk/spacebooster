//! Opportunity ranking — sort scan targets by "what will I gain by
//! cleaning this?" instead of raw size.
//!
//! The score combines three signals:
//!   - **bytes**: the headline. Big targets dominate.
//!   - **age**: how long since last touch. A 116 GiB Dart cache used
//!     yesterday is much less actionable than an 8 GiB rust target
//!     dir untouched 10 months. Old caches are *opportunities*.
//!   - **regen cost**: rebuilding `target/` costs CPU time; rebuilding
//!     `~/.cargo/registry` costs network. We penalise high regen-cost
//!     items so the picker prefers cheap-to-rebuild wins first.
//!
//! Risk doubles as a regen-cost proxy: `Safe` items are pure caches
//! (cheap regen), `Danger` items are user data (effectively infinite
//! regen cost — we never *want* to suggest them).

use crate::models::{RiskLevel, ScanTarget};

/// Result of a knapsack solve.
#[derive(Debug, Clone)]
pub struct KnapsackPick {
    pub target_indices: Vec<usize>,
    pub total_bytes: u64,
    pub total_cost: f64,
    /// `true` if we actually hit (or exceeded) the budget; `false` if we
    /// took everything available and still came up short.
    pub budget_met: bool,
}

/// "Free me at least `budget` bytes at minimum total regen cost."
///
/// We approach this as a *coverage* problem rather than a strict 0/1
/// knapsack: instead of "maximise value within capacity", we want
/// "minimise cost such that bytes ≥ budget."
///
/// Items are sorted by **cost-per-byte** (cheapest first). We greedily
/// take items until the total bytes meets or exceeds the budget. Two
/// reasons for the greedy approach over a DP solve:
///
///   1. The targets have wildly different sizes (GiB-scale to MB-scale),
///      so exact DP would need a huge capacity table and is overkill.
///   2. Greedy-by-cost-per-byte gives provably ≤ 2× the optimum for the
///      fractional version, and in practice picks the same items because
///      the cost gradient is well-separated by risk tier.
///
/// We also pre-skip `DANGER` items unless they have effectively the
/// cheapest cost ratio (we don't want the knapsack to recommend touching
/// user data without an explicit signal). High risk items are eligible
/// but cost-penalised in `cost_for_bytes`.
pub fn knapsack(targets: &[&ScanTarget], budget_bytes: u64) -> KnapsackPick {
    let mut candidates: Vec<(usize, u64, f64, f64)> = targets
        .iter()
        .enumerate()
        .filter(|(_, t)| t.size > 0 && t.risk != RiskLevel::Danger)
        .map(|(i, t)| {
            let bytes = t.size;
            let cost = cost_for_bytes(bytes, t.risk);
            let ratio = cost / crate::num::u64_to_f64(bytes).max(1.0);
            (i, bytes, cost, ratio)
        })
        .collect();
    // Cheapest cost-per-byte first.
    candidates.sort_by(|a, b| a.3.partial_cmp(&b.3).unwrap_or(std::cmp::Ordering::Equal));

    let mut chosen: Vec<usize> = Vec::new();
    let mut total_bytes: u64 = 0;
    let mut total_cost: f64 = 0.0;
    for (i, bytes, cost, _ratio) in candidates {
        if total_bytes >= budget_bytes {
            break;
        }
        chosen.push(i);
        total_bytes = total_bytes.saturating_add(bytes);
        total_cost += cost;
    }
    let budget_met = total_bytes >= budget_bytes;
    KnapsackPick { target_indices: chosen, total_bytes, total_cost, budget_met }
}

/// Cost model used by the knapsack. Combines a per-byte multiplier
/// (proportional to size) and a fixed-cost-per-target (overhead of
/// re-fetching / re-installing once). Tunable later; the current numbers
/// roughly match: ~$0.0001/GiB network for cache redownloads, plus a
/// few seconds of human time per target you have to wait on.
fn cost_for_bytes(bytes: u64, risk: RiskLevel) -> f64 {
    let multiplier = match risk {
        RiskLevel::Safe => 0.10,
        RiskLevel::Low => 0.30,
        RiskLevel::Moderate => 0.70,
        RiskLevel::High => 1.50,
        RiskLevel::Danger => 6.00,
    };
    let bytes_gib = crate::num::u64_to_f64(bytes) / (1024.0 * 1024.0 * 1024.0);
    // Linear in size + a small fixed per-target overhead.
    multiplier * bytes_gib + 0.10
}

/// Convert risk into a regen-cost normalisation factor. Lower is cheaper
/// to rebuild → higher opportunity score for a given size.
fn regen_cost(risk: RiskLevel) -> f64 {
    match risk {
        RiskLevel::Safe => 0.10,
        RiskLevel::Low => 0.30,
        RiskLevel::Moderate => 0.70,
        RiskLevel::High => 1.50,
        RiskLevel::Danger => 6.00,
    }
}

/// Compute an opportunity score in arbitrary units. Bigger is better.
///
/// Formula: `bytes_gib × min(age_days, 365×3) ÷ regen_cost`.
/// Capping age at 3 years keeps very-old items from dominating the
/// ranking purely on age. Bytes are in GiB so scores stay in a
/// readable range for users / debug prints.
pub fn score(t: &ScanTarget) -> f64 {
    if t.size == 0 {
        return 0.0;
    }
    let bytes_gib = crate::num::u64_to_f64(t.size) / (1024.0 * 1024.0 * 1024.0);
    let now = crate::scanner::now_epoch();
    let age_days = if t.last_used == 0 {
        180.0 // unknown — assume ~6 months; not certain, not freshly used.
    } else {
        let secs = now.saturating_sub(t.last_used);
        crate::num::u64_to_f64(secs / 86_400).min(365.0 * 3.0)
    };
    let cost = regen_cost(t.risk).max(0.05);
    bytes_gib * age_days / cost
}

/// Choices for `--sort`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
pub enum SortMode {
    /// Default: descending by size.
    Size,
    /// Descending by opportunity score.
    Opportunity,
    /// Descending by age (oldest first → highest "stale" priority).
    Age,
}

/// Sort `targets` in place according to `mode`. Stable when scores tie.
pub fn sort_in_place(targets: &mut [ScanTarget], mode: SortMode) {
    match mode {
        SortMode::Size => targets.sort_by_key(|t| std::cmp::Reverse(t.size)),
        SortMode::Opportunity => {
            targets.sort_by(|a, b| score(b).partial_cmp(&score(a)).unwrap_or(std::cmp::Ordering::Equal));
        }
        SortMode::Age => {
            // Largest age_days first → oldest first. Unknown (last_used==0)
            // is treated as ~6 months — i.e., neither freshest nor stalest.
            targets.sort_by(|a, b| {
                let age = |t: &ScanTarget| {
                    if t.last_used == 0 {
                        15_552_000u64 // 180 days in seconds
                    } else {
                        crate::scanner::now_epoch().saturating_sub(t.last_used)
                    }
                };
                age(b).cmp(&age(a))
            });
        }
    }
}
