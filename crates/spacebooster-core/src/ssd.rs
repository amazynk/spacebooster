//! Cross-platform SSD detection — and, more importantly, a *runtime* speed
//! probe.
//!
//! Two pieces of information feed the parallel-vs-serial decision:
//!
//!   1. `detect(path)`: a best-effort look at platform-specific topology
//!      (`/sys/block` on Linux, `diskutil` on macOS, PowerShell on Windows).
//!      This is a hint — useful when right, harmless when wrong.
//!
//!   2. `probe(path)`: a sub-300ms benchmark that stats a handful of real
//!      files under the scan root. SSDs answer in microseconds; rotational
//!      disks pay millisecond seek penalties for every random stat. The
//!      *measured* answer is what we actually trust at runtime.
//!
//! The CLI defaults to "assume SSD, run the probe, demote to serial only if
//! the probe disagrees." Explicit `--parallel`, `--ssd yes/no` overrides
//! always win.

use std::{
    path::Path,
    time::{Duration, Instant},
};

use walkdir::WalkDir;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveKind {
    Ssd,
    Hdd,
    Unknown,
}

impl DriveKind {
    pub fn is_ssd(&self) -> bool {
        matches!(self, DriveKind::Ssd)
    }
    pub fn label(&self) -> &'static str {
        match self {
            DriveKind::Ssd => "SSD (parallel scans enabled)",
            DriveKind::Hdd => "HDD / rotational (serial scans)",
            DriveKind::Unknown => "unknown (defaulting to serial)",
        }
    }
}

/// Detect the drive kind backing `path`.
///
/// Heuristics — none of these are guaranteed accurate on every system, but
/// they're "right far more often than wrong" and the user can override.
pub fn detect(path: &Path) -> DriveKind {
    #[cfg(target_os = "linux")]
    {
        linux::detect(path)
    }
    #[cfg(target_os = "macos")]
    {
        macos::detect(path)
    }
    #[cfg(target_os = "windows")]
    {
        windows::detect(path)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = path;
        DriveKind::Unknown
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::{
        collections::HashSet,
        fs,
        path::{Path, PathBuf},
    };

    use super::DriveKind;

    pub(super) fn detect(path: &Path) -> DriveKind {
        let Some(dev_path) = block_device_for(path) else {
            return DriveKind::Unknown;
        };
        // Canonicalize so /dev/mapper/<lv> -> /dev/dm-1, /dev/disk/by-uuid/... -> /dev/sda3 etc.
        let canon: PathBuf = fs::canonicalize(&dev_path).unwrap_or(dev_path);
        let kernel_name =
            canon.file_name().and_then(|s| s.to_str()).map_or_default(std::string::ToString::to_string);
        if kernel_name.is_empty() {
            return DriveKind::Unknown;
        }
        resolve_rotational(&kernel_name)
    }

    /// Returns the filesystem source line from `df`, e.g. `/dev/mapper/...` or `/dev/sda3`.
    fn block_device_for(path: &Path) -> Option<PathBuf> {
        let out = crate::proc::command("df").arg("--output=source").arg(path).output().ok()?;
        if !out.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        let dev = stdout.lines().nth(1)?.trim();
        if dev.is_empty() || !dev.starts_with('/') {
            return None;
        }
        Some(PathBuf::from(dev))
    }

    /// Walk the block-device topology to find a definitive rotational answer.
    ///
    /// Strategy:
    ///   1. If `/sys/block/<name>/queue/rotational` exists, trust it.
    ///   2. Otherwise treat as a partition — its parent whole-disk lives at
    ///      `/sys/class/block/<name>/..` — and consult that.
    ///   3. Otherwise walk `/sys/block/<name>/slaves/` recursively (LVM,
    ///      dm-crypt, mdadm, etc.) until we hit something with a definitive
    ///      `rotational` value. If *any* underlying disk is rotational we
    ///      report HDD; if all underlying disks are non-rotational we report
    ///      SSD.
    fn resolve_rotational(name: &str) -> DriveKind {
        let mut seen: HashSet<String> = HashSet::new();
        let mut any_rot = false;
        let mut any_ssd = false;
        let mut stack: Vec<String> = vec![name.to_string()];

        while let Some(cur) = stack.pop() {
            if !seen.insert(cur.clone()) {
                continue;
            }

            // 1. Direct read.
            let direct = format!("/sys/block/{cur}/queue/rotational");
            if let Ok(s) = fs::read_to_string(&direct) {
                match s.trim() {
                    "0" => any_ssd = true,
                    "1" => any_rot = true,
                    _ => {}
                }
            } else {
                // 2. Partition: parent disk via /sys/class/block/<cur>/..
                let parent_link = format!("/sys/class/block/{cur}");
                if let Ok(real) = fs::canonicalize(&parent_link)
                    && let Some(parent_name) =
                        real.parent().and_then(|p| p.file_name()).and_then(|s| s.to_str())
                {
                    let p = format!("/sys/block/{parent_name}/queue/rotational");
                    if let Ok(s) = fs::read_to_string(&p) {
                        match s.trim() {
                            "0" => any_ssd = true,
                            "1" => any_rot = true,
                            _ => {}
                        }
                    }
                }
            }

            // 3. Walk slaves (dm / md / luks / lvm).
            let slaves_dir = format!("/sys/block/{cur}/slaves");
            if let Ok(entries) = fs::read_dir(&slaves_dir) {
                for e in entries.flatten() {
                    if let Some(child) = e.file_name().to_str() {
                        stack.push(child.to_string());
                    }
                }
            }
        }

        if any_rot {
            DriveKind::Hdd
        } else if any_ssd {
            DriveKind::Ssd
        } else {
            DriveKind::Unknown
        }
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::path::Path;

    use super::DriveKind;

    pub(super) fn detect(path: &Path) -> DriveKind {
        let out = crate::proc::command("diskutil").arg("info").arg(path).output();
        let Ok(out) = out else {
            return DriveKind::Unknown;
        };
        if !out.status.success() {
            return DriveKind::Unknown;
        }
        let txt = String::from_utf8_lossy(&out.stdout);
        for line in txt.lines() {
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("Solid State:") {
                return match rest.trim() {
                    "Yes" => DriveKind::Ssd,
                    "No" => DriveKind::Hdd,
                    _ => DriveKind::Unknown,
                };
            }
            if let Some(rest) = line.strip_prefix("Protocol:") {
                let p = rest.trim().to_ascii_lowercase();
                if p.contains("nvme") || p.contains("apple fabric") {
                    return DriveKind::Ssd;
                }
            }
        }
        DriveKind::Unknown
    }
}

#[cfg(target_os = "windows")]
mod windows {
    use std::path::Path;

    use super::DriveKind;

    pub(super) fn detect(_path: &Path) -> DriveKind {
        // We used to shell out to PowerShell here:
        //   Get-PhysicalDisk | … | Select-Object -ExpandProperty MediaType
        // Cold-starting `powershell.exe` (Windows PowerShell 5.1) costs
        // 1–3 s on most boxes — it loads .NET Framework + dozens of
        // module manifests before the script even runs. We were paying
        // that on every scan to populate an informational label, since
        // the runtime probe already makes the actual parallel/serial
        // decision (and its precedence is *above* topology detection
        // in `cmd_scan`'s match).
        //
        // Returning `Unknown` here is correct: the caller derives the
        // final `ssd_detected` flag from the probe's `fast` result
        // when topology is unknown, so reports stay accurate and we
        // skip the slow path entirely.
        DriveKind::Unknown
    }
}

// ───────────────────────── runtime speed probe ─────────────────────────

/// Outcome of the runtime speed probe.
#[derive(Debug, Clone, Copy)]
pub struct ProbeResult {
    /// Number of files actually stat'd.
    pub samples: usize,
    /// Total wall time the probe consumed.
    pub elapsed: Duration,
    /// Average per-stat latency in microseconds.
    pub avg_us: u64,
    /// True if the probe judged the volume fast enough for parallel scans.
    pub fast: bool,
    /// Short human-readable explanation.
    pub reason: &'static str,
}

impl ProbeResult {
    pub fn summary(&self) -> String {
        format!(
            "{} samples · avg {} µs/stat · {} ({:.0} ms total)",
            self.samples,
            self.avg_us,
            self.reason,
            self.elapsed.as_secs_f64() * 1000.0,
        )
    }
}

/// Fast random-stat probe over a few files under `root`. Used to decide
/// parallel vs. serial at runtime, regardless of what topology detection
/// said. Bounded both by sample count and wall-time budget so it never
/// blocks startup for long.
pub fn probe(root: &Path) -> ProbeResult {
    // Collect candidates with a *cheap* shallow walk, capped by depth and
    // count so we don't pay HDD costs just gathering them.
    let mut candidates: Vec<std::path::PathBuf> = Vec::with_capacity(128);
    let collect_start = Instant::now();
    for entry in
        WalkDir::new(root).max_depth(4).follow_links(false).into_iter().filter_map(std::result::Result::ok)
    {
        if entry.file_type().is_file() {
            candidates.push(entry.into_path());
            if candidates.len() >= 80 || collect_start.elapsed() > Duration::from_millis(200) {
                break;
            }
        }
    }

    if candidates.len() < 8 {
        return ProbeResult {
            samples: candidates.len(),
            elapsed: collect_start.elapsed(),
            avg_us: 0,
            fast: true,
            reason: "too few files to probe — defaulting to parallel",
        };
    }

    // Spread out reads — naive walking order is sequential on disk; we want
    // to *force* the worst case (random seeks) so we get an honest answer.
    // A poor man's shuffle: stride by a coprime offset.
    let n = candidates.len();
    let stride = if n.is_multiple_of(7) { 5 } else { 7 };
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_key(|i| (*i * stride) % n);

    let probe_start = Instant::now();
    let mut hits = 0usize;
    let budget = Duration::from_millis(250);
    for idx in order {
        let _ = std::fs::symlink_metadata(&candidates[idx]);
        hits += 1;
        if probe_start.elapsed() > budget {
            break;
        }
    }
    let elapsed = probe_start.elapsed();
    let avg_us =
        if hits == 0 { 0 } else { u64::try_from(elapsed.as_micros() / hits as u128).unwrap_or(u64::MAX) };

    // Thresholds (microseconds per stat):
    //   ~10–200 µs  → SSD / NVMe (page-cache or not).
    //   ~500–1500 µs → modern external SSD over USB, slow networked FS.
    //   >2000 µs    → almost certainly rotational or under heavy contention.
    //
    // We pick 1500 µs as the cliff: above that, parallel makes things worse
    // because seek queues thrash; below, parallel is a clear win.
    let fast = avg_us < 1500;
    let reason = if fast {
        "fast random reads — parallel scan"
    } else {
        "slow random reads — falling back to serial"
    };

    ProbeResult { samples: hits, elapsed, avg_us, fast, reason }
}
