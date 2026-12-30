//! Fitting a table into the memory there is.

use crate::options::SMALLEST_TEXTURE_CAP;

/// A modern table unpacks to three gigabytes of textures, in the same memory as
/// everything else when the GPU has none of its own. No screen shows that much.
const USUAL_TEXTURE_CAP: u32 = 4096;

/// Below this much memory, textures are held to the smallest cap.
const SMALL_MEMORY_KIB: u64 = 6 * 1024 * 1024;

/// The longest side a table's textures may keep.
pub fn texture_cap(requested: Option<u32>) -> u32 {
    requested.unwrap_or_else(|| {
        if field_kib("MemTotal:").is_some_and(|total| total < SMALL_MEMORY_KIB) {
            SMALLEST_TEXTURE_CAP
        } else {
            USUAL_TEXTURE_CAP
        }
    })
}

/// How many bytes decoding pictures may take: a share of what is free now.
pub fn decoding_budget() -> u64 {
    const LEAST: u64 = 256 << 20;
    const MOST: u64 = 2 << 30;
    let available = field_kib("MemAvailable:").map_or(LEAST, |kib| kib * 1024);
    (available / 4).clamp(LEAST, MOST)
}

/// Gives memory that was freed back to the system. The allocator keeps what the
/// decoding threads used, which the GPU then lacks where they share memory.
pub fn return_freed() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: it only touches the allocator's own state, under its locks.
    unsafe {
        libc::malloc_trim(0);
    }
}

fn field_kib(field: &str) -> Option<u64> {
    parse_kib(&std::fs::read_to_string("/proc/meminfo").ok()?, field)
}

fn parse_kib(meminfo: &str, field: &str) -> Option<u64> {
    let line = meminfo.lines().find_map(|l| l.strip_prefix(field))?;
    line.split_whitespace().next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn total_memory_is_read_from_the_kernel() {
        let meminfo = "MemTotal:        4147312 kB\nMemFree:  100 kB\n";
        assert_eq!(parse_kib(meminfo, "MemTotal:"), Some(4_147_312));
        assert_eq!(parse_kib(meminfo, "MemAvailable:"), None);
        assert_eq!(texture_cap(Some(8192)), 8192);
    }
}
