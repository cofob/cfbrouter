use std::{collections::VecDeque, time::Instant};

#[cfg(not(target_os = "macos"))]
use tokio::{process::Command, time::timeout};

#[cfg(any(target_os = "macos", test))]
mod macos;
mod processes;

use crate::{
    config::{Config, IdlePolicy, ProfileConfig},
    storage::Control,
};

#[derive(Debug, Clone)]
pub struct Gate {
    pub ready: bool,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuCheck {
    Disabled,
    ColdStart,
    WarmProfile,
}

#[derive(Debug, Clone, Copy)]
struct HostSnapshot {
    user_idle: Option<bool>,
    cpu_percent: Option<u8>,
    free_memory_mb: Option<u64>,
    gpu: Option<(f32, u64)>,
}

pub struct HostMonitor {
    processes: processes::Processes,
    last_cpu: Option<(u64, u64)>,
    cpu_samples: VecDeque<(Instant, u8)>,
    last_sample: Option<Instant>,
}

impl HostMonitor {
    pub fn new() -> Self {
        Self {
            processes: processes::Processes::default(),
            last_cpu: None,
            cpu_samples: VecDeque::new(),
            last_sample: None,
        }
    }

    pub async fn gate(
        &mut self,
        config: &Config,
        profile: &ProfileConfig,
        control: &Control,
        gpu_check: GpuCheck,
    ) -> Gate {
        if control.stop_now {
            return blocked("stop_now");
        }
        if control.paused {
            return blocked("paused");
        }

        if control.force || !config.scheduling_checks {
            return ready_gate();
        }

        let now = Instant::now();
        if self
            .last_sample
            .is_none_or(|last| now.duration_since(last).as_secs() >= 1)
        {
            let (total, idle) = cpu_ticks();
            let own = self.processes.sample(profile.requires_gpu);
            if let Some((old_total, old_idle)) = self.last_cpu
                && total > old_total
            {
                let elapsed = total - old_total;
                let idle_elapsed = idle.saturating_sub(old_idle).min(elapsed);
                let percent = u8::try_from(
                    (elapsed - idle_elapsed)
                        .saturating_sub(own)
                        .saturating_mul(100)
                        / elapsed,
                )
                .unwrap_or(100);
                self.cpu_samples.push_back((now, percent));
            }
            self.last_cpu = Some((total, idle));
            self.last_sample = Some(now);
        }
        let cutoff = now.checked_sub(std::time::Duration::from_secs(config.sample_window_seconds));
        while self.cpu_samples.len() > 1
            && cutoff
                .is_some_and(|cutoff| self.cpu_samples.get(1).is_some_and(|(at, _)| *at < cutoff))
        {
            self.cpu_samples.pop_front();
        }

        let user_idle = if control.while_active || config.idle_policy == IdlePolicy::Dedicated {
            Some(true)
        } else {
            user_is_idle(config.user_idle_minutes).await
        };
        if user_idle != Some(true) {
            return blocked("user_active");
        }

        let avg_cpu = self.cpu_samples.front().and_then(|(first_sample, _)| {
            (now.duration_since(*first_sample).as_secs() >= config.sample_window_seconds).then(
                || {
                    let sum = self
                        .cpu_samples
                        .iter()
                        .map(|(_, load)| u64::from(*load))
                        .sum::<u64>();
                    u8::try_from(sum / u64::try_from(self.cpu_samples.len()).unwrap_or(1))
                        .unwrap_or(100)
                },
            )
        });
        let free_memory = free_system_memory_mb().await;
        let gpu = if gpu_check != GpuCheck::Disabled && profile.requires_gpu {
            gpu_snapshot(&profile.resource_group, free_memory, &self.processes).await
        } else {
            None
        };
        evaluate_snapshot(
            config,
            profile,
            control,
            HostSnapshot {
                user_idle,
                cpu_percent: avg_cpu,
                free_memory_mb: free_memory,
                gpu,
            },
            gpu_check,
        )
    }
}

// Once admitted, startup and request dispatch must not fail because the
// engine has allocated the resources that the cold-start check required.
pub async fn activity_gate(config: &Config, control: &Control) -> Gate {
    if control.stop_now {
        return blocked("stop_now");
    }
    if control.paused {
        return blocked("paused");
    }
    if config.scheduling_checks
        && !control.force
        && !control.while_active
        && config.idle_policy == IdlePolicy::User
        && user_is_idle(config.user_idle_minutes).await != Some(true)
    {
        return blocked("user_active");
    }
    ready_gate()
}

fn blocked(reason: &str) -> Gate {
    Gate {
        ready: false,
        reason: reason.to_owned(),
    }
}

fn evaluate_snapshot(
    config: &Config,
    profile: &ProfileConfig,
    control: &Control,
    snapshot: HostSnapshot,
    gpu_check: GpuCheck,
) -> Gate {
    if control.stop_now {
        return blocked("stop_now");
    }
    if control.paused {
        return blocked("paused");
    }
    if !control.while_active
        && config.idle_policy == IdlePolicy::User
        && snapshot.user_idle != Some(true)
    {
        return blocked("user_active");
    }
    if snapshot
        .cpu_percent
        .is_none_or(|cpu| f32::from(cpu) >= config.cpu_limit_percent)
    {
        return blocked("host_load");
    }
    if snapshot.free_memory_mb.is_none_or(|free| {
        free < config
            .min_system_memory_mb
            .max(profile.min_system_memory_mb)
    }) {
        return blocked("host_load");
    }
    let gpu_ready = match gpu_check {
        GpuCheck::Disabled => true,
        GpuCheck::WarmProfile => snapshot
            .gpu
            .is_some_and(|(utilization, _)| utilization < config.gpu_limit_percent),
        GpuCheck::ColdStart => snapshot.gpu.is_some_and(|(utilization, free_vram)| {
            utilization < config.gpu_limit_percent && free_vram >= profile.min_vram_mb
        }),
    };
    if profile.requires_gpu && !gpu_ready {
        return blocked("host_load");
    }
    ready_gate()
}

fn ready_gate() -> Gate {
    Gate {
        ready: true,
        reason: "idle".to_owned(),
    }
}

async fn gpu_snapshot(
    resource_group: &str,
    available_system_memory_mb: Option<u64>,
    processes: &processes::Processes,
) -> Option<(f32, u64)> {
    #[cfg(target_os = "macos")]
    {
        let _ = processes;
        macos::gpu_snapshot(resource_group, available_system_memory_mb).await
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = available_system_memory_mb;
        let index = resource_group
            .rsplit_once('-')
            .and_then(|(_, suffix)| suffix.parse::<u32>().ok())
            .unwrap_or(0);
        let command = Command::new("nvidia-smi")
            .args([
                format!("--id={index}"),
                "--query-gpu=utilization.gpu,memory.free".to_owned(),
                "--format=csv,noheader,nounits".to_owned(),
            ])
            .output();
        let (output, own) = tokio::join!(
            timeout(std::time::Duration::from_secs(2), command),
            processes.gpu_percent(index)
        );
        let output = output.ok()?.ok()?;
        if !output.status.success() {
            return None;
        }
        let line = std::str::from_utf8(&output.stdout).ok()?.lines().next()?;
        let mut fields = line.split(',').map(str::trim);
        let total = fields.next()?.parse::<f32>().ok()?;
        Some(((total - own).max(0.), fields.next()?.parse().ok()?))
    }
}

#[allow(clippy::unused_async)]
async fn free_system_memory_mb() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let contents = std::fs::read_to_string("/proc/meminfo").ok()?;
        let line = contents
            .lines()
            .find(|line| line.starts_with("MemAvailable:"))?;
        line.split_whitespace()
            .nth(1)?
            .parse::<u64>()
            .ok()
            .map(|kb| kb / 1024)
    }
    #[cfg(target_os = "macos")]
    {
        macos::free_system_memory_mb().await
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut status = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..unsafe { std::mem::zeroed() }
        };
        if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
            return None;
        }
        Some(status.ullAvailPhys / (1024 * 1024))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        None
    }
}

#[cfg(target_os = "linux")]
fn cpu_ticks() -> (u64, u64) {
    let Ok(contents) = std::fs::read_to_string("/proc/stat") else {
        return (0, 0);
    };
    let Some(line) = contents.lines().find(|line| line.starts_with("cpu ")) else {
        return (0, 0);
    };
    let values: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|value| value.parse().ok())
        .collect();
    if values.len() < 4 {
        return (0, 0);
    }
    let total = values.iter().take(8).sum();
    (
        total,
        values[3].saturating_add(values.get(4).copied().unwrap_or(0)),
    )
}

#[cfg(windows)]
fn cpu_ticks() -> (u64, u64) {
    use windows_sys::Win32::{Foundation::FILETIME, System::Threading::GetSystemTimes};
    let mut idle = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
        return (0, 0);
    }
    let idle = filetime_value(idle);
    let kernel = filetime_value(kernel);
    let user = filetime_value(user);
    (kernel.saturating_add(user), idle)
}

#[cfg(target_os = "macos")]
fn cpu_ticks() -> (u64, u64) {
    macos::cpu_ticks()
}

#[cfg(windows)]
fn filetime_value(value: windows_sys::Win32::Foundation::FILETIME) -> u64 {
    (u64::from(value.dwHighDateTime) << 32) | u64::from(value.dwLowDateTime)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn cpu_ticks() -> (u64, u64) {
    (0, 0)
}

#[cfg(target_os = "linux")]
async fn user_is_idle(idle_minutes: u64) -> Option<bool> {
    let listing = timeout(
        std::time::Duration::from_secs(2),
        Command::new("loginctl")
            .args(["list-sessions", "--no-legend", "--no-pager"])
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !listing.status.success() {
        return x11_idle(idle_minutes).await;
    }
    let session_ids: Vec<&str> = std::str::from_utf8(&listing.stdout)
        .ok()?
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .collect();
    let mut active_idle_since: Vec<(Option<String>, Option<String>)> = Vec::new();
    for session_id in session_ids {
        let response = timeout(
            std::time::Duration::from_secs(2),
            Command::new("loginctl")
                .args([
                    "show-session",
                    session_id,
                    "--no-pager",
                    "-p",
                    "Active",
                    "-p",
                    "IdleHint",
                    "-p",
                    "IdleSinceHintMonotonic",
                ])
                .output(),
        )
        .await
        .ok()?
        .ok()?;
        if !response.status.success() {
            continue;
        }
        let text = std::str::from_utf8(&response.stdout).ok()?;
        let props: std::collections::HashMap<String, String> = text
            .lines()
            .filter_map(|line| {
                line.split_once('=')
                    .map(|(key, value)| (key.to_owned(), value.to_owned()))
            })
            .collect();
        if props.get("Active").map(String::as_str) == Some("yes") {
            active_idle_since.push((
                props.get("IdleHint").cloned(),
                props.get("IdleSinceHintMonotonic").cloned(),
            ));
        }
    }
    if active_idle_since.len() != 1 {
        return x11_idle(idle_minutes).await;
    }
    let (Some(idle_hint), Some(since)) = &active_idle_since[0] else {
        return None;
    };
    if idle_hint != "yes" {
        return Some(false);
    }
    let since: u64 = since.parse().ok()?;
    let uptime = std::fs::read_to_string("/proc/uptime").ok()?;
    let now_usec = parse_uptime_micros(uptime.split_whitespace().next()?)?;
    Some(now_usec.saturating_sub(since) >= idle_minutes.saturating_mul(60_000_000))
}

#[cfg(target_os = "linux")]
fn parse_uptime_micros(raw: &str) -> Option<u64> {
    let (seconds, fraction) = raw.split_once('.').unwrap_or((raw, ""));
    let seconds = seconds.parse::<u64>().ok()?;
    let mut padded = fraction.chars().take(6).collect::<String>();
    while padded.len() < 6 {
        padded.push('0');
    }
    let micros = if padded.is_empty() {
        0
    } else {
        padded.parse::<u64>().ok()?
    };
    Some(seconds.saturating_mul(1_000_000).saturating_add(micros))
}

#[cfg(target_os = "linux")]
async fn x11_idle(idle_minutes: u64) -> Option<bool> {
    std::env::var_os("DISPLAY")?;
    let output = timeout(
        std::time::Duration::from_secs(2),
        Command::new("xprintidle").output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    let milliseconds: u64 = std::str::from_utf8(&output.stdout)
        .ok()?
        .trim()
        .parse()
        .ok()?;
    Some(milliseconds >= idle_minutes.saturating_mul(60_000))
}

#[cfg(windows)]
async fn user_is_idle(idle_minutes: u64) -> Option<bool> {
    use windows_sys::Win32::{
        System::SystemInformation::GetTickCount,
        UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO},
    };
    let mut info = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    if unsafe { GetLastInputInfo(&mut info) } == 0 {
        return None;
    }
    let elapsed_ms = u64::from(unsafe { GetTickCount().wrapping_sub(info.dwTime) });
    Some(elapsed_ms >= idle_minutes.saturating_mul(60_000))
}

#[cfg(target_os = "macos")]
async fn user_is_idle(idle_minutes: u64) -> Option<bool> {
    tokio::task::spawn_blocking(move || macos::user_is_idle(idle_minutes))
        .await
        .ok()?
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
async fn user_is_idle(_idle_minutes: u64) -> Option<bool> {
    None
}

#[cfg(test)]
mod tests {
    use super::{GpuCheck, HostSnapshot, evaluate_snapshot};
    use crate::{
        config::{Config, IdlePolicy, ProfileConfig},
        storage::Control,
    };

    fn setup() -> (Config, ProfileConfig, Control) {
        let config = Config {
            idle_policy: IdlePolicy::User,
            cpu_limit_percent: 20.0,
            gpu_limit_percent: 10.0,
            min_system_memory_mb: 1024,
            ..Config::default()
        };
        let profile = ProfileConfig {
            id: "test".to_owned(),
            requires_gpu: true,
            min_vram_mb: 4096,
            min_system_memory_mb: 512,
            ..ProfileConfig::default()
        };
        (config, profile, Control::default())
    }

    fn snapshot(
        user_idle: Option<bool>,
        cpu: Option<u8>,
        memory: Option<u64>,
        gpu: Option<(f32, u64)>,
    ) -> HostSnapshot {
        HostSnapshot {
            user_idle,
            cpu_percent: cpu,
            free_memory_mb: memory,
            gpu,
        }
    }

    fn ready(
        config: &Config,
        profile: &ProfileConfig,
        control: &Control,
        snapshot: HostSnapshot,
        check: GpuCheck,
    ) -> bool {
        evaluate_snapshot(config, profile, control, snapshot, check).ready
    }

    #[test]
    fn user_policy_requires_confirmed_idle() {
        let (config, profile, control) = setup();
        assert_eq!(
            evaluate_snapshot(
                &config,
                &profile,
                &control,
                snapshot(None, Some(1), Some(4096), None),
                GpuCheck::Disabled
            )
            .reason,
            "user_active"
        );
        assert_eq!(
            evaluate_snapshot(
                &config,
                &profile,
                &control,
                snapshot(Some(false), Some(1), Some(4096), None),
                GpuCheck::Disabled
            )
            .reason,
            "user_active"
        );
        assert!(ready(
            &config,
            &profile,
            &control,
            snapshot(Some(true), Some(1), Some(4096), None),
            GpuCheck::Disabled
        ));
    }

    #[tokio::test]
    async fn force_and_disabled_checks_skip_all_sensors_but_respect_stop() {
        let (mut config, mut profile, mut control) = setup();
        profile.min_vram_mb = u64::MAX;
        config.min_system_memory_mb = u64::MAX;
        for force in [true, false] {
            config.scheduling_checks = force;
            control.force = force;
            control.paused = false;
            control.stop_now = false;
            let mut monitor = super::HostMonitor::new();
            let check = GpuCheck::ColdStart;
            assert!(monitor.gate(&config, &profile, &control, check).await.ready);
            assert!(monitor.last_sample.is_none());
            control.paused = true;
            assert_eq!(
                monitor
                    .gate(&config, &profile, &control, check)
                    .await
                    .reason,
                "paused"
            );
            control.stop_now = true;
            assert_eq!(
                monitor
                    .gate(&config, &profile, &control, check)
                    .await
                    .reason,
                "stop_now"
            );
        }
    }

    #[tokio::test]
    async fn high_load_blocks_new_offers_but_not_admitted_work() {
        let (mut config, profile, mut control) = setup();
        config.idle_policy = IdlePolicy::Dedicated;
        let loaded = snapshot(Some(true), Some(99), Some(0), Some((100., 0)));
        assert_eq!(
            evaluate_snapshot(&config, &profile, &control, loaded, GpuCheck::WarmProfile).reason,
            "host_load"
        );
        assert!(super::activity_gate(&config, &control).await.ready);
        control.paused = true;
        assert_eq!(
            super::activity_gate(&config, &control).await.reason,
            "paused"
        );
        control.stop_now = true;
        assert_eq!(
            super::activity_gate(&config, &control).await.reason,
            "stop_now"
        );
    }

    #[test]
    fn while_active_only_skips_user_idle() {
        let (config, profile, mut control) = setup();
        control.while_active = true;
        let gate = |control: &Control, cpu, memory, gpu| {
            evaluate_snapshot(
                &config,
                &profile,
                control,
                snapshot(Some(false), Some(cpu), Some(memory), Some((gpu, 8192))),
                GpuCheck::ColdStart,
            )
        };
        assert!(gate(&control, 1, 4096, 1.0).ready);
        assert_eq!(gate(&control, 99, 4096, 1.0).reason, "host_load");
        assert_eq!(gate(&control, 1, 0, 1.0).reason, "host_load");
        assert!(!gate(&control, 1, 4096, 99.0).ready);
        control.paused = true;
        assert_eq!(gate(&control, 1, 4096, 1.0).reason, "paused");
        control.stop_now = true;
        assert_eq!(gate(&control, 1, 4096, 1.0).reason, "stop_now");
    }

    #[test]
    fn dedicated_policy_does_not_require_a_user_idle_sensor() {
        let (mut config, profile, control) = setup();
        config.idle_policy = IdlePolicy::Dedicated;
        assert!(ready(
            &config,
            &profile,
            &control,
            snapshot(None, Some(1), Some(4096), None),
            GpuCheck::Disabled
        ));
    }

    #[test]
    fn cpu_memory_and_gpu_thresholds_are_strict() {
        let (config, profile, control) = setup();
        assert!(!ready(
            &config,
            &profile,
            &control,
            snapshot(Some(true), Some(20), Some(4096), Some((1.0, 8192))),
            GpuCheck::ColdStart
        ));
        assert!(!ready(
            &config,
            &profile,
            &control,
            snapshot(Some(true), Some(1), Some(1023), Some((1.0, 8192))),
            GpuCheck::ColdStart
        ));
        assert!(!ready(
            &config,
            &profile,
            &control,
            snapshot(Some(true), Some(1), Some(4096), Some((10.0, 8192))),
            GpuCheck::ColdStart
        ));
        assert!(!ready(
            &config,
            &profile,
            &control,
            snapshot(Some(true), Some(1), Some(4096), Some((1.0, 4095))),
            GpuCheck::ColdStart
        ));
        assert!(ready(
            &config,
            &profile,
            &control,
            snapshot(Some(true), Some(1), Some(4096), Some((1.0, 4096))),
            GpuCheck::ColdStart
        ));
    }

    #[test]
    fn warm_profile_does_not_recheck_its_reserved_vram() {
        let (config, profile, control) = setup();
        assert!(!ready(
            &config,
            &profile,
            &control,
            snapshot(Some(true), Some(1), Some(4096), Some((1.0, 0))),
            GpuCheck::ColdStart
        ));
        assert!(ready(
            &config,
            &profile,
            &control,
            snapshot(Some(true), Some(1), Some(4096), Some((1.0, 0))),
            GpuCheck::WarmProfile
        ));
    }

    #[test]
    fn pause_and_stop_now_take_priority() {
        let (config, profile, mut control) = setup();
        control.paused = true;
        assert_eq!(
            evaluate_snapshot(
                &config,
                &profile,
                &control,
                snapshot(Some(true), Some(1), Some(4096), Some((1.0, 8192))),
                GpuCheck::ColdStart
            )
            .reason,
            "paused"
        );
        control.stop_now = true;
        assert_eq!(
            evaluate_snapshot(
                &config,
                &profile,
                &control,
                snapshot(Some(true), Some(1), Some(4096), Some((1.0, 8192))),
                GpuCheck::ColdStart
            )
            .reason,
            "stop_now"
        );
    }
}
