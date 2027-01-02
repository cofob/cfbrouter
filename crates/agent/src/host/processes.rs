//! Attribute only the agent and its descendants. A separately managed server
//! can serve other clients, so its work must still count as host load.
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Processes {
    ticks: HashMap<u32, u64>,
    #[cfg(windows)]
    gpu: Option<windows::Gpu>,
}

impl Processes {
    pub(super) fn sample(&mut self, gpu: bool) -> u64 {
        let next = snapshot();
        let delta = cpu_delta(&self.ticks, &next);
        self.ticks = next;
        #[cfg(windows)]
        if gpu {
            if self.gpu.is_none() {
                self.gpu = windows::Gpu::open();
            }
            if let Some(counters) = &mut self.gpu {
                counters.sample(&self.ticks);
            }
        }
        #[cfg(not(windows))]
        let _ = gpu;
        delta
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) async fn gpu_percent(&self, index: u32) -> f32 {
        if self.ticks.len() < 2 {
            return 0.;
        }
        #[cfg(windows)]
        {
            let Some(gpu) = &self.gpu else {
                return 0.;
            };
            if gpu.usage.is_empty() {
                return 0.;
            }
            let Some(pids) = smi(&[
                &format!("--id={index}"),
                "--query-compute-apps=pid",
                "--format=csv,noheader,nounits",
            ])
            .await
            else {
                return 0.;
            };
            let mut engines = HashMap::<&str, u32>::new();
            for pid in pids.lines().filter_map(|s| s.trim().parse::<u32>().ok()) {
                if let Some(entries) = gpu.usage.get(&pid) {
                    for (engine, value) in entries {
                        *engines.entry(engine).or_default() += value;
                    }
                }
            }
            f32::from(
                u8::try_from(engines.values().max().copied().unwrap_or_default().min(100))
                    .unwrap_or_default(),
            )
        }
        #[cfg(not(windows))]
        {
            let Some(rows) = smi(&["pmon", "-i", &index.to_string(), "-s", "u", "-c", "1"]).await
            else {
                return 0.;
            };
            pmon_percent(&rows, &self.ticks)
        }
    }
}

fn cpu_delta(previous: &HashMap<u32, u64>, current: &HashMap<u32, u64>) -> u64 {
    current
        .iter()
        .filter_map(|(pid, ticks)| previous.get(pid).map(|old| ticks.saturating_sub(*old)))
        .sum()
}

#[cfg(not(target_os = "macos"))]
async fn smi(args: &[&str]) -> Option<String> {
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        tokio::process::Command::new("nvidia-smi")
            .args(args)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(any(test, not(any(windows, target_os = "macos"))))]
fn pmon_percent(rows: &str, owned: &HashMap<u32, u64>) -> f32 {
    rows.lines()
        .filter_map(|line| {
            let mut cols = line.split_whitespace();
            let pid = cols.nth(1)?.parse::<u32>().ok()?;
            let sm = cols.nth(1)?.parse::<u8>().ok()?;
            owned.contains_key(&pid).then_some(f32::from(sm))
        })
        .sum::<f32>()
        .min(100.)
}

#[cfg(any(windows, target_os = "linux", test))]
fn descendants(root: u32, parents: &[(u32, u32)]) -> Vec<u32> {
    let mut ids = vec![root];
    let mut pos = 0;
    while let Some(&id) = ids.get(pos) {
        for &(child, parent) in parents {
            if parent == id && !ids.contains(&child) {
                ids.push(child);
            }
        }
        pos += 1;
    }
    ids
}

#[cfg(target_os = "linux")]
fn snapshot() -> HashMap<u32, u64> {
    let mut parents = Vec::new();
    let mut ticks = HashMap::new();
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|v| v.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let Some((_, tail)) = stat.rsplit_once(')') else {
            continue;
        };
        let mut fields = tail.split_whitespace();
        let Some(parent) = fields.nth(1).and_then(|s| s.parse().ok()) else {
            continue;
        };
        let Some(user) = fields.nth(9).and_then(|s| s.parse::<u64>().ok()) else {
            continue;
        };
        let Some(kernel) = fields.next().and_then(|s| s.parse::<u64>().ok()) else {
            continue;
        };
        parents.push((pid, parent));
        ticks.insert(pid, user + kernel);
    }
    descendants(std::process::id(), &parents)
        .into_iter()
        .filter_map(|pid| Some((pid, *ticks.get(&pid)?)))
        .collect()
}

#[cfg(target_os = "macos")]
fn snapshot() -> HashMap<u32, u64> {
    let mut ticks = HashMap::new();
    let mut pending = vec![std::process::id().cast_signed()];
    while let Some(pid) = pending.pop() {
        if pid <= 0 || ticks.contains_key(&pid.cast_unsigned()) {
            continue;
        }
        let mut children = [0i32; 256];
        // SAFETY: libproc receives initialized buffers and their sizes in bytes.
        unsafe {
            let mut info: libc::proc_taskinfo = std::mem::zeroed();
            let size = i32::try_from(size_of_val(&info)).unwrap();
            if libc::proc_pidinfo(pid, libc::PROC_PIDTASKINFO, 0, (&raw mut info).cast(), size)
                != size
            {
                continue;
            }
            // Darwin HOST_CPU_LOAD_INFO uses 100 ticks per second.
            ticks.insert(
                pid.cast_unsigned(),
                (info.pti_total_user + info.pti_total_system) / 10_000_000,
            );
            let n = libc::proc_listchildpids(
                pid,
                children.as_mut_ptr().cast(),
                i32::try_from(size_of_val(&children)).unwrap(),
            );
            pending.extend(
                children
                    .into_iter()
                    .take(usize::try_from(n).unwrap_or_default()),
            );
        }
    }
    ticks
}

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows::snapshot;
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn snapshot() -> HashMap<u32, u64> {
    HashMap::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_subtract_measured_work_from_the_agent_tree() {
        let ids = descendants(2, &[(5, 4), (1, 0), (2, 1), (3, 1), (4, 2)]);
        assert_eq!(ids, [2, 4, 5]);
        let old = HashMap::from([(2, 100), (4, 400), (6, 700)]);
        let new = HashMap::from([(2, 120), (4, 450), (5, 300)]);
        assert_eq!(cpu_delta(&old, &new), 70);
        assert_eq!(
            pmon_percent("# gpu pid type sm\n0 3 C 52\n0 5 C 37\n0 4 C -", &new),
            37.
        );
    }
}
