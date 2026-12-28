#[cfg(target_os = "macos")]
use std::{process::Stdio, sync::OnceLock, time::Duration};

#[cfg(target_os = "macos")]
use tokio::{io::AsyncWriteExt, process::Command, time::timeout};

#[cfg(target_os = "macos")]
pub(super) fn cpu_ticks() -> (u64, u64) {
    static HOST: OnceLock<libc::mach_port_t> = OnceLock::new();
    let host = *HOST.get_or_init(|| unsafe { mach2::mach_init::mach_host_self() });
    let mut info: libc::host_cpu_load_info_data_t = unsafe { std::mem::zeroed() };
    let mut count = libc::HOST_CPU_LOAD_INFO_COUNT;
    let result = unsafe {
        libc::host_statistics(
            host,
            libc::HOST_CPU_LOAD_INFO,
            (&raw mut info).cast(),
            &raw mut count,
        )
    };
    if result != libc::KERN_SUCCESS || count < libc::HOST_CPU_LOAD_INFO_COUNT {
        return (0, 0);
    }
    let ticks = info.cpu_ticks.map(u64::from);
    (
        ticks.iter().copied().fold(0, u64::saturating_add),
        ticks[usize::try_from(libc::CPU_STATE_IDLE).expect("CPU state index")],
    )
}

#[cfg(target_os = "macos")]
pub(super) async fn free_system_memory_mb() -> Option<u64> {
    let command = Command::new("/usr/bin/vm_stat").output();
    let output = timeout(Duration::from_secs(2), command).await.ok()?.ok()?;
    if !output.status.success() {
        return None;
    }
    let text = std::str::from_utf8(&output.stdout).ok()?;
    parse_vm_stat_memory_mb(text)
}

#[cfg(target_os = "macos")]
pub(super) async fn gpu_snapshot(
    resource_group: &str,
    available_system_memory_mb: Option<u64>,
) -> Option<(f32, u64)> {
    let index = resource_group
        .rsplit_once('-')
        .and_then(|(_, suffix)| suffix.parse::<usize>().ok())
        .unwrap_or(0);
    let utilization = macos_gpu_utilization(index).await?;
    // Apple Silicon GPUs use shared system memory. The cold-start gate
    // compares this available amount with the profile's minimum VRAM.
    Some((utilization, available_system_memory_mb?))
}

#[cfg(target_os = "macos")]
async fn macos_gpu_utilization(index: usize) -> Option<f32> {
    let ioreg = Command::new("/usr/sbin/ioreg")
        .args(["-r", "-d", "1", "-c", "IOAccelerator", "-l", "-a"])
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let ioreg = timeout(Duration::from_secs(2), ioreg.wait_with_output())
        .await
        .ok()?
        .ok()?;
    if !ioreg.status.success() {
        return None;
    }

    let selector = format!("{index}.PerformanceStatistics");
    let mut converter = Command::new("/usr/bin/plutil")
        .args(["-extract", selector.as_str(), "json", "-o", "-", "--", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut stdin = converter.stdin.take()?;
    timeout(Duration::from_secs(2), stdin.write_all(&ioreg.stdout))
        .await
        .ok()?
        .ok()?;
    drop(stdin);
    let json = timeout(Duration::from_secs(2), converter.wait_with_output())
        .await
        .ok()?
        .ok()?;
    if !json.status.success() {
        return None;
    }
    let value = serde_json::from_slice(&json.stdout).ok()?;
    parse_gpu_statistics(&value)
}

#[cfg(target_os = "macos")]
pub(super) fn user_is_idle(idle_minutes: u64) -> Option<bool> {
    // CombinedSessionState plus AnyInputEventType includes keyboard, mouse,
    // and tablet input from the active macOS session.
    let seconds = unsafe { CGEventSourceSecondsSinceLastEventType(0, u32::MAX) };
    if !seconds.is_finite() || seconds < 0.0 {
        return None;
    }
    let idle_time = Duration::try_from_secs_f64(seconds).ok()?;
    Some(idle_time >= Duration::from_secs(idle_minutes.saturating_mul(60)))
}

#[cfg(target_os = "macos")]
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventSourceSecondsSinceLastEventType(state_id: i32, event_type: u32) -> f64;
}

fn parse_vm_stat_memory_mb(contents: &str) -> Option<u64> {
    let page_size = contents
        .split_once("page size of ")?
        .1
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?;
    let free = vm_stat_pages(contents, "Pages free:")?;
    let reclaimable = [
        vm_stat_pages(contents, "Pages inactive:").unwrap_or(0),
        vm_stat_pages(contents, "Pages speculative:").unwrap_or(0),
        vm_stat_pages(contents, "Pages purgeable:").unwrap_or(0),
    ]
    .into_iter()
    .fold(free, u64::saturating_add);
    reclaimable
        .checked_mul(page_size)
        .map(|bytes| bytes / (1024 * 1024))
}

fn vm_stat_pages(contents: &str, label: &str) -> Option<u64> {
    contents
        .lines()
        .find_map(|line| line.trim().strip_prefix(label))?
        .trim()
        .trim_end_matches('.')
        .parse()
        .ok()
}

fn parse_gpu_statistics(value: &serde_json::Value) -> Option<f32> {
    let statistics = value.as_object()?;
    let utilization = statistics
        .get("Device Utilization %")
        .and_then(json_gpu_percent)
        .or_else(|| {
            ["Renderer Utilization %", "Tiler Utilization %"]
                .into_iter()
                .filter_map(|key| statistics.get(key).and_then(json_gpu_percent))
                .reduce(f32::max)
        })?;
    (utilization.is_finite() && (0.0..=100.0).contains(&utilization)).then_some(utilization)
}

fn json_gpu_percent(value: &serde_json::Value) -> Option<f32> {
    value.as_number()?.to_string().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::{parse_gpu_statistics, parse_vm_stat_memory_mb};

    #[test]
    fn vm_stat_counts_available_and_reclaimable_memory() {
        let output = "Mach Virtual Memory Statistics: (page size of 16384 bytes)\n\
                     Pages free: 32.\n\
                     Pages inactive: 16.\n\
                     Pages speculative: 8.\n\
                     Pages purgeable: 8.\n";
        assert_eq!(parse_vm_stat_memory_mb(output), Some(1));
        assert_eq!(parse_vm_stat_memory_mb("invalid"), None);
    }

    #[test]
    fn ioreg_statistics_use_device_or_maximum_engine_utilization() {
        let device = serde_json::json!({"Device Utilization %": 12});
        assert_eq!(parse_gpu_statistics(&device), Some(12.0));

        let engines = serde_json::json!({
            "Renderer Utilization %": 17,
            "Tiler Utilization %": 39
        });
        assert_eq!(parse_gpu_statistics(&engines), Some(39.0));

        let invalid = serde_json::json!({"Device Utilization %": 101});
        assert_eq!(parse_gpu_statistics(&invalid), None);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn macos_reports_cpu_and_available_memory() {
        let (total, idle) = super::cpu_ticks();
        assert!(total > 0);
        assert!(idle <= total);
        assert!(
            super::free_system_memory_mb()
                .await
                .is_some_and(|mb| mb > 0)
        );
        // CI may not have an interactive desktop session or an Apple GPU.
        let _ = super::user_is_idle(1);
        let _ = super::gpu_snapshot("apple-gpu", Some(1)).await;
    }
}
