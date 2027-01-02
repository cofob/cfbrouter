use super::super::filetime_value;
use std::{
    collections::HashMap,
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{
        Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE},
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
            Performance::{
                PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_LONG, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA,
                PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData,
                PdhGetFormattedCounterArrayW, PdhOpenQueryW,
            },
            Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
        },
    },
    core::w,
};

pub(super) fn snapshot() -> HashMap<u32, u64> {
    let mut parents = Vec::new();
    // SAFETY: The record contains its size and the snapshot is closed after enumeration.
    unsafe {
        let handle = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if handle != INVALID_HANDLE_VALUE {
            let mut entry = PROCESSENTRY32W {
                dwSize: u32::try_from(size_of::<PROCESSENTRY32W>()).unwrap(),
                ..Default::default()
            };
            let mut valid = Process32FirstW(handle, &raw mut entry);
            while valid != 0 {
                parents.push((entry.th32ProcessID, entry.th32ParentProcessID));
                valid = Process32NextW(handle, &raw mut entry);
            }
            CloseHandle(handle);
        }
    }
    super::descendants(std::process::id(), &parents)
        .into_iter()
        .filter_map(|pid| {
            let mut start = FILETIME::default();
            let mut exit = FILETIME::default();
            let mut kernel = FILETIME::default();
            let mut user = FILETIME::default();
            // SAFETY: OpenProcess returns an owned handle, and all four outputs remain live.
            unsafe {
                let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
                if process.is_null() {
                    return None;
                }
                let valid = GetProcessTimes(
                    process,
                    &raw mut start,
                    &raw mut exit,
                    &raw mut kernel,
                    &raw mut user,
                );
                CloseHandle(process);
                (valid != 0).then(|| (pid, filetime_value(kernel) + filetime_value(user)))
            }
        })
        .collect()
}

pub(super) struct Gpu {
    query: PDH_HQUERY,
    counter: PDH_HCOUNTER,
    pub(super) usage: HashMap<u32, Vec<(String, u32)>>,
}

impl Drop for Gpu {
    fn drop(&mut self) {
        // SAFETY: The query owns the counter and is closed exactly once.
        unsafe {
            PdhCloseQuery(self.query);
        }
    }
}

impl Gpu {
    pub(super) fn open() -> Option<Self> {
        let mut query = null_mut();
        // SAFETY: The counter path is static and Windows initializes the handles.
        unsafe {
            if PdhOpenQueryW(null(), 0, &raw mut query) != 0 {
                return None;
            }
            let mut gpu = Self {
                query,
                counter: null_mut(),
                usage: HashMap::new(),
            };
            let path = w!(r"\GPU Engine(*)\Utilization Percentage");
            (PdhAddEnglishCounterW(query, path, 0, &raw mut gpu.counter) == 0).then_some(gpu)
        }
    }

    pub(super) fn sample(&mut self, owned: &HashMap<u32, u64>) {
        self.usage.clear();
        let mut bytes = 0;
        let mut count = 0;
        // SAFETY: PDH writes both the aligned item array and its UTF-16 names
        // inside this allocation. Discard the sample if the array grew.
        unsafe {
            if PdhCollectQueryData(self.query) != 0
                || PdhGetFormattedCounterArrayW(
                    self.counter,
                    PDH_FMT_LONG,
                    &raw mut bytes,
                    &raw mut count,
                    null_mut(),
                ) != PDH_MORE_DATA
            {
                return;
            }
            let len = (bytes as usize).div_ceil(size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>());
            let mut items = vec![PDH_FMT_COUNTERVALUE_ITEM_W::default(); len];
            if PdhGetFormattedCounterArrayW(
                self.counter,
                PDH_FMT_LONG,
                &raw mut bytes,
                &raw mut count,
                items.as_mut_ptr(),
            ) != 0
            {
                return;
            }
            for item in items.iter().take(count as usize) {
                if item.FmtValue.CStatus > 1 || item.szName.is_null() {
                    continue;
                }
                let value = item.FmtValue.Anonymous.longValue;
                if value <= 0 {
                    continue;
                }
                let mut n = 0;
                while *item.szName.add(n) != 0 {
                    n += 1;
                }
                let name = String::from_utf16_lossy(std::slice::from_raw_parts(item.szName, n));
                if let Some((pid, engine)) =
                    name.strip_prefix("pid_").and_then(|s| s.split_once('_'))
                    && let Ok(pid) = pid.parse::<u32>()
                    && owned.contains_key(&pid)
                {
                    self.usage
                        .entry(pid)
                        .or_default()
                        .push((engine.to_owned(), value.cast_unsigned()));
                }
            }
        }
    }
}
