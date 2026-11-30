//! GPU use and GPU memory straight from the graphics kernel (D3DKMT statistics), the numbers Task
//! Manager's GPU page is built on.
//!
//! These used to come from Windows' performance counters ("GPU Engine" and "GPU Adapter Memory"),
//! which cost about 5 MB of memory in this process just to load. `D3DKMTQueryStatistics` answers the
//! same questions with one small call per engine or memory segment:
//!
//! * use: every engine ("node") of a GPU counts the time it spent running work. Use between two
//!   readings is that time's growth divided by the time that passed; like Task Manager, the GPU's
//!   figure is its busiest engine.
//! * memory: every memory segment reports the bytes in it and whether it is the GPU's own memory or
//!   system memory it borrows (an "aperture" segment).

use windows_sys::Wdk::Graphics::Direct3D::{
    D3DKMTQueryStatistics, D3DKMT_QUERYSTATISTICS, D3DKMT_QUERYSTATISTICS_ADAPTER, D3DKMT_QUERYSTATISTICS_NODE,
    D3DKMT_QUERYSTATISTICS_SEGMENT, D3DKMT_QUERYSTATISTICS_TYPE,
};
use windows_sys::Win32::Foundation::LUID;

use wr_core::apps::gpu::Luid;

/// Asks the graphics kernel one statistics question about the adapter `luid`. `id` is the engine or
/// segment number for node and segment questions. None when the adapter or the question is refused.
fn query(luid: Luid, kind: D3DKMT_QUERYSTATISTICS_TYPE, id: u32) -> Option<D3DKMT_QUERYSTATISTICS> {
    let mut q = D3DKMT_QUERYSTATISTICS {
        Type: kind,
        AdapterLuid: LUID { LowPart: luid.1, HighPart: luid.0 as i32 },
        ..Default::default()
    };
    // The node and segment questions share the union's first 4 bytes: NodeId or SegmentId.
    q.Anonymous.QueryNode.NodeId = id;
    // SAFETY: a fully initialised question; the kernel writes only into its QueryResult.
    let status = unsafe { D3DKMTQueryStatistics(&q) };
    (status >= 0).then_some(q)
}

/// (memory segments, engines) of the adapter.
fn counts(luid: Luid) -> Option<(u32, u32)> {
    let q = query(luid, D3DKMT_QUERYSTATISTICS_ADAPTER, 0)?;
    // SAFETY: an adapter question fills in AdapterInformation.
    let info = unsafe { q.QueryResult.AdapterInformation };
    Some((info.NbSegments.min(64), info.NodeCount.min(64)))
}

/// Each engine's total running time so far, in 100 ns units (0 for an engine that doesn't answer).
pub fn running_times(luid: Luid) -> Vec<i64> {
    let Some((_, nodes)) = counts(luid) else { return Vec::new() };
    (0..nodes)
        .map(|n| {
            query(luid, D3DKMT_QUERYSTATISTICS_NODE, n)
                // SAFETY: a node question fills in NodeInformation.
                .map(|q| unsafe { q.QueryResult.NodeInformation.GlobalInformation.RunningTime })
                .unwrap_or(0)
        })
        .collect()
}

/// The busiest engine's share of `elapsed_100ns` between two `running_times` readings, 0.0-1.0.
pub fn busiest(before: &[i64], now: &[i64], elapsed_100ns: i64) -> f64 {
    if elapsed_100ns <= 0 || before.len() != now.len() {
        return 0.0;
    }
    before
        .iter()
        .zip(now)
        .map(|(b, n)| ((n - b).max(0) as f64 / elapsed_100ns as f64).clamp(0.0, 1.0))
        .fold(0.0, f64::max)
}

/// Bytes in use in the GPU's own memory and in the system memory it borrows: (dedicated, shared).
pub fn memory_used(luid: Luid) -> Option<(f64, f64)> {
    let (segments, _) = counts(luid)?;
    let (mut dedicated, mut shared) = (0.0, 0.0);
    for s in 0..segments {
        let Some(q) = query(luid, D3DKMT_QUERYSTATISTICS_SEGMENT, s) else { continue };
        // SAFETY: a segment question fills in SegmentInformation.
        let info = unsafe { q.QueryResult.SegmentInformation };
        if info.Aperture != 0 {
            shared += info.BytesResident as f64;
        } else {
            dedicated += info.BytesResident as f64;
        }
    }
    Some((dedicated, shared))
}

#[cfg(test)]
mod tests {
    use super::busiest;

    #[test]
    fn the_busiest_engine_counts() {
        // 1 s passed; engine 0 ran 0.25 s, engine 1 ran 0.5 s
        assert_eq!(busiest(&[0, 100], &[2_500_000, 5_000_100], 10_000_000), 0.5);
        // Nothing passed, lists that don't match, a counter that went backwards
        assert_eq!(busiest(&[0], &[5], 0), 0.0);
        assert_eq!(busiest(&[0], &[5, 6], 10), 0.0);
        assert_eq!(busiest(&[50], &[10], 10), 0.0);
    }
}
