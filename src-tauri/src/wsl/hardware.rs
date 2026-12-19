use crate::contracts::{AutoMemoryReclaimMode, WslRecommendedProfile};
use std::path::Path;
use sysinfo::{Disks, MemoryRefreshKind, RefreshKind, System};

const BYTES_PER_GIB: u64 = 1_073_741_824;

/// Compute deterministic WSL2 memory/swap recommendations from host RAM and free disk bytes.
pub fn compute_wsl_recommendation(
    total_ram_bytes: u64,
    available_disk_bytes: Option<u64>,
) -> WslRecommendedProfile {
    let host_ram_gb = if total_ram_bytes == 0 {
        4
    } else {
        let rounded = (total_ram_bytes.saturating_add(BYTES_PER_GIB / 2)) / BYTES_PER_GIB;
        u32::try_from(rounded).unwrap_or(u32::MAX).max(4)
    };

    let available_disk_gb =
        available_disk_bytes.map(|bytes| u32::try_from(bytes / BYTES_PER_GIB).unwrap_or(u32::MAX));

    let (memory_limit_gb, mut swap_gb, auto_memory_reclaim, memory_options_gb) = match host_ram_gb {
        0..=8 => (4, 4, AutoMemoryReclaimMode::DropCache, vec![2, 4]),
        9..=14 => (4, 4, AutoMemoryReclaimMode::DropCache, vec![2, 4, 6, 8, 10]),
        15..=16 => (6, 4, AutoMemoryReclaimMode::DropCache, vec![2, 4, 6, 8, 10]),
        17..=32 => (8, 6, AutoMemoryReclaimMode::Gradual, vec![4, 6, 8, 12, 16]),
        _ => (
            12,
            8,
            AutoMemoryReclaimMode::Gradual,
            vec![6, 8, 12, 16, 24],
        ),
    };

    let mut disk_note = String::new();
    if let Some(disk_gb) = available_disk_gb {
        if disk_gb < 8 {
            swap_gb = swap_gb.min(1);
            disk_note =
                format!(" Swap capped to {swap_gb} GB due to low free disk ({disk_gb} GB).");
        } else if disk_gb < 15 {
            swap_gb = swap_gb.min(2);
            disk_note =
                format!(" Swap capped to {swap_gb} GB due to low free disk ({disk_gb} GB).");
        }
    }

    let rationale = format!(
        "Detected {host_ram_gb} GB host RAM: {memory_limit_gb} GB WSL2 RAM, {swap_gb} GB swap, headless mode (WSLg off).{disk_note}"
    );

    WslRecommendedProfile {
        host_ram_gb,
        available_disk_gb,
        memory_limit_gb,
        swap_gb,
        auto_memory_reclaim,
        gui_applications: false,
        memory_options_gb,
        rationale,
    }
}

/// Detect host RAM and VHDX drive free disk space using `sysinfo`.
pub fn detect_wsl_recommendation(data_dir: &str) -> WslRecommendedProfile {
    let mut sys = System::new_with_specifics(
        RefreshKind::nothing().with_memory(MemoryRefreshKind::everything()),
    );
    sys.refresh_memory();
    let total_ram_bytes = sys.total_memory();

    let available_disk_bytes = find_available_disk_bytes(Path::new(data_dir));
    compute_wsl_recommendation(total_ram_bytes, available_disk_bytes)
}

/// Resolve available free bytes on the filesystem containing `target_path`.
pub fn find_available_disk_bytes(target_path: &Path) -> Option<u64> {
    let target_norm = target_path.to_string_lossy().to_ascii_lowercase();
    let disks = Disks::new_with_refreshed_list();
    let mut best_match: Option<(usize, u64)> = None;

    for disk in &disks {
        let mount = disk.mount_point().to_string_lossy().to_ascii_lowercase();
        if mount.is_empty() {
            continue;
        }
        if target_norm.starts_with(&mount) {
            let len = mount.len();
            if best_match.is_none_or(|(best_len, _)| len > best_len) {
                best_match = Some((len, disk.available_space()));
            }
        }
    }

    best_match.map(|(_, bytes)| bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn gib(n: u64) -> u64 {
        n * BYTES_PER_GIB
    }

    #[test]
    fn tier_8gb_host_sets_4gb_ram_4gb_swap_dropcache_headless() {
        let rec = compute_wsl_recommendation(gib(8), Some(gib(80)));
        assert_eq!(rec.host_ram_gb, 8);
        assert_eq!(rec.memory_limit_gb, 4);
        assert_eq!(rec.swap_gb, 4);
        assert_eq!(rec.auto_memory_reclaim, AutoMemoryReclaimMode::DropCache);
        assert!(!rec.gui_applications);
        assert_eq!(rec.memory_options_gb, vec![2, 4]);
    }

    #[test]
    fn tier_13_7gb_usable_laptop_sets_4gb_ram_4gb_swap_dropcache() {
        // 13.7 GiB usable (rounds to 14 GB) on a 16 GB laptop with iGPU reserved
        let usable_gib = (137 * BYTES_PER_GIB) / 10;
        let rec_gib = compute_wsl_recommendation(usable_gib, Some(gib(100)));
        assert_eq!(rec_gib.host_ram_gb, 14);
        assert_eq!(rec_gib.memory_limit_gb, 4);
        assert_eq!(rec_gib.swap_gb, 4);
        assert_eq!(
            rec_gib.auto_memory_reclaim,
            AutoMemoryReclaimMode::DropCache
        );
        assert!(!rec_gib.gui_applications);
        assert_eq!(rec_gib.memory_options_gb, vec![2, 4, 6, 8, 10]);

        // 13.7 GB decimal bytes (~12.76 GiB, rounds to 13 GB)
        let rec_dec = compute_wsl_recommendation(13_700_000_000, Some(gib(100)));
        assert_eq!(rec_dec.host_ram_gb, 13);
        assert_eq!(rec_dec.memory_limit_gb, 4);
        assert_eq!(rec_dec.swap_gb, 4);
        assert_eq!(
            rec_dec.auto_memory_reclaim,
            AutoMemoryReclaimMode::DropCache
        );
        assert!(!rec_dec.gui_applications);
        assert_eq!(rec_dec.memory_options_gb, vec![2, 4, 6, 8, 10]);
    }

    #[test]
    fn tier_14gb_and_15gb_boundaries_split_cleanly() {
        let rec_14 = compute_wsl_recommendation(gib(14), Some(gib(100)));
        assert_eq!(rec_14.host_ram_gb, 14);
        assert_eq!(rec_14.memory_limit_gb, 4);
        assert_eq!(rec_14.swap_gb, 4);
        assert_eq!(rec_14.auto_memory_reclaim, AutoMemoryReclaimMode::DropCache);
        assert_eq!(rec_14.memory_options_gb, vec![2, 4, 6, 8, 10]);

        let rec_15 = compute_wsl_recommendation(gib(15), Some(gib(100)));
        assert_eq!(rec_15.host_ram_gb, 15);
        assert_eq!(rec_15.memory_limit_gb, 6);
        assert_eq!(rec_15.swap_gb, 4);
        assert_eq!(rec_15.auto_memory_reclaim, AutoMemoryReclaimMode::DropCache);
        assert_eq!(rec_15.memory_options_gb, vec![2, 4, 6, 8, 10]);
    }

    #[test]
    fn tier_16gb_host_sets_6gb_ram_4gb_swap_dropcache_headless() {
        let rec = compute_wsl_recommendation(gib(16), Some(gib(100)));
        assert_eq!(rec.host_ram_gb, 16);
        assert_eq!(rec.memory_limit_gb, 6);
        assert_eq!(rec.swap_gb, 4);
        assert_eq!(rec.auto_memory_reclaim, AutoMemoryReclaimMode::DropCache);
        assert!(!rec.gui_applications);
        assert_eq!(rec.memory_options_gb, vec![2, 4, 6, 8, 10]);
    }

    #[test]
    fn tier_32gb_host_sets_8gb_ram_and_expanded_options() {
        let rec = compute_wsl_recommendation(gib(32), Some(gib(250)));
        assert_eq!(rec.host_ram_gb, 32);
        assert_eq!(rec.memory_limit_gb, 8);
        assert_eq!(rec.swap_gb, 6);
        assert_eq!(rec.memory_options_gb, vec![4, 6, 8, 12, 16]);
    }

    #[test]
    fn tier_64gb_host_sets_12gb_ram_and_workstation_options() {
        let rec = compute_wsl_recommendation(gib(64), Some(gib(500)));
        assert_eq!(rec.host_ram_gb, 64);
        assert_eq!(rec.memory_limit_gb, 12);
        assert_eq!(rec.swap_gb, 8);
        assert_eq!(rec.memory_options_gb, vec![6, 8, 12, 16, 24]);
    }

    #[test]
    fn low_disk_guards_cap_swap_size() {
        let rec_under_15 = compute_wsl_recommendation(gib(16), Some(gib(12)));
        assert_eq!(rec_under_15.swap_gb, 2);
        assert!(rec_under_15.rationale.contains("low free disk"));

        let rec_under_8 = compute_wsl_recommendation(gib(16), Some(gib(5)));
        assert_eq!(rec_under_8.swap_gb, 1);
    }

    #[test]
    fn zero_ram_input_falls_back_safely() {
        let rec = compute_wsl_recommendation(0, None);
        assert_eq!(rec.host_ram_gb, 4);
        assert_eq!(rec.memory_limit_gb, 4);
        assert_eq!(rec.swap_gb, 4);
        assert!(!rec.gui_applications);
    }
}
