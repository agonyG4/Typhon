#![cfg(feature = "syncobj-qualification")]

use ash::{Entry, vk};
use oblivion_one::syncobj::DrmSyncobjDevice;
use std::{
    ffi::CStr,
    fs::OpenOptions,
    os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd},
    os::unix::fs::MetadataExt,
};

/// Opt-in real GPU test. A host-controlled timeline holds a queue submission
/// pending until after the exported binary sync-file is attached to DRM.
#[test]
fn pending_gpu_fence_signals_release_timeline_without_cpu_release() {
    let node = std::env::var("TYPHON_SYNC_TEST_RENDER_NODE")
        .unwrap_or_else(|_| "/dev/dri/renderD128".into());
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(node)
        .unwrap();
    let drm = DrmSyncobjDevice::from_active_drm_file(&file).unwrap();
    let release = drm.create_timeline().unwrap();
    let rdev = file.metadata().unwrap().rdev();
    let major = i64::from(libc::major(rdev));
    let minor = i64::from(libc::minor(rdev));

    unsafe {
        let entry = Entry::load().unwrap();
        let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_2);
        let instance = entry
            .create_instance(
                &vk::InstanceCreateInfo::default().application_info(&app),
                None,
            )
            .unwrap();
        let required = [
            ash::ext::physical_device_drm::NAME,
            ash::khr::external_semaphore_fd::NAME,
        ];
        let (physical, family) = instance
            .enumerate_physical_devices()
            .unwrap()
            .into_iter()
            .find_map(|physical| {
                let extensions = instance
                    .enumerate_device_extension_properties(physical)
                    .ok()?;
                if !required.iter().all(|name| {
                    extensions
                        .iter()
                        .any(|ext| CStr::from_ptr(ext.extension_name.as_ptr()) == *name)
                }) {
                    return None;
                }
                let mut node = vk::PhysicalDeviceDrmPropertiesEXT::default();
                let mut props = vk::PhysicalDeviceProperties2::default().push_next(&mut node);
                instance.get_physical_device_properties2(physical, &mut props);
                if props.properties.api_version < vk::API_VERSION_1_2
                    || node.has_render == 0
                    || node.render_major != major
                    || node.render_minor != minor
                {
                    return None;
                }
                let mut timeline = vk::PhysicalDeviceTimelineSemaphoreFeatures::default();
                instance.get_physical_device_features2(
                    physical,
                    &mut vk::PhysicalDeviceFeatures2::default().push_next(&mut timeline),
                );
                if timeline.timeline_semaphore == 0 {
                    return None;
                }
                let mut external = vk::ExternalSemaphoreProperties::default();
                instance.get_physical_device_external_semaphore_properties(
                    physical,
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
                    .get_physical_device_queue_family_properties(physical)
                    .iter()
                    .position(|q| {
                        q.queue_count > 0 && q.queue_flags.contains(vk::QueueFlags::GRAPHICS)
                    })?;
                Some((physical, family as u32))
            })
            .expect("matching Vulkan device with timeline and sync-file export");
        let priorities = [1.0];
        let queues = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(family)
            .queue_priorities(&priorities)];
        let extensions = required.map(|n| n.as_ptr());
        let mut timeline_features =
            vk::PhysicalDeviceTimelineSemaphoreFeatures::default().timeline_semaphore(true);
        let device = instance
            .create_device(
                physical,
                &vk::DeviceCreateInfo::default()
                    .queue_create_infos(&queues)
                    .enabled_extension_names(&extensions)
                    .push_next(&mut timeline_features),
                None,
            )
            .unwrap();
        let queue = device.get_device_queue(family, 0);
        let mut timeline_type = vk::SemaphoreTypeCreateInfo::default()
            .semaphore_type(vk::SemaphoreType::TIMELINE)
            .initial_value(0);
        let gate = device
            .create_semaphore(
                &vk::SemaphoreCreateInfo::default().push_next(&mut timeline_type),
                None,
            )
            .unwrap();
        let fd_ext = ash::khr::external_semaphore_fd::Device::new(&instance, &device);
        let mut binaries = Vec::new();
        // Submit two distinct pending fences, released by different values
        // of the host gate. No client timeline is signalled by the CPU.
        for value in [1, 2] {
            let mut export = vk::ExportSemaphoreCreateInfo::default()
                .handle_types(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
            let binary = device
                .create_semaphore(
                    &vk::SemaphoreCreateInfo::default().push_next(&mut export),
                    None,
                )
                .unwrap();
            binaries.push(binary);
            let wait_values = [value];
            let signal_values = [0];
            let mut values = vk::TimelineSemaphoreSubmitInfo::default()
                .wait_semaphore_values(&wait_values)
                .signal_semaphore_values(&signal_values);
            let waits = [gate];
            let signals = [binary];
            let stages = [vk::PipelineStageFlags::ALL_COMMANDS];
            let submit = vk::SubmitInfo::default()
                .wait_semaphores(&waits)
                .wait_dst_stage_mask(&stages)
                .signal_semaphores(&signals)
                .push_next(&mut values);
            device
                .queue_submit(queue, &[submit], vk::Fence::null())
                .unwrap();
        }
        let attached = (|| -> Result<_, Box<dyn std::error::Error>> {
            let mut fds = Vec::new();
            for binary in &binaries {
                let raw = fd_ext.get_semaphore_fd(
                    &vk::SemaphoreGetFdInfoKHR::default()
                        .semaphore(*binary)
                        .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD),
                )?;
                if raw < 0 {
                    return Err("unexpected signalled fence".into());
                }
                fds.push(OwnedFd::from_raw_fd(raw));
            }
            let merged =
                oblivion_one::native::sync_file::merge_sync_files(fds[0].as_fd(), fds[1].as_fd())?;
            let initially_signaled = release.point_signaled(7)?;
            release.import_release_fence(7, fds[0].as_fd())?;
            // Same persistent release timeline, second point depends on
            // both reads, not just the first signalled fence.
            release.import_release_fence(9, merged.as_fd())?;
            let before = (
                initially_signaled,
                release.point_signaled(7)?,
                release.point_signaled(9)?,
            );
            Ok((fds, merged, before))
        })();
        device
            .signal_semaphore(&vk::SemaphoreSignalInfo::default().semaphore(gate).value(1))
            .unwrap();
        let between = attached.as_ref().ok().map(|(fds, _, _)| {
            let mut pollfd = libc::pollfd {
                fd: fds[0].as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let ready = libc::poll(&mut pollfd, 1, 5000);
            (ready, release.point_signaled(7), release.point_signaled(9))
        });
        // Always unblock the second submit before assertions and cleanup.
        device
            .signal_semaphore(&vk::SemaphoreSignalInfo::default().semaphore(gate).value(2))
            .unwrap();
        device.queue_wait_idle(queue).unwrap();
        let after = release.point_signaled(7);
        let merged_after = release.point_signaled(9);
        let next = release.point_signaled(10);
        for binary in binaries {
            device.destroy_semaphore(binary, None);
        }
        device.destroy_semaphore(gate, None);
        device.destroy_device(None);
        instance.destroy_instance(None);
        assert_eq!(attached.unwrap().2, (false, false, false));
        let (ready, first, merged) = between.unwrap();
        assert_eq!(ready, 1);
        assert!(first.unwrap());
        assert!(!merged.unwrap());
        assert!(after.unwrap());
        assert!(merged_after.unwrap());
        assert!(!next.unwrap());
    }
}
