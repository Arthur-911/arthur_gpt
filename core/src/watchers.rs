use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use sysinfo::Disks;

const BYTES_PER_GB: f64 = 1_073_741_824.0;
const BYTES_PER_MB: f64 = 1_048_576.0;
const PARTIAL_DOWNLOAD_EXTS: &[&str] = &["crdownload", "part", "tmp", "download"];

#[derive(Debug, Clone, PartialEq)]
pub enum WatcherAlert {
    LowBattery {
        percent: u8,
    },
    LowDiskSpace {
        mount: String,
        free_gb: f64,
    },
    NewDownload {
        file_name: String,
        size_bytes: u64,
    },
}

impl WatcherAlert {
    pub fn short_label(&self) -> String {
        match self {
            WatcherAlert::LowBattery { percent } => format!("Low battery ({}%)", percent),
            WatcherAlert::LowDiskSpace { mount, free_gb } => {
                format!("Low disk {} ({:.1} GB free)", mount, free_gb)
            }
            WatcherAlert::NewDownload { file_name, .. } => format!("Downloaded {}", file_name),
        }
    }

    pub fn message(&self) -> String {
        match self {
            WatcherAlert::LowBattery { percent } => format!(
                "Heads up: your battery is down to {} percent and discharging. Consider plugging in your charger.",
                percent
            ),
            WatcherAlert::LowDiskSpace { mount, free_gb } => format!(
                "Low disk space warning on drive {}: only {:.1} gigabytes remaining.",
                mount, free_gb
            ),
            WatcherAlert::NewDownload {
                file_name,
                size_bytes,
            } => {
                if *size_bytes >= 1_048_576 {
                    format!(
                        "New download finished: {} ({:.1} MB).",
                        file_name,
                        *size_bytes as f64 / BYTES_PER_MB
                    )
                } else {
                    format!(
                        "New download finished: {} ({} KB).",
                        file_name,
                        (*size_bytes / 1024).max(1)
                    )
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct WatcherConfig {
    pub battery_threshold_percent: f32,
    pub disk_min_free_gb: u64,
    pub downloads_dir: Option<PathBuf>,
}

impl Default for WatcherConfig {
    fn default() -> Self {
        Self {
            battery_threshold_percent: 20.0,
            disk_min_free_gb: 10,
            downloads_dir: default_downloads_dir(),
        }
    }
}

pub fn default_downloads_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join("Downloads"))
}

fn is_partial_download(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    PARTIAL_DOWNLOAD_EXTS.contains(&ext.to_lowercase().as_str())
}

fn snapshot_completed_files(dir: &Path) -> HashSet<PathBuf> {
    let mut files = HashSet::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return files;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() && !is_partial_download(&path) {
            files.insert(path);
        }
    }
    files
}

/// Stateful proactive monitor for battery level, drive free space, and new completed downloads.
pub struct SystemWatcher {
    config: WatcherConfig,
    battery_alert_active: bool,
    alerted_disks: HashSet<String>,
    known_downloads: HashSet<PathBuf>,
}

impl SystemWatcher {
    pub fn new(config: WatcherConfig) -> Self {
        let known_downloads = config
            .downloads_dir
            .as_deref()
            .filter(|d| d.exists())
            .map(snapshot_completed_files)
            .unwrap_or_default();

        Self {
            config,
            battery_alert_active: false,
            alerted_disks: HashSet::new(),
            known_downloads,
        }
    }

    /// Evaluate battery, disk space, and Downloads folder, returning only newly triggered alerts.
    pub fn poll(&mut self) -> Vec<WatcherAlert> {
        let mut alerts = Vec::new();
        self.poll_battery(&mut alerts);
        self.poll_disks(&mut alerts);
        self.poll_downloads(&mut alerts);
        alerts
    }

    /// Pure state-transition check for battery level with +5% hysteresis so alerts don't repeat.
    pub fn evaluate_battery_state(
        &mut self,
        percent: f32,
        is_discharging: bool,
    ) -> Option<WatcherAlert> {
        if is_discharging && percent <= self.config.battery_threshold_percent {
            if !self.battery_alert_active {
                self.battery_alert_active = true;
                return Some(WatcherAlert::LowBattery {
                    percent: percent.round().clamp(0.0, 100.0) as u8,
                });
            }
        } else if !is_discharging || percent >= self.config.battery_threshold_percent + 5.0 {
            self.battery_alert_active = false;
        }
        None
    }

    /// Pure state-transition check for a drive mount's free space.
    pub fn evaluate_disk_state(
        &mut self,
        mount: &str,
        available_bytes: u64,
        total_bytes: u64,
    ) -> Option<WatcherAlert> {
        if total_bytes == 0 || self.config.disk_min_free_gb == 0 {
            return None;
        }

        let min_bytes = self.config.disk_min_free_gb.saturating_mul(1_073_741_824);
        let recovery_bytes = min_bytes.saturating_add(1_073_741_824); // +1 GB hysteresis

        if available_bytes < min_bytes {
            if self.alerted_disks.insert(mount.to_string()) {
                return Some(WatcherAlert::LowDiskSpace {
                    mount: mount.to_string(),
                    free_gb: available_bytes as f64 / BYTES_PER_GB,
                });
            }
        } else if available_bytes >= recovery_bytes {
            self.alerted_disks.remove(mount);
        }
        None
    }

    /// Scan `downloads_dir` for newly completed files since the last poll.
    pub fn poll_downloads(&mut self, alerts: &mut Vec<WatcherAlert>) {
        let Some(ref dir) = self.config.downloads_dir else {
            return;
        };
        if !dir.exists() {
            return;
        }

        let current = snapshot_completed_files(dir);
        let mut newly_added: Vec<PathBuf> = current
            .difference(&self.known_downloads)
            .cloned()
            .collect();
        newly_added.sort();

        for path in newly_added {
            let size_bytes = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            let file_name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "file".to_string());

            alerts.push(WatcherAlert::NewDownload {
                file_name,
                size_bytes,
            });
        }

        self.known_downloads = current;
    }

    fn poll_battery(&mut self, alerts: &mut Vec<WatcherAlert>) {
        let Ok(manager) = starship_battery::Manager::new() else {
            return;
        };
        let Ok(batteries) = manager.batteries() else {
            return;
        };

        if let Some(b) = batteries.flatten().next() {
            let percent = b.state_of_charge().value * 100.0;
            let is_discharging = matches!(b.state(), starship_battery::State::Discharging);
            if let Some(alert) = self.evaluate_battery_state(percent, is_discharging) {
                alerts.push(alert);
            }
        }
    }

    fn poll_disks(&mut self, alerts: &mut Vec<WatcherAlert>) {
        let disks = Disks::new_with_refreshed_list();
        for disk in &disks {
            let mount = disk.mount_point().to_string_lossy().to_string();
            if let Some(alert) =
                self.evaluate_disk_state(&mount, disk.available_space(), disk.total_space())
            {
                alerts.push(alert);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_battery_watcher_hysteresis() {
        let mut watcher = SystemWatcher::new(WatcherConfig {
            battery_threshold_percent: 20.0,
            disk_min_free_gb: 10,
            downloads_dir: None,
        });

        assert!(watcher.evaluate_battery_state(25.0, true).is_none());
        assert_eq!(
            watcher.evaluate_battery_state(19.0, true),
            Some(WatcherAlert::LowBattery { percent: 19 })
        );
        // Should not spam again while still low
        assert!(watcher.evaluate_battery_state(18.0, true).is_none());
        // Plugged in resets alert state
        assert!(watcher.evaluate_battery_state(18.0, false).is_none());
        // Discharging low again re-triggers
        assert_eq!(
            watcher.evaluate_battery_state(17.0, true),
            Some(WatcherAlert::LowBattery { percent: 17 })
        );
    }

    #[test]
    fn test_disk_watcher_deduplicates_until_recovery() {
        let mut watcher = SystemWatcher::new(WatcherConfig {
            battery_threshold_percent: 20.0,
            disk_min_free_gb: 10,
            downloads_dir: None,
        });

        let gb = 1_073_741_824_u64;
        assert!(matches!(
            watcher.evaluate_disk_state("C:\\", 8 * gb, 500 * gb),
            Some(WatcherAlert::LowDiskSpace { .. })
        ));
        // Still low -> deduplicated
        assert!(watcher
            .evaluate_disk_state("C:\\", 7 * gb, 500 * gb)
            .is_none());
        // Freed above threshold + 1GB -> resets
        assert!(watcher
            .evaluate_disk_state("C:\\", 12 * gb, 500 * gb)
            .is_none());
        // Drops below again -> alerts again
        assert!(watcher
            .evaluate_disk_state("C:\\", 9 * gb, 500 * gb)
            .is_some());
    }

    #[test]
    fn test_downloads_watcher_ignores_baseline_and_partial_files() {
        let dir = tempdir().expect("tempdir");
        fs::write(dir.path().join("old_file.pdf"), b"existing").expect("write old");

        let mut watcher = SystemWatcher::new(WatcherConfig {
            downloads_dir: Some(dir.path().to_path_buf()),
            ..WatcherConfig::default()
        });

        // Baseline file must not alert
        let mut alerts = Vec::new();
        watcher.poll_downloads(&mut alerts);
        assert!(alerts.is_empty());

        // Partial download must be ignored until finished
        fs::write(dir.path().join("installer.exe.crdownload"), b"part").expect("write partial");
        watcher.poll_downloads(&mut alerts);
        assert!(alerts.is_empty());

        // Completed download triggers alert once
        fs::write(dir.path().join("installer.exe"), vec![b'x'; 2048]).expect("write complete");
        watcher.poll_downloads(&mut alerts);
        assert_eq!(
            alerts,
            vec![WatcherAlert::NewDownload {
                file_name: "installer.exe".to_string(),
                size_bytes: 2048,
            }]
        );

        // Next poll has no duplicate alert
        let mut next_alerts = Vec::new();
        watcher.poll_downloads(&mut next_alerts);
        assert!(next_alerts.is_empty());
    }
}
