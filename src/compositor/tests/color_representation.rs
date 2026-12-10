use super::*;
use wayland_protocols::wp::alpha_modifier::v1::client::{
    wp_alpha_modifier_surface_v1 as alpha, wp_alpha_modifier_v1 as alpha_manager,
};
use wayland_protocols::wp::color_representation::v1::client::{
    wp_color_representation_manager_v1 as color_manager,
    wp_color_representation_surface_v1 as color,
};

macro_rules! silent {
    ($interface:ty, $event:ty) => {
        impl Dispatch<$interface, ()> for RegistryTestState {
            fn event(
                _: &mut Self,
                _: &$interface,
                _: $event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
    };
}
silent!(alpha_manager::WpAlphaModifierV1, alpha_manager::Event);
silent!(alpha::WpAlphaModifierSurfaceV1, alpha::Event);
silent!(color::WpColorRepresentationSurfaceV1, color::Event);

#[derive(Debug, Default)]
struct ColorCapabilities {
    modes: Mutex<Vec<u32>>,
    pairs: Mutex<Vec<(u32, u32)>>,
    done: AtomicBool,
}
impl Dispatch<color_manager::WpColorRepresentationManagerV1, Arc<ColorCapabilities>>
    for RegistryTestState
{
    fn event(
        _: &mut Self,
        _: &color_manager::WpColorRepresentationManagerV1,
        event: color_manager::Event,
        caps: &Arc<ColorCapabilities>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            color_manager::Event::SupportedAlphaMode { alpha_mode } => {
                caps.modes.lock().unwrap().push(alpha_mode.into())
            }
            color_manager::Event::SupportedCoefficientsAndRanges {
                coefficients,
                range,
            } => caps
                .pairs
                .lock()
                .unwrap()
                .push((coefficients.into(), range.into())),
            color_manager::Event::Done => caps.done.store(true, Ordering::Relaxed),
            _ => {}
        }
    }
}

#[test]
fn alpha_modifier_commit_and_destroy_are_double_buffered() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind_cpu_composition(&socket_name).unwrap();
    let path = runtime_socket_path(&socket_name);
    let (commands, thread) = spawn_controllable_test_server(server);
    let connection = Connection::from_socket(UnixStream::connect(path).unwrap()).unwrap();
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
    let qh = queue.handle();
    let compositor = globals.bind(&qh, 1..=6, ()).unwrap();
    let wm_base = globals.bind(&qh, 1..=6, ()).unwrap();
    let shm = globals.bind(&qh, 1..=1, ()).unwrap();
    let manager: alpha_manager::WpAlphaModifierV1 = globals.bind(&qh, 1..=1, ()).unwrap();
    let mut state = RegistryTestState::default();
    let (surface, _, _) =
        create_test_buffered_toplevel(&compositor, &wm_base, &shm, &qh, 60, 40).unwrap();
    surface.commit();
    queue.roundtrip(&mut state).unwrap();
    let snapshot = || {
        let surfaces = capture_renderable_surface_snapshot(&commands);
        let surface = surfaces
            .iter()
            .find(|s| s.width == 60 && s.height == 40)
            .unwrap();
        (
            surface.alpha_multiplier,
            surface.generation,
            surface.buffer_id,
        )
    };
    let initial = snapshot();
    assert_eq!(initial.0, u32::MAX);
    let object = manager.get_surface(&surface, &qh, ());
    object.set_multiplier(u32::MAX / 2);
    queue.roundtrip(&mut state).unwrap();
    assert_eq!(snapshot(), initial);
    surface.commit();
    queue.roundtrip(&mut state).unwrap();
    let half = snapshot();
    assert_eq!(half.0, u32::MAX / 2);
    assert!(half.1 > initial.1);
    assert_eq!(half.2, initial.2);
    object.destroy();
    queue.roundtrip(&mut state).unwrap();
    assert_eq!(snapshot(), half);
    surface.commit();
    queue.roundtrip(&mut state).unwrap();
    assert_eq!(snapshot().0, u32::MAX);
    let server = stop_controllable_test_server(commands, thread);
    assert_eq!(server.state.compliance_metrics.protocol_errors_total, 0);
}

#[test]
fn color_representation_advertises_only_qualified_rgb_modes_and_rejects_chroma_on_rgb() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind_cpu_composition(&socket_name).unwrap();
    let path = runtime_socket_path(&socket_name);
    let (commands, thread) = spawn_controllable_test_server(server);
    let connection = Connection::from_socket(UnixStream::connect(path).unwrap()).unwrap();
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
    let qh = queue.handle();
    let compositor = globals.bind(&qh, 1..=6, ()).unwrap();
    let wm_base = globals.bind(&qh, 1..=6, ()).unwrap();
    let shm = globals.bind(&qh, 1..=1, ()).unwrap();
    let caps = Arc::new(ColorCapabilities::default());
    let manager: color_manager::WpColorRepresentationManagerV1 =
        globals.bind(&qh, 1..=1, caps.clone()).unwrap();
    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state).unwrap();
    assert!(caps.done.load(Ordering::Relaxed));
    assert_eq!(*caps.modes.lock().unwrap(), vec![0]);
    assert_eq!(*caps.pairs.lock().unwrap(), vec![(1, 1)]);
    let (surface, _, _) =
        create_test_buffered_toplevel(&compositor, &wm_base, &shm, &qh, 60, 40).unwrap();
    surface.commit();
    queue.roundtrip(&mut state).unwrap();
    let object = manager.get_surface(&surface, &qh, ());
    object.set_alpha_mode(color::AlphaMode::PremultipliedElectrical);
    object.set_coefficients_and_range(color::Coefficients::Identity, color::Range::Full);
    surface.commit();
    queue.roundtrip(&mut state).unwrap();
    object.set_chroma_location(color::ChromaLocation::Type0);
    queue.roundtrip(&mut state).unwrap(); // validation is at commit, not the setter
    surface.commit();
    assert!(queue.roundtrip(&mut state).is_err());
    let _ = stop_controllable_test_server(commands, thread);
}

#[cfg(feature = "vulkan-yuv-qualification")]
#[test]
#[ignore = "requires hardware-exportable NV12"]
fn color_representation_real_wayland_nv12_commit_metadata() {
    use crate::render_backend::{
        buffer::{DrmFormat, DrmModifier},
        egl_gles::{EglGlesDmabufFeedback, EglGlesDmabufFormat},
        vulkan_yuv::{VulkanYuvBackend, qualification},
        yuv::{Chroma420Location, Yuv420Format},
    };
    use std::os::unix::fs::MetadataExt;
    let path = "/dev/dri/renderD128";
    let dev = std::fs::metadata(path).unwrap().rdev();
    let producer = VulkanYuvBackend::new(libc::major(dev).into(), libc::minor(dev).into()).unwrap();
    let source = qualification::exported_source(&producer, Yuv420Format::Nv12, 0).unwrap();
    let socket_name = unique_socket_name();
    let mut server = OwnCompositorServer::bind_cpu_composition(&socket_name).unwrap();
    use crate::compositor::gpu_protocol_capabilities::{
        GpuFormat, GpuProtocolCapabilities, GpuProtocolProbe, inspect_render_node,
    };
    let mut probe = GpuProtocolProbe::valid_for_tests();
    let nv12 = GpuFormat::new(source.format().as_fourcc(), 0);
    probe.importer_formats.push(nv12);
    probe.feedback_format_table.push(nv12);
    probe.dmabuf_device = Some(dev);
    probe.feedback_main_device = Some(dev);
    probe.render_node = inspect_render_node(Some(std::path::Path::new(path)));
    probe.syncobj_device = None;
    server
        .enable_gpu_buffer_protocols_with_capabilities(GpuProtocolCapabilities::from_probe(probe));
    server.set_dmabuf_feedback(
        EglGlesDmabufFeedback::from_formats([
            EglGlesDmabufFormat::new(DrmFormat::Argb8888, DrmModifier::LINEAR),
            EglGlesDmabufFormat::new(source.format(), DrmModifier::LINEAR),
        ]),
        Some(dev),
        Some(path.into()),
    );
    let (commands, thread) = spawn_controllable_test_server(server);
    let connection =
        Connection::from_socket(UnixStream::connect(runtime_socket_path(&socket_name)).unwrap())
            .unwrap();
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ()).unwrap();
    let wm_base = globals.bind(&qh, 1..=6, ()).unwrap();
    let shm = globals.bind(&qh, 1..=1, ()).unwrap();
    let dmabuf: client_zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1 =
        globals.bind(&qh, 3..=3, ()).unwrap();
    let manager: color_manager::WpColorRepresentationManagerV1 = globals
        .bind(&qh, 1..=1, Arc::new(ColorCapabilities::default()))
        .unwrap();
    let (surface, _, _) =
        create_test_buffered_toplevel(&compositor, &wm_base, &shm, &qh, 64, 64).unwrap();
    surface.commit();
    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state).unwrap();
    let params = dmabuf.create_params(&qh, ());
    for plane in source.planes() {
        let d = plane.descriptor();
        params.add(
            plane.fd(),
            d.plane_index,
            d.offset,
            d.stride,
            (d.modifier.0 >> 32) as u32,
            d.modifier.0 as u32,
        );
    }
    let buffer = params.create_immed(
        64,
        64,
        source.format().as_fourcc(),
        client_zwp_linux_buffer_params_v1::Flags::empty(),
        &qh,
        (),
    );
    let object = manager.get_surface(&surface, &qh, ());
    object.set_chroma_location(color::ChromaLocation::Type5);
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, 64, 64);
    surface.commit();
    queue.roundtrip(&mut state).unwrap();
    let snapshot = || {
        capture_renderable_surface_snapshot(&commands)
            .into_iter()
            .find(|s| s.color_conversion.is_some())
            .unwrap()
    };
    let initial = snapshot();
    assert_eq!(
        initial.color_conversion.unwrap().chroma_location,
        Chroma420Location::Type5
    );
    object.set_chroma_location(color::ChromaLocation::Type2);
    queue.roundtrip(&mut state).unwrap();
    assert_eq!(snapshot().color_conversion, initial.color_conversion);
    surface.commit();
    queue.roundtrip(&mut state).unwrap();
    let updated = snapshot();
    assert_eq!(updated.buffer_id, initial.buffer_id);
    assert_eq!(
        updated.color_conversion.unwrap().chroma_location,
        Chroma420Location::Type2
    );
    assert!(updated.generation > initial.generation);
    object.destroy();
    surface.commit();
    queue.roundtrip(&mut state).unwrap();
    assert_eq!(
        snapshot().color_conversion.unwrap().chroma_location,
        Chroma420Location::Type0
    );
    let server = stop_controllable_test_server(commands, thread);
    assert_eq!(server.state.compliance_metrics.protocol_errors_total, 0);
}

// The color-management global is exposed here only by the explicit test
// capability. Normal CPU/GLES registry policy remains unchanged.
mod image_color_wire {
    use super::*;
    use wayland_protocols::wp::color_management::v1::client::{
        wp_color_management_surface_v1 as surface_color, wp_color_manager_v1 as manager,
        wp_image_description_creator_params_v1 as params, wp_image_description_v1 as desc,
    };
    silent!(
        surface_color::WpColorManagementSurfaceV1,
        surface_color::Event
    );
    silent!(params::WpImageDescriptionCreatorParamsV1, params::Event);
    #[derive(Default)]
    struct Caps {
        tfs: Mutex<Vec<u32>>,
        done: AtomicBool,
    }
    impl Dispatch<manager::WpColorManagerV1, Arc<Caps>> for RegistryTestState {
        fn event(
            _: &mut Self,
            _: &manager::WpColorManagerV1,
            event: manager::Event,
            caps: &Arc<Caps>,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                manager::Event::SupportedTfNamed { tf } => caps.tfs.lock().unwrap().push(tf.into()),
                manager::Event::Done => caps.done.store(true, Ordering::Relaxed),
                _ => {}
            }
        }
    }
    #[derive(Default)]
    struct DescriptionEvents {
        ready: Mutex<Vec<u64>>,
        failed: AtomicBool,
    }
    impl Dispatch<desc::WpImageDescriptionV1, Arc<DescriptionEvents>> for RegistryTestState {
        fn event(
            _: &mut Self,
            _: &desc::WpImageDescriptionV1,
            event: desc::Event,
            data: &Arc<DescriptionEvents>,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                desc::Event::Ready { identity } => {
                    data.ready.lock().unwrap().push(u64::from(identity))
                }
                desc::Event::Ready2 {
                    identity_hi,
                    identity_lo,
                } => data
                    .ready
                    .lock()
                    .unwrap()
                    .push((u64::from(identity_hi) << 32) | u64::from(identity_lo)),
                desc::Event::Failed { .. } => data.failed.store(true, Ordering::Relaxed),
                _ => {}
            }
        }
    }
    #[test]
    fn image_color_wire_valid_description_copy_reset_and_duplicate_owner() {
        for version in [1, 3] {
            let socket_name = unique_socket_name();
            let server = OwnCompositorServer::bind_with_capabilities(
                &socket_name,
                false,
                InputProtocolCapabilities::desktop_baseline(),
                SelectionProtocolCapabilities::safe_baseline(),
                RendererProtocolCapabilities {
                    color_management: true,
                    background_effect: false,
                },
            )
            .unwrap();
            let (commands, thread) = spawn_controllable_test_server(server);
            let connection = Connection::from_socket(
                UnixStream::connect(runtime_socket_path(&socket_name)).unwrap(),
            )
            .unwrap();
            let (globals, mut queue) =
                registry_queue_init::<RegistryTestState>(&connection).unwrap();
            let qh = queue.handle();
            let caps = Arc::new(Caps::default());
            let manager: manager::WpColorManagerV1 =
                globals.bind(&qh, version..=version, caps.clone()).unwrap();
            let compositor: client_wl_compositor::WlCompositor =
                globals.bind(&qh, 1..=6, ()).unwrap();
            let mut state = RegistryTestState::default();
            queue.roundtrip(&mut state).unwrap();
            let tf = if version == 1 { 9 } else { 14 };
            assert!(caps.done.load(Ordering::Relaxed));
            assert_eq!(*caps.tfs.lock().unwrap(), vec![tf]);
            let creator = manager.create_parametric_creator(&qh, ());
            creator.set_tf_named(manager::TransferFunction::try_from(tf).unwrap());
            creator.set_primaries_named(manager::Primaries::Srgb);
            let events = Arc::new(DescriptionEvents::default());
            let description = creator.create(&qh, events.clone());
            queue.roundtrip(&mut state).unwrap();
            assert_eq!(*events.ready.lock().unwrap(), vec![1]);
            assert!(!events.failed.load(Ordering::Relaxed));
            let surface = compositor.create_surface(&qh, ());
            let color = manager.get_surface(&surface, &qh, ());
            color.set_image_description(&description, manager::RenderIntent::Perceptual);
            description.destroy(); // Copy semantics before surface commit.
            surface.commit();
            queue.roundtrip(&mut state).unwrap();
            color.destroy();
            surface.commit();
            queue.roundtrip(&mut state).unwrap();
            let _new = manager.get_surface(&surface, &qh, ());
            queue.roundtrip(&mut state).unwrap();
            let _duplicate = manager.get_surface(&surface, &qh, ());
            assert!(queue.roundtrip(&mut state).is_err());
            let server = stop_controllable_test_server(commands, thread);
            assert!(server.state.compliance_metrics.protocol_errors_total >= 1);
        }
    }
}
