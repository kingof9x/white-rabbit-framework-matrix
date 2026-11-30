//! Each GPU's use for the gpu-graph app, as Task Manager shows it: the busiest engine (3D, copy,
//! video ...) of each GPU, read from the graphics kernel (`kmt.rs`), with the GPUs' names from DXGI
//! matched by adapter LUID. DXGI (DirectX Graphics Infrastructure) lists the real graphics adapters
//! with their names and LUIDs (a LUID is a number Windows gives each adapter until the next restart).
//!
//! This read the "GPU Engine" performance counters before, which cost about 5 MB of memory to load
//! and listed one entry per process and engine every second.
//!
//! `reader` runs on the GPU reading thread (`background.rs`); `names` is also called from the control
//! thread for the layout editor. `wide` is shared with `counters.rs`.

use std::time::{Duration, Instant};

use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE};

use wr_core::apps::gpu::{unique_names, Luid};

use crate::background::OnceLog;

/// A hardware GPU: its name, LUID, and its own and borrowed (shared) memory in bytes.
///
/// The memory sizes come from DXGI's adapter description and are used by the GPU memory reading.
pub struct Adapter {
    /// The adapter's description, e.g. "AMD Radeon RX 7700S".
    pub name: String,
    /// (high part, low part) of the adapter's LUID, matching the counter instance names.
    pub luid: Luid,
    /// The GPU's own video memory, in bytes.
    pub dedicated: f64,
    /// System memory the GPU may borrow, in bytes.
    pub shared: f64,
}

/// The hardware GPUs, the main one first.
///
/// Software adapters (the "Microsoft Basic Render Driver") are skipped. Fails only if DXGI itself
/// can't be created; an adapter whose description can't be read is skipped.
pub fn adapters() -> windows::core::Result<Vec<Adapter>> {
    // SAFETY: plain COM calls; the interfaces release themselves when dropped.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut found = Vec::new();
        let mut index = 0;
        // EnumAdapters1 returns an error (DXGI_ERROR_NOT_FOUND) after the last adapter, ending the loop.
        // DXGI lists the adapter driving the main screen first.
        while let Ok(adapter) = factory.EnumAdapters1(index) {
            index += 1;
            let Ok(desc) = adapter.GetDesc1() else { continue };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            // The name is a fixed 128-unit UTF-16 array ending in a zero; take the part before it.
            let len = desc.Description.iter().position(|c| *c == 0).unwrap_or(desc.Description.len());
            let name = String::from_utf16_lossy(&desc.Description[..len]).trim().to_string();
            found.push(Adapter {
                name,
                luid: (desc.AdapterLuid.HighPart as u32, desc.AdapterLuid.LowPart),
                dedicated: desc.DedicatedVideoMemory as f64,
                shared: desc.SharedSystemMemory as f64,
            });
        }
        Ok(found)
    }
}

/// The hardware GPUs' names, the main one first, for the layout editor's GPU picker.
///
/// Unlike the reader these are the plain names (no " #2" numbering); empty if DXGI fails.
pub fn names() -> Vec<String> {
    adapters().map(|a| a.into_iter().map(|a| a.name).collect()).unwrap_or_default()
}

/// A Rust string as UTF-16 with a closing zero, the form Windows' "W" functions take.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Reads every GPU's use, 0.0-1.0, once a call. Made on the GPU thread.
///
/// Returns (GPU name, use) for each hardware GPU; names are made unique (" #2") for identical cards.
/// Use is the busiest engine's share of the time since the last call (`kmt.rs`); the first call
/// after a GPU is listed reads 0.
pub fn reader() -> Box<dyn FnMut() -> Vec<(String, Option<f64>)>> {
    // (name, LUID, engines' running times at the last call)
    let mut gpus: Vec<(String, Luid, Vec<i64>)> = Vec::new();
    let mut gpus_read: Option<Instant> = None;
    let mut last = Instant::now();
    let mut log = OnceLog::default();
    Box::new(move || -> Vec<(String, Option<f64>)> {
        // Now and then again, in case an external GPU is plugged in
        if gpus_read.is_none_or(|t| t.elapsed() > Duration::from_secs(60)) {
            gpus_read = Some(Instant::now());
            match adapters() {
                Ok(found) => {
                    log.ok("Listing the GPUs");
                    let names = unique_names(&found.iter().map(|a| a.name.clone()).collect::<Vec<_>>());
                    let old = std::mem::take(&mut gpus);
                    gpus = names
                        .into_iter()
                        .zip(found)
                        .map(|(n, a)| {
                            // Keep the times of a GPU that was already listed, so its use carries on.
                            let times = old.iter().find(|g| g.1 == a.luid).map(|g| g.2.clone()).unwrap_or_default();
                            (n, a.luid, times)
                        })
                        .collect();
                }
                Err(e) => log.fail(format!("Can't list the GPUs: {e}")),
            }
        }
        let elapsed = (last.elapsed().as_nanos() / 100) as i64;
        last = Instant::now();
        gpus.iter_mut()
            .map(|(name, luid, times)| {
                let now = crate::kmt::running_times(*luid);
                let usage = crate::kmt::busiest(times, &now, elapsed);
                *times = now;
                (name.clone(), Some(usage))
            })
            .collect()
    })
}
