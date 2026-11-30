use super::*;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct GpuMemoryInfoSample {
    pub(super) gpu_memory_info_available: bool,
    pub(super) gpu_memory_current_available_kib: u64,
    pub(super) gpu_memory_eviction_count: u64,
    pub(super) gpu_memory_evicted_kib: u64,
    pub(super) gpu_memory_eviction_delta_known: bool,
    pub(super) gpu_memory_eviction_count_delta: u64,
    pub(super) gpu_memory_evicted_kib_delta: u64,
    pub(super) gpu_memory_sample_host_cpu_ns: u64,
}

#[derive(Default)]
pub(super) struct GpuMemoryInfoTracker {
    previous_evictions: Option<(u64, u64)>,
}

impl GpuMemoryInfoTracker {
    pub(super) fn sample(
        &mut self,
        available: bool,
        mut query: impl FnMut(u32) -> i32,
    ) -> GpuMemoryInfoSample {
        if !available {
            return GpuMemoryInfoSample::default();
        }

        let sample_start = Instant::now();
        let current_available_kib =
            query(GPU_MEMORY_INFO_CURRENT_AVAILABLE_VIDMEM_NVX).max(0) as u64;
        let eviction_count = query(GPU_MEMORY_INFO_EVICTION_COUNT_NVX).max(0) as u64;
        let evicted_kib = query(GPU_MEMORY_INFO_EVICTED_MEMORY_NVX).max(0) as u64;
        let gpu_memory_sample_host_cpu_ns = elapsed_ns(Some(sample_start));
        let (delta_known, eviction_count_delta, evicted_kib_delta) = self
            .previous_evictions
            .map_or((false, 0, 0), |(previous_count, previous_kib)| {
                if eviction_count >= previous_count && evicted_kib >= previous_kib {
                    (
                        true,
                        eviction_count - previous_count,
                        evicted_kib - previous_kib,
                    )
                } else {
                    (false, 0, 0)
                }
            });
        self.previous_evictions = Some((eviction_count, evicted_kib));

        GpuMemoryInfoSample {
            gpu_memory_info_available: true,
            gpu_memory_current_available_kib: current_available_kib,
            gpu_memory_eviction_count: eviction_count,
            gpu_memory_evicted_kib: evicted_kib,
            gpu_memory_eviction_delta_known: delta_known,
            gpu_memory_eviction_count_delta: eviction_count_delta,
            gpu_memory_evicted_kib_delta: evicted_kib_delta,
            gpu_memory_sample_host_cpu_ns,
        }
    }
}
