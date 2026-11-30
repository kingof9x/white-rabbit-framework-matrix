//! CPU load per logical CPU, straight from the Windows kernel's CPU time counters.
//!
//! This used to come from sysinfo, which reads Windows' performance counters (PDH). Loading PDH costs
//! about 6 MB of memory in this process, more than everything else in the monitor together, so the
//! monitor now asks the kernel directly: `NtQuerySystemInformation` with
//! `SystemProcessorPerformanceInformation` gives, for every logical CPU, the time it spent idle, in
//! the kernel and in programs since Windows started. Use between two readings is the share of the time
//! that passed which was not idle (the kernel time includes the idle time). Task Manager's figures
//! come from the same counters.

/// One logical CPU's running totals, in 100 ns units: (idle, busy + idle).
pub type Times = (i64, i64);

/// Use between two readings of the same CPUs, in percent (0-100), one per CPU.
///
/// A CPU with no time passed (or a list that changed length) reads 0.
pub fn usage(before: &[Times], now: &[Times]) -> Vec<f64> {
    now.iter()
        .enumerate()
        .map(|(i, &(idle, total))| {
            let Some(&(idle0, total0)) = before.get(i) else { return 0.0 };
            let (didle, dtotal) = (idle - idle0, total - total0);
            if dtotal <= 0 {
                return 0.0;
            }
            (100.0 * (dtotal - didle.clamp(0, dtotal)) as f64 / dtotal as f64).clamp(0.0, 100.0)
        })
        .collect()
}

/// Use of all CPUs together between two readings, in percent (0-100).
pub fn overall(before: &[Times], now: &[Times]) -> f64 {
    let sum = |t: &[Times]| t.iter().fold((0i64, 0i64), |(a, b), &(i, t)| (a + i, b + t));
    usage(&[sum(before)], &[sum(now)])[0]
}

/// Reads use between calls (each call compares with the one before).
#[derive(Default)]
pub struct CpuLoad {
    last: Vec<Times>,
}

impl CpuLoad {
    /// Takes the first reading, so the next `per_cpu` or `total` has something to compare with.
    pub fn new() -> CpuLoad {
        CpuLoad { last: read() }
    }

    /// How many logical CPUs Windows reported.
    pub fn count(&self) -> usize {
        self.last.len()
    }

    /// Each logical CPU's use since the last call, in percent.
    pub fn per_cpu(&mut self) -> Vec<f64> {
        let now = read();
        let u = usage(&self.last, &now);
        self.last = now;
        u
    }

    /// All CPUs' use since the last call, in percent.
    pub fn total(&mut self) -> f64 {
        let now = read();
        let u = overall(&self.last, &now);
        self.last = now;
        u
    }
}

/// Every logical CPU's (idle, total) times now. Empty if Windows refuses (then everything reads 0).
#[cfg(windows)]
fn read() -> Vec<Times> {
    use windows_sys::Wdk::System::SystemInformation::{
        NtQuerySystemInformation, SystemProcessorPerformanceInformation,
    };
    use windows_sys::Win32::System::WindowsProgramming::SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION;
    // Room for 256 logical CPUs; Windows fills in one entry per CPU of this process's group.
    let mut info = vec![SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION::default(); 256];
    let mut len = 0u32;
    // SAFETY: the buffer is as long as the size passed; Windows writes at most that many bytes and
    // says how many in `len`.
    let status = unsafe {
        NtQuerySystemInformation(
            SystemProcessorPerformanceInformation,
            info.as_mut_ptr().cast(),
            (info.len() * std::mem::size_of::<SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION>()) as u32,
            &mut len,
        )
    };
    if status < 0 {
        return Vec::new();
    }
    let n = len as usize / std::mem::size_of::<SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION>();
    info.iter().take(n).map(|p| (p.IdleTime, p.KernelTime + p.UserTime)).collect()
}

/// No CPU counters away from Windows (the monitor is Windows-only; this keeps the tests building).
#[cfg(not(windows))]
fn read() -> Vec<Times> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn use_is_the_share_of_time_not_idle() {
        let before = [(100, 1000), (500, 1000)];
        let now = [(150, 1100), (600, 1100)];
        // CPU 0: 50 of 100 idle = 50%; CPU 1: 100 of 100 idle = 0%
        assert_eq!(usage(&before, &now), vec![50.0, 0.0]);
        // Together: 150 of 200 idle = 25%
        assert_eq!(overall(&before, &now), 25.0);
    }

    #[test]
    fn odd_readings_stay_in_range() {
        // No time passed, a counter that went backwards, a CPU that appeared
        assert_eq!(usage(&[(0, 10)], &[(0, 10)]), vec![0.0]);
        assert_eq!(usage(&[(50, 100)], &[(40, 200)]), vec![100.0]);
        assert_eq!(usage(&[], &[(10, 20)]), vec![0.0]);
        assert_eq!(overall(&[], &[]), 0.0);
    }
}
