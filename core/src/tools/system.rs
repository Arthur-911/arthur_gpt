use crate::permissions::PermissionLevel;
use crate::tools::Tool;
use anyhow::{Context, Result};
use async_trait::async_trait;
use schemars::{schema_for, JsonSchema};
use serde::Deserialize;
use sysinfo::{Disks, ProcessesToUpdate, System};

fn format_bytes(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    const TB: u64 = 1024 * GB;

    if bytes >= TB {
        format!("{:.2} TB", bytes as f64 / TB as f64)
    } else if bytes >= GB {
        format!("{:.2} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.2} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.2} KB", bytes as f64 / KB as f64)
    } else {
        format!("{} B", bytes)
    }
}

// ---------------------------------------------------------------------------
// 1. disk_usage
// ---------------------------------------------------------------------------
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EmptyArgs {}

pub struct DiskUsageTool;

#[async_trait]
impl Tool for DiskUsageTool {
    fn name(&self) -> &str {
        "disk_usage"
    }

    fn description(&self) -> &str {
        "Check disk usage, available space, and capacity across all mounted drives."
    }

    fn schema(&self) -> serde_json::Value {
        serde_json::to_value(schema_for!(EmptyArgs)).unwrap_or_default()
    }

    fn permission(&self) -> PermissionLevel {
        PermissionLevel::Safe
    }

    async fn run(&self, _args: serde_json::Value) -> Result<String> {
        let disks = Disks::new_with_refreshed_list();
        if disks.is_empty() {
            return Ok("No disks detected on system.".to_string());
        }

        let mut lines = Vec::new();
        lines.push("System Storage Drives:".to_string());
        for disk in &disks {
            let total = disk.total_space();
            let available = disk.available_space();
            let used = total.saturating_sub(available);
            let percent = if total > 0 {
                (used as f64 / total as f64) * 100.0
            } else {
                0.0
            };

            lines.push(format!(
                "  - Drive {:?} (Mount: {:?}): {} used / {} total ({:.1}% used, {} free, fs: {:?})",
                disk.name().to_string_lossy(),
                disk.mount_point().display(),
                format_bytes(used),
                format_bytes(total),
                percent,
                format_bytes(available),
                disk.file_system().to_string_lossy()
            ));
        }

        Ok(lines.join("\n"))
    }
}

// ---------------------------------------------------------------------------
// 2. list_processes
// ---------------------------------------------------------------------------
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListProcessesArgs {
    #[schemars(description = "Optional max number of processes to return (default 10, max 30)")]
    limit: Option<usize>,
    #[schemars(description = "Optional sort field: 'cpu' or 'memory' (default 'memory')")]
    sort_by: Option<String>,
}

pub struct ListProcessesTool;

#[async_trait]
impl Tool for ListProcessesTool {
    fn name(&self) -> &str {
        "list_processes"
    }

    fn description(&self) -> &str {
        "List top running processes sorted by memory or CPU usage."
    }

    fn schema(&self) -> serde_json::Value {
        serde_json::to_value(schema_for!(ListProcessesArgs)).unwrap_or_default()
    }

    fn permission(&self) -> PermissionLevel {
        PermissionLevel::Safe
    }

    async fn run(&self, args: serde_json::Value) -> Result<String> {
        let args: ListProcessesArgs = serde_json::from_value(args)
            .context("Invalid arguments for list_processes")?;

        let mut sys = System::new();
        sys.refresh_processes(ProcessesToUpdate::All, true);

        // Sleep briefly and refresh again to get accurate CPU %
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        sys.refresh_processes(ProcessesToUpdate::All, true);

        let sort_by = args.sort_by.unwrap_or_else(|| "memory".to_string()).to_lowercase();
        let limit = args.limit.unwrap_or(10).clamp(1, 30);

        let mut procs: Vec<_> = sys.processes().values().collect();
        if sort_by == "cpu" {
            procs.sort_by(|a, b| b.cpu_usage().partial_cmp(&a.cpu_usage()).unwrap_or(std::cmp::Ordering::Equal));
        } else {
            procs.sort_by_key(|a| std::cmp::Reverse(a.memory()));
        }

        let mut lines = Vec::new();
        lines.push(format!("Top {} processes by {}:", limit, sort_by));
        for p in procs.into_iter().take(limit) {
            lines.push(format!(
                "  - PID {}: {} | CPU: {:.1}% | RAM: {}",
                p.pid(),
                p.name().to_string_lossy(),
                p.cpu_usage(),
                format_bytes(p.memory())
            ));
        }

        Ok(lines.join("\n"))
    }
}

// ---------------------------------------------------------------------------
// 3. battery_status
// ---------------------------------------------------------------------------
pub struct BatteryStatusTool;

#[async_trait]
impl Tool for BatteryStatusTool {
    fn name(&self) -> &str {
        "battery_status"
    }

    fn description(&self) -> &str {
        "Check laptop battery percentage, power state, and charging status."
    }

    fn schema(&self) -> serde_json::Value {
        serde_json::to_value(schema_for!(EmptyArgs)).unwrap_or_default()
    }

    fn permission(&self) -> PermissionLevel {
        PermissionLevel::Safe
    }

    async fn run(&self, _args: serde_json::Value) -> Result<String> {
        let manager = match starship_battery::Manager::new() {
            Ok(m) => m,
            Err(e) => return Ok(format!("Battery manager unavailable on this device: {}", e)),
        };

        let mut found = false;
        let mut lines = Vec::new();

        if let Ok(batteries) = manager.batteries() {
            for (idx, battery) in batteries.enumerate() {
                if let Ok(b) = battery {
                    found = true;
                    let percentage = (b.state_of_charge().value * 100.0).round();
                    let state = format!("{:?}", b.state());
                    let health = (b.state_of_health().value * 100.0).round();
                    lines.push(format!(
                        "Battery #{}: {}% | State: {} | Health: {}%",
                        idx + 1,
                        percentage,
                        state,
                        health
                    ));
                }
            }
        }

        if !found {
            Ok("No battery detected (system is operating on AC power or is a desktop).".to_string())
        } else {
            Ok(lines.join("\n"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_system_tools_execute_safely() {
        let disk_tool = DiskUsageTool;
        assert_eq!(disk_tool.permission(), PermissionLevel::Safe);
        let disk_out = disk_tool.run(serde_json::json!({})).await.expect("disk_usage");
        assert!(!disk_out.is_empty());

        let proc_tool = ListProcessesTool;
        assert_eq!(proc_tool.permission(), PermissionLevel::Safe);
        let proc_out = proc_tool
            .run(serde_json::json!({ "limit": 5, "sort_by": "memory" }))
            .await
            .expect("list_processes");
        assert!(proc_out.contains("Top"));

        let bat_tool = BatteryStatusTool;
        assert_eq!(bat_tool.permission(), PermissionLevel::Safe);
        let bat_out = bat_tool.run(serde_json::json!({})).await.expect("battery_status");
        assert!(!bat_out.is_empty());
    }
}
