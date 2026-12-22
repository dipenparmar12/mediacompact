//! Resource governor. `decide` is a pure function over a snapshot so it can be tested without
//! touching the machine; `snapshot` reads the real values on Windows. It is called at job
//! boundaries only, never on a timer.

use crate::config::{BatterySaverAction, Config};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Snapshot {
    pub free_ram_mb: u64,
    pub cpu_percent: u32,
    pub free_disk_mb: u64,
    pub battery_saver: bool,
    pub on_battery: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Run now. `eco` forces the cheapest settings (battery saver).
    Go { eco: bool },
    /// Try again shortly.
    Defer(String),
    /// Hold all processing until conditions improve.
    Suspend(String),
}

/// `need_disk_mb` is the headroom a candidate needs on top of `min_free_disk_mb`.
pub fn decide(cfg: &Config, s: &Snapshot, need_disk_mb: u64) -> Decision {
    let r = &cfg.resources;
    if s.free_ram_mb < u64::from(r.suspend_free_ram_mb) {
        return Decision::Suspend(format!("only {} MB RAM free", s.free_ram_mb));
    }
    let disk_needed = u64::from(r.min_free_disk_mb) + need_disk_mb;
    if s.free_disk_mb < disk_needed {
        return Decision::Suspend(format!(
            "only {} MB free on the destination drive (need {disk_needed} MB)",
            s.free_disk_mb
        ));
    }
    if s.battery_saver && r.battery_saver == BatterySaverAction::Pause {
        return Decision::Suspend("battery saver is on".into());
    }
    if s.on_battery && r.pause_on_battery {
        return Decision::Suspend("running on battery".into());
    }
    if s.free_ram_mb < u64::from(r.min_free_ram_mb) {
        return Decision::Defer(format!("only {} MB RAM free", s.free_ram_mb));
    }
    if s.cpu_percent > r.cpu_defer_percent {
        return Decision::Defer(format!("system CPU at {}%", s.cpu_percent));
    }
    Decision::Go {
        eco: s.battery_saver,
    }
}

/// How many jobs may run at the same time, from the configured workers and a resource snapshot.
/// It never exceeds the configured number and never drops below one. Pure so it can be tested.
pub fn decide_parallel(cfg: &Config, s: &Snapshot) -> usize {
    let configured = cfg.resources.workers.max(1) as usize;
    if configured == 1 {
        return 1;
    }
    let mut limit = configured;
    // Low memory: leave the computer room to work.
    let floor = u64::from(cfg.resources.min_free_ram_mb).max(1);
    if s.free_ram_mb < floor.saturating_mul(2) {
        limit = 1;
    } else if s.free_ram_mb < floor.saturating_mul(4) {
        limit = limit.min((configured / 2).max(1));
    }
    // Busy CPU: scale down before the governor has to defer jobs completely.
    let defer = cfg.resources.cpu_defer_percent;
    if s.cpu_percent >= defer {
        limit = 1;
    } else if s.cpu_percent > defer * 3 / 4 {
        limit = limit.min(configured.saturating_sub(1).max(1));
    }
    limit.clamp(1, configured)
}

/// The live parallel limit, from RAM, CPU and power state (no disk probe).
#[cfg(windows)]
pub fn live_parallel_limit(cfg: &Config) -> usize {
    decide_parallel(cfg, &win::light_snapshot())
}

#[cfg(not(windows))]
pub fn live_parallel_limit(cfg: &Config) -> usize {
    cfg.resources.workers.max(1) as usize
}

#[cfg(windows)]
pub use win::snapshot;

#[cfg(windows)]
mod win {
    use super::Snapshot;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows_sys::Win32::System::Threading::GetSystemTimes;

    fn ft(f: &FILETIME) -> u64 {
        (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime)
    }

    /// (idle, busy) cumulative 100 ns ticks across all CPUs.
    fn cpu_times() -> (u64, u64) {
        let (mut i, mut k, mut u) = (
            FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            },
            FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            },
            FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            },
        );
        // SAFETY: valid out-pointers to FILETIME structs.
        unsafe { GetSystemTimes(&mut i, &mut k, &mut u) };
        // Kernel time includes idle time.
        (ft(&i), ft(&k) + ft(&u) - ft(&i))
    }

    /// Previous sample: cumulative idle and busy ticks, when it was taken, and the percentage.
    static LAST: Mutex<Option<(u64, u64, Instant, u32)>> = Mutex::new(None);

    /// System CPU use since the previous sample. Back-to-back checks (a burst of small jobs) reuse
    /// the last answer; with no recent sample (jobs far apart) a short 300 ms measurement is taken,
    /// which only happens right before a job runs.
    fn cpu_percent() -> u32 {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let (idle0, busy0) = match *last {
            Some((_, _, t, pct)) if t.elapsed() < Duration::from_millis(250) => return pct,
            // A sample at least a quarter of a second old gives a meaningful average.
            Some((i, b, t, _)) if t.elapsed() < Duration::from_secs(2) => (i, b),
            _ => {
                let (i, b) = cpu_times();
                std::thread::sleep(Duration::from_millis(300));
                (i, b)
            }
        };
        let (idle1, busy1) = cpu_times();
        let (di, db) = (idle1.saturating_sub(idle0), busy1.saturating_sub(busy0));
        let pct = (db * 100).checked_div(di + db).unwrap_or(0) as u32;
        *last = Some((idle1, busy1, Instant::now(), pct));
        pct
    }

    fn free_ram_mb() -> u64 {
        // SAFETY: dwLength is set as the API requires.
        let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
            return u64::MAX; // unknown: do not block work on a failed probe
        }
        m.ullAvailPhys / (1024 * 1024)
    }

    fn free_disk_mb(dir: &Path) -> u64 {
        // Walk up to an existing ancestor: the output directory may not exist yet.
        let mut d = dir;
        while !d.exists() {
            match d.parent() {
                Some(p) => d = p,
                None => break,
            }
        }
        let d = if d.as_os_str().is_empty() {
            Path::new(".")
        } else {
            d
        };
        let wide: Vec<u16> = d.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut avail = 0u64;
        // SAFETY: wide is NUL-terminated; out pointers are valid or null.
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &mut avail,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            u64::MAX
        } else {
            avail / (1024 * 1024)
        }
    }

    pub fn snapshot(dest_dir: &Path) -> Snapshot {
        let mut s = light_snapshot();
        s.free_disk_mb = free_disk_mb(dest_dir);
        s
    }

    /// RAM, CPU and power only; used to scale parallel workers without touching the disk.
    pub fn light_snapshot() -> Snapshot {
        // SAFETY: plain out-struct.
        let mut p: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
        let have_power = unsafe { GetSystemPowerStatus(&mut p) } != 0;
        Snapshot {
            free_ram_mb: free_ram_mb(),
            cpu_percent: cpu_percent(),
            free_disk_mb: u64::MAX,
            battery_saver: have_power && p.SystemStatusFlag & 1 != 0,
            on_battery: have_power && p.ACLineStatus == 0,
        }
    }
}

#[cfg(not(windows))]
pub fn snapshot(_dest_dir: &Path) -> Snapshot {
    Snapshot {
        free_ram_mb: u64::MAX,
        cpu_percent: 0,
        free_disk_mb: u64::MAX,
        battery_saver: false,
        on_battery: false,
    }
}
