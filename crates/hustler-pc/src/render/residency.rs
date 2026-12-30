// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) MochaMishu / LarpSandwich Native & Tequila contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Local memory on physical adapter zero of the renderer's device, the same node as its DXGI budget.
//! Uses WDDM 3.1 `D3DKMTQueryStatistics` to observe real process local residency and demoted bytes.

use windows::Win32::Graphics::Direct3D12::ID3D12Device;
use windows_sys::Wdk::Graphics::Direct3D::*;
use windows_sys::Win32::Foundation::LUID;
use windows_sys::Win32::System::Threading::GetCurrentProcess;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Local {
    pub requested: u64,
    pub demoted: u64,
    /// Local allocations across all processes, including our resident bytes.
    pub all: u64,
}

impl Local {
    fn from_counters(requested: u64, by_priority: [u64; 5], all: u64) -> Option<Self> {
        let demoted = by_priority.into_iter().try_fold(0u64, u64::checked_add)?;
        // The two queries are not atomic. Ignore a torn pair instead of inventing free space.
        (requested != 0 && all != 0 && requested.checked_sub(demoted)? <= all).then_some(Self {
            requested,
            demoted,
            all,
        })
    }

    pub(super) fn resident(self) -> u64 {
        self.requested - self.demoted
    }
}

/// Reads WDDM 3.1 local-segment process and adapter counters on physical adapter 0.
pub(super) fn read(device: &ID3D12Device) -> Result<Option<Local>, i32> {
    // SAFETY: plain query on the renderer's live device.
    let id = unsafe { device.GetAdapterLuid() };
    let query = |kind, process, input| {
        let mut q = D3DKMT_QUERYSTATISTICS {
            Type: kind,
            AdapterLuid: LUID {
                LowPart: id.LowPart,
                HighPart: id.HighPart,
            },
            hProcess: process,
            Anonymous: input,
            ..Default::default()
        };
        // SAFETY: initialized query is writable throughout the call; the kernel fills QueryResult.
        let status = unsafe { D3DKMTQueryStatistics(&raw mut q) };
        if status < 0 {
            Err(status)
        } else {
            Ok(q.QueryResult)
        }
    };
    const LOCAL: u16 = D3DKMT_MEMORY_SEGMENT_GROUP_LOCAL as u16;
    // SAFETY: pseudo-handle valid for the current process, must not be closed.
    let process = unsafe { GetCurrentProcess() };
    let ours = query(
        D3DKMT_QUERYSTATISTICS_PROCESS_SEGMENT_GROUP2,
        process,
        D3DKMT_QUERYSTATISTICS_0 {
            QueryProcessSegmentGroup2: D3DKMT_QUERYSTATISTICS_QUERY_PROCESS_SEGMENT_GROUP2 {
                PhysicalAdapterIndex: 0,
                SegmentGroup: LOCAL,
            },
        },
    )?;
    let total = query(
        D3DKMT_QUERYSTATISTICS_SEGMENT_GROUP_USAGE,
        std::ptr::null_mut(),
        D3DKMT_QUERYSTATISTICS_0 {
            QuerySegmentGroupUsage: D3DKMT_QUERYSTATISTICS_QUERY_SEGMENT_GROUP_USAGE {
                PhysicalAdapterIndex: 0,
                SegmentGroup: LOCAL,
            },
        },
    )?;
    // SAFETY: successful query types above select exactly these union arms.
    let (ours, all) = unsafe {
        (
            ours.ProcessSegmentGroupInformation,
            total.SegmentGroupUsageInformation.AllocatedBytes,
        )
    };
    Ok(Local::from_counters(ours.Requested, ours.Demoted, all))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::testgpu::{Gpu, committed};
    use windows::Win32::Graphics::Direct3D12::{D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE};

    #[test]
    fn demotions_across_priorities_are_part_of_the_local_request() {
        let sample = Local::from_counters(1000, [1, 2, 4, 8, 16], 990).unwrap();
        assert_eq!((sample.resident(), sample.demoted), (969, 31));
        assert_eq!(
            Local::from_counters(1000, [0; 5], 2000).unwrap().resident(),
            1000
        );
    }

    #[test]
    fn empty_inconsistent_and_overflowing_reads_are_unavailable() {
        assert_eq!(Local::from_counters(0, [0; 5], 100), None);
        assert_eq!(Local::from_counters(100, [20; 5], 0), None);
        assert_eq!(Local::from_counters(100, [21; 5], 150), None);
        assert_eq!(Local::from_counters(100, [0; 5], 99), None);
        assert_eq!(Local::from_counters(100, [u64::MAX; 5], 150), None);
    }

    #[test]
    fn local_queries_see_a_default_heap_on_supported_windows() {
        let Some(gpu) = Gpu::get() else { return };
        const BYTES: u64 = 16 << 20;
        let before = read(&gpu.device);
        let _buffer = committed(
            &gpu.device,
            D3D12_HEAP_TYPE_DEFAULT,
            BYTES,
            D3D12_RESOURCE_FLAG_NONE,
        );
        match read(&gpu.device) {
            Ok(Some(local)) => {
                assert!(local.requested >= BYTES);
                assert!(local.resident() <= local.all);
            }
            other => {
                assert!(
                    !matches!(before, Ok(Some(_))),
                    "lost counters after allocation: {other:?}"
                );
            }
        }
    }
}
