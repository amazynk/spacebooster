//! Lightweight `/proc/diskstats` reader used to measure how much real disk
//! I/O the scanner actually triggered. Linux-only — falls through to zero
//! values on other platforms (benchmarks just won't print MB/s there).

#[derive(Debug, Default, Clone, Copy)]
pub struct DiskTotals {
    /// Sectors read across all physical disks. 1 sector = 512 bytes.
    pub sectors_read: u64,
    /// Read operations completed across all physical disks.
    pub read_ops: u64,
}

impl DiskTotals {
    pub fn bytes_read(&self) -> u64 {
        self.sectors_read * 512
    }
}

#[cfg(target_os = "linux")]
pub fn snapshot() -> DiskTotals {
    let mut total = DiskTotals::default();
    let Ok(s) = std::fs::read_to_string("/proc/diskstats") else {
        return total;
    };
    for line in s.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 11 {
            continue;
        }
        let dev = parts[2];
        // Skip virtual / pseudo / stacked devices so we count only the real
        // physical I/O (NVMe / SATA SSD / HDD).
        if dev.starts_with("loop")
            || dev.starts_with("ram")
            || dev.starts_with("zram")
            || dev.starts_with("dm-")
            || dev.starts_with("md")
        {
            continue;
        }
        // Skip partitions: they're a subset of their parent disk, which is
        // already counted. A partition has a numeric suffix on sd*/nvme*.
        let is_partition = (dev.starts_with("sd") || dev.starts_with("hd"))
            && dev.chars().last().is_some_and(|c| c.is_ascii_digit());
        let is_nvme_partition = dev.starts_with("nvme") && dev.contains('p');
        if is_partition || is_nvme_partition {
            continue;
        }
        let reads_completed: u64 = parts[3].parse().unwrap_or(0);
        let sectors_read: u64 = parts[5].parse().unwrap_or(0);
        total.read_ops += reads_completed;
        total.sectors_read += sectors_read;
    }
    total
}

#[cfg(not(target_os = "linux"))]
pub fn snapshot() -> DiskTotals {
    DiskTotals::default()
}
