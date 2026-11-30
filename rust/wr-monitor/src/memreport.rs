//! `WhiteRabbit.exe --memory-report`: how much memory each part of the monitor costs.
//!
//! Starts the monitor's parts one at a time (keyboard, sensors, performance counters, WMI, media
//! controls ...) and after each one prints the process's memory the way Task Manager counts it
//! ("Memory" column = private working set), plus the memory committed to it and its thread count.
//! Then it runs the real main loop for a while with every reading in use and prints the figures
//! again, to show any growth. No LED panels are needed: the frames go to queues nobody reads.
//!
//! Run by the "Memory report" step of the Rust monitor workflow on a Windows runner, so every change
//! shows what it costs. A runner has no GPU, battery, keyboard or sound card, so some parts cost less
//! there than on a Framework 16; the report is for comparing parts and versions, not a promise.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_yaml::Mapping;
use windows_sys::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use wr_core::layout::App;
use wr_core::queue::FrameQueue;
use wr_core::render::Readings;

use crate::monitor::{LayoutSource, Monitor, Shared};
use crate::sensors::{ScreenBrightness, WindowsReadings};

/// (private working set, private bytes committed) in bytes.
fn memory() -> (usize, usize) {
    // SAFETY: the struct is plain data with its size set; GetProcessMemoryInfo fills it in.
    unsafe {
        let mut c: PROCESS_MEMORY_COUNTERS_EX2 = std::mem::zeroed();
        c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32;
        if GetProcessMemoryInfo(GetCurrentProcess(), &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS, c.cb) == 0 {
            return (0, 0);
        }
        (c.PrivateWorkingSetSize, c.PrivateUsage)
    }
}

/// The number of threads in this process.
fn threads() -> usize {
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    // SAFETY: a snapshot of every thread, walked with a correctly sized entry, then closed.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snap.is_null() || snap as isize == -1 {
            return 0;
        }
        let me = std::process::id();
        let mut e: THREADENTRY32 = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        let mut n = 0;
        let mut ok = Thread32First(snap, &mut e) != 0;
        while ok {
            if e.th32OwnerProcessID == me {
                n += 1;
            }
            ok = Thread32Next(snap, &mut e) != 0;
        }
        windows_sys::Win32::Foundation::CloseHandle(snap);
        n
    }
}

/// Prints one line of the report and remembers the figure, so the next line can show the change.
struct Report {
    last: usize,
    first: usize,
}

impl Report {
    fn line(&mut self, what: &str) {
        let (ws, commit) = memory();
        let kb = |b: usize| b as f64 / 1024.0;
        println!(
            "{what:<44} {:>8.0} KB   {:>+7.0} KB   commit {:>8.0} KB   threads {:>3}",
            kb(ws),
            kb(ws) - kb(self.last),
            kb(commit),
            threads()
        );
        if self.first == 0 {
            self.first = ws;
        }
        self.last = ws;
    }
}

/// A plain app entry with no options.
fn app(name: &str) -> App {
    App {
        name: name.into(),
        duration: 10,
        whole_panel: false,
        display: true,
        animate: false,
        persistent_draw: false,
        args: Mapping::new(),
    }
}

/// Lets the threads started by the last step settle, then prints the line.
fn settle(report: &mut Report, what: &str) {
    std::thread::sleep(Duration::from_millis(1500));
    report.line(what);
}

/// Runs the report; returns the exit code.
pub fn run(seconds: u64) -> i32 {
    if seconds == 0 {
        return pdh();
    }
    println!("White Rabbit memory report (Task Manager's Memory column = private working set)");
    println!("{:<44} {:>11}   {:>10}", "after", "memory", "change");
    let mut r = Report { last: 0, first: 0 };
    r.line("start");

    let dir = std::env::temp_dir().join("white-rabbit-memory-report");
    let _ = std::fs::create_dir_all(&dir);
    wr_core::log::init(dir.join("report.log"));
    settle(&mut r, "the log");

    let keyboard = crate::keyboard::KeyboardJob::new(dir.join("keyboard.txt"), false, Box::new(|| {}));
    keyboard.start(crate::control::bridge::pid_alive);
    settle(&mut r, "keyboard job (devices run their own looks)");

    wr_keyboard::shortcut::watch(|| {});
    settle(&mut r, "audio show shortcut (keyboard hook)");

    let _ = wr_keyboard::device::any_present();
    settle(&mut r, "looking for a keyboard (HID list)");

    let mut readings = WindowsReadings::new();
    settle(&mut r, "the monitor's readings (CPU, disks, network)");

    let once = |readings: &mut WindowsReadings| {
        readings.cpu_cores();
        readings.cpu_history();
        readings.memory();
        readings.battery();
        readings.net();
    };
    once(&mut readings);
    settle(&mut r, "CPU, memory, battery, network read");

    readings.disk();
    settle(&mut r, "all disks");
    println!("  (all disks now: {:?} bytes read, written)", crate::counters::disk_reader()());
    readings.disk();

    readings.drive_space("C:");
    settle(&mut r, "drive space");

    readings.gpu_history("");
    settle(&mut r, "GPU use (GPU Engine counters)");
    readings.gpu_history("");

    readings.gpu_memory("");
    settle(&mut r, "GPU memory (counters)");

    readings.temperatures(&app("temp"));
    settle(&mut r, "temperatures and fans");

    readings.now_playing();
    settle(&mut r, "now playing (media controls)");

    let brightness = ScreenBrightness::start();
    brightness.get();
    settle(&mut r, "screen brightness (WMI)");

    let mut weather_app = app("weather_current");
    weather_app.args.insert("lat_lon".into(), serde_yaml::to_value([51.5, -0.12]).unwrap_or_default());
    readings.weather(&weather_app);
    std::thread::sleep(Duration::from_secs(5));
    settle(&mut r, "weather (web download)");

    // Every reading in use, ten times a second, as a layout showing all of them would ask.
    let start = r.last;
    let until = Instant::now() + Duration::from_secs(seconds / 2);
    while Instant::now() < until {
        once(&mut readings);
        readings.disk();
        readings.drive_space("C:");
        readings.gpu_history("");
        readings.gpu_memory("");
        readings.temperatures(&app("temp"));
        readings.now_playing();
        readings.weather(&weather_app);
        brightness.get();
        std::thread::sleep(Duration::from_millis(100));
    }
    r.line(&format!("every reading for {} s", seconds / 2));
    let kb = |b: usize| b as f64 / 1024.0;
    println!("  (grew {:.0} KB)", kb(r.last) - kb(start));

    // The real main loop with the bundled layout, readings and frame queues nobody reads.
    let shared = Arc::new(Shared::default());
    let queues = [Arc::new(FrameQueue::new()), Arc::new(FrameQueue::new())];
    let source = LayoutSource { path: None, modified: None };
    let mut monitor = Monitor::new(
        shared,
        queues,
        Arc::new(Mutex::new(Default::default())),
        Box::new(readings),
        Box::new(move || brightness.get()),
        source,
    );
    let started = Instant::now();
    let start = r.last;
    for quarter in 1..=4u64 {
        while started.elapsed() < Duration::from_secs(seconds * quarter / 8) {
            let wait = monitor.step();
            std::thread::sleep(wait);
        }
        r.line(&format!("main loop, bundled layout, {} s", seconds * quarter / 8));
    }
    println!("  (grew {:.0} KB)", kb(r.last) - kb(start));
    keyboard.stop();
    0
}

/// `--memory-report pdh`: what Windows' performance counters (PDH) and sysinfo's CPU reading cost on
/// their own, for comparison with the monitor's own CPU reader.
fn pdh() -> i32 {
    let mut r = Report { last: 0, first: 0 };
    r.line("start");
    // SAFETY: opens an empty PDH query, which stays open (as the monitor's would).
    unsafe {
        let mut q = std::ptr::null_mut();
        windows_sys::Win32::System::Performance::PdhOpenQueryW(std::ptr::null(), 0, &mut q);
    }
    settle(&mut r, "PDH (performance counters) loaded");
    let _cores = sysinfo::System::physical_core_count();
    settle(&mut r, "sysinfo: physical core count");
    let cpu_only = sysinfo::RefreshKind::nothing().with_cpu(sysinfo::CpuRefreshKind::nothing().with_cpu_usage());
    let mut s1 = sysinfo::System::new_with_specifics(cpu_only);
    settle(&mut r, "sysinfo: CPU (PDH idle-time counters)");
    s1.refresh_cpu_usage();
    settle(&mut r, "sysinfo: CPU read once");
    let _d = sysinfo::Disks::new_with_refreshed_list_specifics(sysinfo::DiskRefreshKind::nothing().with_io_usage());
    settle(&mut r, "sysinfo: disks");
    let _n = sysinfo::Networks::new_with_refreshed_list();
    settle(&mut r, "sysinfo: network adapters");

    0
}
