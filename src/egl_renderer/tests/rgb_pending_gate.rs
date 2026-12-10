//! Diagnostic-only controlled pending sync-file. The host gate is not a
//! client release timeline. Never leave a submitted gate blocked on error.
use ash::{Entry, vk};
use std::{
    ffi::CStr,
    io,
    os::{
        fd::{FromRawFd, OwnedFd},
        unix::fs::MetadataExt,
    },
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
struct Instance {
    _entry: Entry,
    instance: ash::Instance,
}
impl Drop for Instance {
    fn drop(&mut self) {
        unsafe { self.instance.destroy_instance(None) }
    }
}
pub(super) struct PendingGate {
    _instance: Instance,
    device: ash::Device,
    queue: vk::Queue,
    gate: vk::Semaphore,
    binary: vk::Semaphore,
    submitted: bool,
}
impl Drop for PendingGate {
    fn drop(&mut self) {
        unsafe {
            if self.submitted {
                if self
                    .device
                    .get_semaphore_counter_value(self.gate)
                    .unwrap_or(0)
                    < 1
                {
                    let _ = self.device.signal_semaphore(
                        &vk::SemaphoreSignalInfo::default()
                            .semaphore(self.gate)
                            .value(1),
                    );
                }
                let _ = self.device.queue_wait_idle(self.queue);
            }
            self.device.destroy_semaphore(self.binary, None);
            self.device.destroy_semaphore(self.gate, None);
            self.device.destroy_device(None);
        }
    }
}
impl PendingGate {
    pub(super) fn new() -> Result<(Self, OwnedFd)> {
        let node = std::env::var("TYPHON_TEST_COLOR_RENDER_NODE")
            .unwrap_or_else(|_| "/dev/dri/renderD128".into());
        let rdev = std::fs::metadata(node)?.rdev();
        unsafe {
            let entry = Entry::load()?;
            let instance = entry.create_instance(
                &vk::InstanceCreateInfo::default().application_info(
                    &vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_2),
                ),
                None,
            )?;
            let owner = Instance {
                _entry: entry,
                instance,
            };
            let instance = &owner.instance;
            let required = [
                ash::ext::physical_device_drm::NAME,
                ash::khr::external_semaphore_fd::NAME,
            ];
            let (physical, family) = instance
                .enumerate_physical_devices()?
                .into_iter()
                .find_map(|p| {
                    let extensions = instance.enumerate_device_extension_properties(p).ok()?;
                    if !required.iter().all(|n| {
                        extensions
                            .iter()
                            .any(|e| CStr::from_ptr(e.extension_name.as_ptr()) == *n)
                    }) {
                        return None;
                    }
                    let mut drm = vk::PhysicalDeviceDrmPropertiesEXT::default();
                    let mut props = vk::PhysicalDeviceProperties2::default().push_next(&mut drm);
                    instance.get_physical_device_properties2(p, &mut props);
                    if props.properties.api_version < vk::API_VERSION_1_2
                        || drm.has_render == 0
                        || drm.render_major != i64::from(libc::major(rdev))
                        || drm.render_minor != i64::from(libc::minor(rdev))
                    {
                        return None;
                    }
                    let mut timeline = vk::PhysicalDeviceTimelineSemaphoreFeatures::default();
                    instance.get_physical_device_features2(
                        p,
                        &mut vk::PhysicalDeviceFeatures2::default().push_next(&mut timeline),
                    );
                    if timeline.timeline_semaphore == 0 {
                        return None;
                    }
                    let mut external = vk::ExternalSemaphoreProperties::default();
                    instance.get_physical_device_external_semaphore_properties(
                        p,
                        &vk::PhysicalDeviceExternalSemaphoreInfo::default()
                            .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD),
                        &mut external,
                    );
                    if !external
                        .external_semaphore_features
                        .contains(vk::ExternalSemaphoreFeatureFlags::EXPORTABLE)
                    {
                        return None;
                    }
                    let family = instance
                        .get_physical_device_queue_family_properties(p)
                        .iter()
                        .position(|q| {
                            q.queue_count > 0 && q.queue_flags.contains(vk::QueueFlags::GRAPHICS)
                        })?;
                    Some((p, family as u32))
                })
                .ok_or_else(|| io::Error::other("no matching Vulkan timeline/sync-file device"))?;
            let queues = [vk::DeviceQueueCreateInfo::default()
                .queue_family_index(family)
                .queue_priorities(&[1.])];
            let extensions = required.map(|n| n.as_ptr());
            let mut timeline =
                vk::PhysicalDeviceTimelineSemaphoreFeatures::default().timeline_semaphore(true);
            let device = instance.create_device(
                physical,
                &vk::DeviceCreateInfo::default()
                    .queue_create_infos(&queues)
                    .enabled_extension_names(&extensions)
                    .push_next(&mut timeline),
                None,
            )?;
            let queue = device.get_device_queue(family, 0);
            let mut result = Self {
                _instance: owner,
                device,
                queue,
                gate: vk::Semaphore::null(),
                binary: vk::Semaphore::null(),
                submitted: false,
            };
            let mut typ = vk::SemaphoreTypeCreateInfo::default()
                .semaphore_type(vk::SemaphoreType::TIMELINE)
                .initial_value(0);
            result.gate = result.device.create_semaphore(
                &vk::SemaphoreCreateInfo::default().push_next(&mut typ),
                None,
            )?;
            let mut export = vk::ExportSemaphoreCreateInfo::default()
                .handle_types(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
            result.binary = result.device.create_semaphore(
                &vk::SemaphoreCreateInfo::default().push_next(&mut export),
                None,
            )?;
            let mut values = vk::TimelineSemaphoreSubmitInfo::default()
                .wait_semaphore_values(&[1])
                .signal_semaphore_values(&[0]);
            let waits = [result.gate];
            let signals = [result.binary];
            let stages = [vk::PipelineStageFlags::ALL_COMMANDS];
            result.device.queue_submit(
                queue,
                &[vk::SubmitInfo::default()
                    .wait_semaphores(&waits)
                    .wait_dst_stage_mask(&stages)
                    .signal_semaphores(&signals)
                    .push_next(&mut values)],
                vk::Fence::null(),
            )?;
            result.submitted = true;
            let ext = ash::khr::external_semaphore_fd::Device::new(
                &result._instance.instance,
                &result.device,
            );
            let raw = ext.get_semaphore_fd(
                &vk::SemaphoreGetFdInfoKHR::default()
                    .semaphore(result.binary)
                    .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD),
            )?;
            if raw < 0 {
                return Err(io::Error::other("controlled fence unexpectedly signaled").into());
            }
            Ok((result, OwnedFd::from_raw_fd(raw)))
        }
    }
    pub(super) fn with_watchdog<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        // Always release, including an early return/panic; the watchdog
        // also releases if the driver unexpectedly blocks the caller.
        let (tx, rx) = std::sync::mpsc::channel();
        let device = self.device.clone();
        let gate = self.gate;
        let timed_out = std::thread::scope(|scope| {
            let worker = scope.spawn(move || {
                let timed_out = rx
                    .recv_timeout(std::time::Duration::from_millis(250))
                    .is_err();
                let result = unsafe {
                    device.signal_semaphore(
                        &vk::SemaphoreSignalInfo::default().semaphore(gate).value(1),
                    )
                };
                (timed_out, result)
            });
            let output = f();
            let _ = tx.send(());
            let (timed_out, signal) = worker.join().expect("gate watchdog panicked");
            signal?;
            if timed_out {
                return Err(io::Error::other("controlled gate watchdog expired").into());
            }
            output
        });
        timed_out
    }
}
