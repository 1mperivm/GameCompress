pub fn cache() -> usize {
    unsafe {
        let mut len = 0;
        GetLogicalProcessorInformation(std::ptr::null_mut(), &mut len);
        let mut rows = vec![
            SYSTEM_LOGICAL_PROCESSOR_INFORMATION::default();
            len as usize / size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION>()
        ];
        if GetLogicalProcessorInformation(rows.as_mut_ptr(), &mut len) == 0 {
            return 0;
        }
        rows.iter()
            .filter(|e| e.Relationship == RelationCache && e.Anonymous.Cache.Level == 3)
            .map(|e| e.Anonymous.Cache.Size as usize)
            .sum()
    }
}

use serde::{Deserialize, Serialize};
use windows_sys::Win32::System::SystemInformation::*;
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub revision: u32,
    pub l3_bytes: usize,
    pub physical_ram: u64,
    pub free_ram: u64,
    pub threads: usize,
    pub frame_ms: f64,
    pub plain_mib_s: f64,
    pub random_p95_us: f64,
    pub mean_fps: f64,
    pub display_hz: f64,
    pub frame_p99_ms: f64,
}
impl Default for Profile {
    fn default() -> Self {
        let mut m = MEMORYSTATUSEX::default();
        m.dwLength = size_of_val(&m) as u32;
        unsafe {
            GlobalMemoryStatusEx(&mut m);
        }
        Self {
            revision: 1,
            l3_bytes: cache(),
            physical_ram: m.ullTotalPhys,
            free_ram: m.ullAvailPhys,
            threads: std::thread::available_parallelism().map_or(1, usize::from),
            frame_ms: 0.,
            plain_mib_s: 0.,
            random_p95_us: 0.,
            mean_fps: 0.,
            display_hz: 0.,
            frame_p99_ms: 0.,
        }
    }
}
