use std::{fs::File, num::NonZeroU64, os::fd::AsFd, path::PathBuf};

use crate::compositor::FrameCallbackAdmission;
use crate::compositor::{
    DesktopWindowKind, LiveRoleInstance, PermanentSurfaceRole, RenderGenerationCause,
    ResizeInteractionId, SurfacePlacement, SurfacePublicationSource, SurfaceRoleLifecycle,
    SurfaceTargetRect, TriggerReleaseDelivery, WindowConstraints, WindowInteractionButtonRelease,
    WindowInteractionKind, WindowMetadata, X11MoveResizeBeginResult, XwaylandSurfaceState,
};
use crate::xwayland::xwm::{
    X11ConfigureFlags, X11ConfigureRequest, X11Geometry, X11MoveResizeDirection,
    X11MoveResizeRequest, X11PublishedState, X11WindowLifecycle, X11WindowSnapshot, X11WindowType,
    X11WindowTypes, XwmAssociationEvent, XwmCommand, XwmEvent,
};
use crate::xwayland::{X11WindowHandle, XwaylandAssociationEvent, XwaylandGeneration};
use wayland_client::protocol::{
    wl_buffer as client_wl_buffer, wl_compositor as client_wl_compositor,
    wl_seat as client_wl_seat, wl_shm as client_wl_shm, wl_shm_pool as client_wl_shm_pool,
    wl_surface as client_wl_surface,
};
use wayland_client::{Connection, EventQueue, Proxy, globals::registry_queue_init};
use wayland_protocols::xwayland::shell::v1::client::{
    xwayland_shell_v1 as client_xwayland_shell_v1,
    xwayland_surface_v1 as client_xwayland_surface_v1,
};

#[path = "xwayland_admission_lifecycle.rs"]
mod xwayland_admission_lifecycle;

fn assert_window_open_ownership(
    state: &crate::compositor::CompositorState,
    root_surface_id: u32,
    scene_node_id: crate::core::SceneNodeId,
) -> crate::animation_control::AnimationEffect {
    let effect = state.animation_control.effective_effect(
        crate::animation_control::AnimationSlot::WindowOpen,
        state.animation_runtime_capabilities(),
    );
    assert!(
        matches!(
            effect,
            crate::animation_control::AnimationEffect::WindowScale
                | crate::animation_control::AnimationEffect::WindowGlide
        ),
        "expected an active WindowOpen effect, got {effect:?}"
    );

    let geometry_transaction = state
        .presentation_animator
        .track_transaction(scene_node_id)
        .expect("WindowOpen geometry transaction");
    let opacity_transaction = state
        .presentation_animator
        .opacity_track_transaction(scene_node_id);
    match effect {
        crate::animation_control::AnimationEffect::WindowScale => assert!(
            opacity_transaction.is_none(),
            "WindowScale owns Geometry only"
        ),
        crate::animation_control::AnimationEffect::WindowGlide => assert_eq!(
            opacity_transaction,
            Some(geometry_transaction),
            "WindowGlide Geometry and Opacity belong to one open transaction"
        ),
        _ => unreachable!("effect was checked above"),
    }

    let activity = state.window_open_presentation_activity(root_surface_id);
    assert!(
        activity.geometry_exact,
        "WindowOpen owns the exact Geometry member: root={root_surface_id}, attached_root={:?}, owner_keys={:?}, active_member={:?}",
        state
            .window_id_for_surface(root_surface_id)
            .and_then(|window_id| state.window(window_id))
            .map(|window| window.root_surface_id),
        state
            .window_open_presentation_ownership
            .keys()
            .copied()
            .collect::<Vec<_>>(),
        state.presentation_animator.active_transaction_member(
            scene_node_id,
            crate::presentation_animation::PresentationPropertyKind::Geometry,
        )
    );
    assert_eq!(
        activity.opacity_exact,
        effect == crate::animation_control::AnimationEffect::WindowGlide,
        "WindowOpen Opacity ownership follows the effective effect"
    );
    effect
}

#[test]
fn xwayland_shell_protocol_error_is_attributed() {
    let socket_name = super::unique_socket_name();
    let mut server = super::OwnCompositorServer::bind_cpu_composition(&socket_name)
        .expect("bind compositor server");
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).expect("nonzero generation"));
    let (server_stream, client_stream) = std::os::unix::net::UnixStream::pair().unwrap();
    server
        .insert_xwayland_client(server_stream, generation)
        .expect("insert private XWayland client");
    let (running, server_thread) = super::spawn_test_server(server);
    let connection = Connection::from_socket(client_stream).expect("create Wayland client");
    let (globals, queue) = registry_queue_init::<super::RegistryTestState>(&connection)
        .expect("read compositor globals");
    let qh = queue.handle();
    let shell: client_xwayland_shell_v1::XwaylandShellV1 =
        globals.bind(&qh, 1..=1, ()).expect("bind XWayland shell");
    let compositor: client_wl_compositor::WlCompositor =
        globals.bind(&qh, 1..=6, ()).expect("bind compositor");
    let surface = compositor.create_surface(&qh, ());
    let xwayland_surface = shell.get_xwayland_surface(&surface, &qh, ());
    xwayland_surface.set_serial(0, 0);
    connection.flush().expect("flush invalid association");
    assert!(connection.roundtrip().is_err());
    let error = connection
        .protocol_error()
        .expect("invalid XWayland serial must be a protocol error");
    assert_eq!(error.object_interface, "xwayland_surface_v1");
    assert_eq!(
        error.code,
        client_xwayland_surface_v1::Error::InvalidSerial as u32
    );

    let server = super::stop_test_server(running, server_thread);
    let record = server
        .state
        .protocol_error_trace
        .records()
        .next()
        .expect("XWayland protocol error should be attributed");
    assert_eq!(
        record.interface,
        super::ProtocolErrorInterface::XwaylandShell
    );
    assert_eq!(record.category, super::ProtocolErrorCategory::Wire);
    assert_eq!(
        record.error_code,
        Some(client_xwayland_surface_v1::Error::InvalidSerial as u32)
    );
    assert_eq!(record.xwayland_generation, Some(1));
}

#[test]
fn surface_destroy_with_live_xwayland_role_leaves_role_inert() {
    let socket_name = super::unique_socket_name();
    let mut server = super::OwnCompositorServer::bind_cpu_composition(&socket_name)
        .expect("bind compositor server");
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).expect("nonzero generation"));
    let (server_stream, client_stream) = std::os::unix::net::UnixStream::pair().unwrap();
    server
        .insert_xwayland_client(server_stream, generation)
        .expect("insert private XWayland client");
    let (commands, server_thread) = super::spawn_controllable_test_server(server);

    let connection = Connection::from_socket(client_stream).expect("create Wayland client");
    let (globals, mut queue) = registry_queue_init::<super::RegistryTestState>(&connection)
        .expect("read compositor globals");
    let qh = queue.handle();
    let shell: client_xwayland_shell_v1::XwaylandShellV1 =
        globals.bind(&qh, 1..=1, ()).expect("bind XWayland shell");
    let compositor: client_wl_compositor::WlCompositor =
        globals.bind(&qh, 1..=6, ()).expect("bind compositor");
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).expect("bind shm");
    let surface = compositor.create_surface(&qh, ());
    let protocol_surface_id = surface.id().protocol_id();
    let xwayland_surface = shell.get_xwayland_surface(&surface, &qh, ());
    xwayland_surface.set_serial(0x0123_4567, 0x89ab_cdef);
    surface.commit();
    connection.flush().expect("flush association");
    queue
        .roundtrip(&mut super::RegistryTestState::default())
        .expect("complete association");

    let file = super::create_test_shm_file(&[0xffff_0000, 0xff00_ff00, 0xff00_00ff, 0xffff_ffff])
        .expect("create shm buffer");
    let pool = shm.create_pool(file.as_fd(), 16, &qh, ());
    let buffer = pool.create_buffer(0, 2, 2, 8, client_wl_shm::Format::Argb8888, &qh, ());
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, 2, 2);
    surface.commit();
    connection.flush().expect("flush first buffer");
    queue
        .roundtrip(&mut super::RegistryTestState::default())
        .expect("complete first buffer commit");
    let internal_surface_id = super::resolve_internal_surface_id(&commands, protocol_surface_id);
    assert!(
        super::capture_surface_buffer_ownership(&commands, internal_surface_id)
            .current_surface_buffer
    );

    surface.destroy();
    connection.flush().expect("flush surface destruction");
    connection
        .roundtrip()
        .expect("surface-first XWayland teardown keeps the client connected");
    xwayland_surface.set_serial(0x1111_2222, 0x3333_4444);
    connection
        .flush()
        .expect("flush late XWayland role request");
    connection
        .roundtrip()
        .expect("late XWayland role requests are inert after surface teardown");
    xwayland_surface.destroy();
    connection.flush().expect("flush role destruction");
    connection
        .roundtrip()
        .expect("late XWayland role destruction is idempotent");

    let server = super::stop_controllable_test_server(commands, server_thread);
    assert_eq!(server.state.compliance_metrics.protocol_errors_total, 0);
    assert_eq!(
        server
            .state
            .compliance_metrics
            .lifecycle_surface_destroy_with_role_total,
        1
    );
    assert!(
        !server
            .state
            .surface_resources
            .contains_key(&internal_surface_id)
    );
    assert!(
        !server
            .state
            .xwayland
            .surface_states
            .contains_key(&internal_surface_id)
    );
    assert!(
        !server
            .state
            .xwayland
            .surface_resources
            .contains_key(&internal_surface_id)
    );
    assert!(
        !server
            .state
            .current_surface_buffers
            .contains_key(&internal_surface_id)
    );
    assert!(
        !server
            .state
            .renderable_surfaces
            .iter()
            .any(|renderable| renderable.surface_id == internal_surface_id)
    );
    assert!(
        server
            .state
            .focused_surface
            .as_ref()
            .is_none_or(|focused| super::compositor_surface_id(focused) != internal_surface_id)
    );
    assert!(
        server
            .state
            .keyboard_surface
            .as_ref()
            .is_none_or(|focused| super::compositor_surface_id(focused) != internal_surface_id)
    );
    assert!(
        server
            .state
            .pointer_surface
            .as_ref()
            .is_none_or(|focused| super::compositor_surface_id(focused) != internal_surface_id)
    );
}

#[path = "xwayland_admission.rs"]
mod xwayland_admission;
#[path = "xwayland_border_policy.rs"]
mod xwayland_border_policy;
#[path = "xwayland_decoration.rs"]
mod xwayland_decoration;
#[path = "xwayland_focus.rs"]
mod xwayland_focus;
#[path = "xwayland_geometry_ordering.rs"]
mod xwayland_geometry_ordering;
#[path = "xwayland_pointer_batch.rs"]
mod xwayland_pointer_batch;
#[path = "xwayland_resize_visual.rs"]
mod xwayland_resize_visual;
#[path = "xwayland_resize_visual_ownership.rs"]
mod xwayland_resize_visual_ownership;
#[path = "xwayland_root_stack.rs"]
mod xwayland_root_stack;
#[path = "xwayland_tiled.rs"]
mod xwayland_tiled;

struct FirstBufferFixture {
    server: super::OwnCompositorServer,
    connection: Connection,
    queue: EventQueue<super::RegistryTestState>,
    surface: client_wl_surface::WlSurface,
    _pool: client_wl_shm_pool::WlShmPool,
    _file: File,
    _buffer: client_wl_buffer::WlBuffer,
    surface_id: u32,
    initial_buffer_id: u64,
}

fn first_buffer_fixture() -> FirstBufferFixture {
    first_buffer_fixture_with_buffer_size(2, 2)
}

fn first_buffer_fixture_with_buffer_size(width: u32, height: u32) -> FirstBufferFixture {
    let socket_name = super::unique_socket_name();
    let mut server = super::OwnCompositorServer::bind_cpu_composition(&socket_name)
        .expect("bind compositor server");
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).expect("nonzero generation"));
    let (server_stream, client_stream) = std::os::unix::net::UnixStream::pair().unwrap();
    server
        .insert_xwayland_client(server_stream, generation)
        .expect("insert private XWayland client");
    let (running, server_thread) = super::spawn_test_server(server);

    let connection = Connection::from_socket(client_stream).expect("create Wayland client");
    let (globals, mut queue) = registry_queue_init::<super::RegistryTestState>(&connection)
        .expect("read compositor globals");
    let qh = queue.handle();
    let shell: client_xwayland_shell_v1::XwaylandShellV1 =
        globals.bind(&qh, 1..=1, ()).expect("bind XWayland shell");
    let compositor: client_wl_compositor::WlCompositor =
        globals.bind(&qh, 1..=6, ()).expect("bind compositor");
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).expect("bind shm");
    let surface = compositor.create_surface(&qh, ());
    let xwayland_surface = shell.get_xwayland_surface(&surface, &qh, ());
    xwayland_surface.set_serial(0x0123_4567, 0x89ab_cdef);
    surface.commit();
    connection.flush().expect("flush association");
    queue
        .roundtrip(&mut super::RegistryTestState::default())
        .expect("complete association");

    let pixel_count = usize::try_from(width)
        .expect("test buffer width fits usize")
        .checked_mul(usize::try_from(height).expect("test buffer height fits usize"))
        .expect("test buffer pixel count fits usize");
    let pixels = if (width, height) == (2, 2) {
        vec![
            0xffff_0000,
            0xff00_ff00,
            0xff00_00ff,
            0xffff_ffff,
            0xff10_1010,
            0xff20_2020,
            0xff30_3030,
            0xff40_4040,
        ]
    } else {
        vec![0xffff_ffff; pixel_count]
    };
    let file = super::create_test_shm_file(&pixels).expect("create shm buffer");
    let pool_size = i32::try_from(pixels.len() * 4).expect("test shm pool size fits i32");
    let pool = shm.create_pool(file.as_fd(), pool_size, &qh, ());
    let buffer = pool.create_buffer(
        0,
        i32::try_from(width).expect("test buffer width fits i32"),
        i32::try_from(height).expect("test buffer height fits i32"),
        i32::try_from(width * 4).expect("test buffer stride fits i32"),
        client_wl_shm::Format::Argb8888,
        &qh,
        (),
    );
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(
        0,
        0,
        i32::try_from(width).expect("test buffer width fits i32"),
        i32::try_from(height).expect("test buffer height fits i32"),
    );
    surface.commit();
    connection.flush().expect("flush first buffer");
    queue
        .roundtrip(&mut super::RegistryTestState::default())
        .expect("complete first buffer commit");

    let mut server = super::stop_test_server(running, server_thread);
    let associations = server.take_xwayland_association_events();
    let surface_id = associations
        .iter()
        .find_map(|event| match event {
            XwaylandAssociationEvent::Committed { surface_id, .. } => Some(*surface_id),
            XwaylandAssociationEvent::Removed { .. } => None,
        })
        .expect("association has compositor surface id");
    let initial_buffer_id = server
        .current_surface_buffer_id(surface_id)
        .expect("first buffer retained");
    assert!(server.take_xwayland_client_disconnect_events().is_empty());
    FirstBufferFixture {
        server,
        connection,
        queue,
        surface,
        _pool: pool,
        _file: file,
        _buffer: buffer,
        surface_id,
        initial_buffer_id: initial_buffer_id.get(),
    }
}

struct StationaryPointerXwaylandFixture {
    server: super::OwnCompositorServer,
    connection: Connection,
    queue: EventQueue<super::RegistryTestState>,
    _seat: client_wl_seat::WlSeat,
    _pointer: super::client_wl_pointer::WlPointer,
    _parent_surface: client_wl_surface::WlSurface,
    _popup_surface: client_wl_surface::WlSurface,
    _pool: client_wl_shm_pool::WlShmPool,
    _file: File,
    _parent_buffer: client_wl_buffer::WlBuffer,
    _popup_buffer: client_wl_buffer::WlBuffer,
    parent_surface_id: u32,
    popup_surface_id: u32,
}

fn stationary_pointer_xwayland_fixture() -> StationaryPointerXwaylandFixture {
    let socket_name = super::unique_socket_name();
    let mut server = super::OwnCompositorServer::bind_cpu_composition(&socket_name)
        .expect("bind compositor server");
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).expect("nonzero generation"));
    let (server_stream, client_stream) = std::os::unix::net::UnixStream::pair().unwrap();
    server
        .insert_xwayland_client(server_stream, generation)
        .expect("insert private XWayland client");
    let (running, server_thread) = super::spawn_test_server(server);

    let connection = Connection::from_socket(client_stream).expect("create Wayland client");
    let (globals, mut queue) = registry_queue_init::<super::RegistryTestState>(&connection)
        .expect("read compositor globals");
    let qh = queue.handle();
    let shell: client_xwayland_shell_v1::XwaylandShellV1 =
        globals.bind(&qh, 1..=1, ()).expect("bind XWayland shell");
    let compositor: client_wl_compositor::WlCompositor =
        globals.bind(&qh, 1..=6, ()).expect("bind compositor");
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).expect("bind shm");
    let seat: client_wl_seat::WlSeat = globals.bind(&qh, 5..=5, ()).expect("bind seat");
    let pointer = seat.get_pointer(&qh, ());
    let parent_surface = compositor.create_surface(&qh, ());
    let parent_shell_surface = shell.get_xwayland_surface(&parent_surface, &qh, ());
    parent_shell_surface.set_serial(0x1111_2222, 0x3333_4444);
    parent_surface.commit();
    let popup_surface = compositor.create_surface(&qh, ());
    let popup_shell_surface = shell.get_xwayland_surface(&popup_surface, &qh, ());
    popup_shell_surface.set_serial(0x5555_6666, 0x7777_8888);
    popup_surface.commit();

    let file = super::create_test_shm_file(&[
        0xffff_0000,
        0xff00_ff00,
        0xff00_00ff,
        0xffff_ffff,
        0xff10_1010,
        0xff20_2020,
        0xff30_3030,
        0xff40_4040,
    ])
    .expect("create shm buffer");
    let pool = shm.create_pool(file.as_fd(), 32, &qh, ());
    let parent_buffer = pool.create_buffer(0, 2, 2, 8, client_wl_shm::Format::Argb8888, &qh, ());
    parent_surface.attach(Some(&parent_buffer), 0, 0);
    parent_surface.damage_buffer(0, 0, 2, 2);
    parent_surface.commit();
    let popup_buffer = pool.create_buffer(16, 2, 2, 8, client_wl_shm::Format::Argb8888, &qh, ());
    popup_surface.attach(Some(&popup_buffer), 0, 0);
    popup_surface.damage_buffer(0, 0, 2, 2);
    popup_surface.commit();
    connection.flush().expect("flush XWayland surfaces");
    queue
        .roundtrip(&mut super::RegistryTestState::default())
        .expect("complete XWayland surface commits");

    let mut server = super::stop_test_server(running, server_thread);
    let parent_serial =
        crate::xwayland::serial_from_parts(0x1111_2222, 0x3333_4444).expect("parent serial");
    let popup_serial =
        crate::xwayland::serial_from_parts(0x5555_6666, 0x7777_8888).expect("popup serial");
    let associations = server.take_xwayland_association_events();
    let surface_for_serial = |serial| {
        associations.iter().find_map(|event| match event {
            XwaylandAssociationEvent::Committed {
                serial: event_serial,
                surface_id,
                ..
            } if *event_serial == serial => Some(*surface_id),
            _ => None,
        })
    };
    let parent_surface_id = surface_for_serial(parent_serial).expect("parent association");
    let popup_surface_id = surface_for_serial(popup_serial).expect("popup association");
    StationaryPointerXwaylandFixture {
        server,
        connection,
        queue,
        _seat: seat,
        _pointer: pointer,
        _parent_surface: parent_surface,
        _popup_surface: popup_surface,
        _pool: pool,
        _file: file,
        _parent_buffer: parent_buffer,
        _popup_buffer: popup_buffer,
        parent_surface_id,
        popup_surface_id,
    }
}

fn prepare_pending_xwayland_restore(
    fixture: &mut StationaryPointerXwaylandFixture,
    geometry: X11Geometry,
) -> (
    crate::core::WindowId,
    X11WindowHandle,
    crate::compositor::state_data::CurrentSurfaceBuffer,
) {
    let mut snapshot = fake_snapshot();
    snapshot.surface_id = fixture.parent_surface_id;
    snapshot.geometry = geometry;
    let handle = snapshot.handle;
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));
    let window_id = fixture
        .server
        .state
        .window_id_for_x11_handle(handle)
        .expect("admitted X11 window");
    assert!(fixture.server.state.set_x11_geometry(handle, geometry));
    let replacement_source_content = fixture
        .server
        .state
        .current_surface_buffers
        .get(&fixture.parent_surface_id)
        .cloned()
        .expect("initial root buffer before its association is retired");
    fixture
        .server
        .set_lifecycle_animation_renderer_available(false);
    assert!(fixture.server.state.minimize_desktop_window(window_id));
    fixture
        .server
        .state
        .remove_current_surface_buffer(fixture.popup_surface_id);
    fixture
        .server
        .apply_xwayland_association_event(XwmAssociationEvent::Associated {
            generation: handle.generation(),
            window: handle,
            surface_id: fixture.popup_surface_id,
        });
    assert!(
        fixture
            .server
            .state
            .restore_minimized_desktop_window(window_id)
    );
    assert!(
        fixture
            .server
            .state
            .pending_xwayland_restores
            .contains_key(&window_id)
    );
    assert!(fixture.server.renderable_surfaces().is_empty());
    (window_id, handle, replacement_source_content)
}

fn replacement_xwayland_content(
    source_content: &crate::compositor::state_data::CurrentSurfaceBuffer,
    width: u32,
    height: u32,
    x: i32,
    y: i32,
) -> crate::compositor::state_data::CurrentSurfaceBuffer {
    let mut content = source_content.clone();
    let crate::compositor::state_data::CurrentSurfaceBuffer::Materialized(materialized) =
        &mut content
    else {
        panic!("test source buffer is materialized");
    };
    materialized.surface_size = Some(
        crate::render_backend::buffer::BufferSize::new(width, height)
            .expect("positive logical test surface size"),
    );
    materialized.x = x;
    materialized.y = y;
    content
}

fn commit_replacement_xwayland_content(
    fixture: &mut StationaryPointerXwaylandFixture,
    source_content: &crate::compositor::state_data::CurrentSurfaceBuffer,
    width: u32,
    height: u32,
    x: i32,
    y: i32,
) {
    let content = replacement_xwayland_content(source_content, width, height, x, y);
    assert!(fixture.server.state.commit_xwayland_surface_buffer(
        fixture.popup_surface_id,
        content,
        Vec::new(),
        SurfacePublicationSource::Immediate,
    ));
}

fn assert_xwayland_restore_lifecycle_rect(
    fixture: &StationaryPointerXwaylandFixture,
    window_id: crate::core::WindowId,
    expected: crate::compositor::PresentationRect,
) {
    let scene_node_id = fixture
        .server
        .state
        .scene_node_id_for_window_group(window_id)
        .expect("X11 window scene node");
    let visual_group = fixture
        .server
        .state
        .lifecycle_visual_group_for_scene_node(scene_node_id)
        .expect("restore lifecycle visual group");
    assert_eq!(visual_group.canonical_client_rect, expected);
    assert_eq!(visual_group.presented_source_client_rect, expected);
}

fn admit_first_buffer(fixture: &mut FirstBufferFixture, x: i32, y: i32) {
    let mut snapshot = fake_snapshot();
    snapshot.surface_id = fixture.surface_id;
    snapshot.geometry.x = x;
    snapshot.geometry.y = y;
    let commands = fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));
    assert!(
        commands
            .iter()
            .any(|command| matches!(command, XwmCommand::SyncClientLists { .. }))
    );
}

#[test]
fn astrea_occupancy_uses_only_eligible_live_x11_roles() {
    let mut fixture = first_buffer_fixture();
    admit_first_buffer(&mut fixture, 37, 42);

    let handle = fake_snapshot().handle;
    let window_id = fixture
        .server
        .state
        .window_id_for_x11_handle(handle)
        .expect("admitted X11 window");
    assert_eq!(
        fixture
            .server
            .state
            .astrea_toplevel_kind_if_eligible(window_id),
        Some(crate::compositor::AstreaToplevelKind::X11Toplevel)
    );
    assert!(
        fixture
            .server
            .state
            .regular_workspace_occupancy()
            .contains(&crate::wm::WorkspaceId::new(1).unwrap())
    );

    fixture
        .server
        .state
        .window_mut(window_id)
        .unwrap()
        .management = Some(crate::wm::WindowManagementState::new(
        crate::wm::WorkspaceLocation::Special(crate::wm::SpecialWorkspaceId::DEFAULT),
    ));
    assert!(
        fixture
            .server
            .state
            .regular_workspace_occupancy()
            .is_empty()
    );
    fixture
        .server
        .state
        .window_mut(window_id)
        .unwrap()
        .management = Some(crate::wm::WindowManagementState::new(
        crate::wm::WorkspaceLocation::Regular(crate::wm::WorkspaceId::new(1).unwrap()),
    ));
    assert!(
        fixture
            .server
            .state
            .regular_workspace_occupancy()
            .contains(&crate::wm::WorkspaceId::new(1).unwrap())
    );

    assert!(fixture.server.state.apply_x11_metadata_delta(
        handle,
        crate::xwayland::xwm::X11MetadataDelta::WindowTypes(X11WindowTypes::new(vec![
            X11WindowType::Dialog,
        ]))
    ));
    assert_eq!(
        fixture
            .server
            .state
            .astrea_toplevel_kind_if_eligible(window_id),
        Some(crate::compositor::AstreaToplevelKind::X11Dialog)
    );
    assert!(
        fixture
            .server
            .state
            .regular_workspace_occupancy()
            .contains(&crate::wm::WorkspaceId::new(1).unwrap())
    );

    for window_type in [
        X11WindowType::PopupMenu,
        X11WindowType::Notification,
        X11WindowType::Dock,
    ] {
        assert!(fixture.server.state.apply_x11_metadata_delta(
            handle,
            crate::xwayland::xwm::X11MetadataDelta::WindowTypes(X11WindowTypes::new(vec![
                window_type,
            ]))
        ));
        assert_eq!(
            fixture
                .server
                .state
                .astrea_toplevel_kind_if_eligible(window_id),
            None
        );
        assert!(
            !fixture
                .server
                .state
                .regular_workspace_occupancy()
                .contains(&crate::wm::WorkspaceId::new(1).unwrap())
        );
    }

    assert!(fixture.server.state.apply_x11_metadata_delta(
        handle,
        crate::xwayland::xwm::X11MetadataDelta::Kind(DesktopWindowKind::OverrideRedirect)
    ));
    assert_eq!(
        fixture
            .server
            .state
            .astrea_toplevel_kind_if_eligible(window_id),
        None
    );

    assert!(fixture.server.state.apply_x11_metadata_delta(
        handle,
        crate::xwayland::xwm::X11MetadataDelta::WindowTypes(X11WindowTypes::default())
    ));
    assert!(fixture.server.state.apply_x11_metadata_delta(
        handle,
        crate::xwayland::xwm::X11MetadataDelta::Kind(DesktopWindowKind::Managed)
    ));
    assert_eq!(
        fixture
            .server
            .state
            .astrea_toplevel_kind_if_eligible(window_id),
        Some(crate::compositor::AstreaToplevelKind::X11Toplevel)
    );

    assert!(fixture.server.state.detach_x11_surface(fixture.surface_id));
    assert_eq!(
        fixture
            .server
            .state
            .astrea_toplevel_kind_if_eligible(window_id),
        Some(crate::compositor::AstreaToplevelKind::X11Toplevel)
    );
    assert!(
        fixture
            .server
            .state
            .regular_workspace_occupancy()
            .contains(&crate::wm::WorkspaceId::new(1).unwrap())
    );
}

fn fake_snapshot() -> X11WindowSnapshot {
    X11WindowSnapshot {
        handle: X11WindowHandle::new(
            XwaylandGeneration::new(NonZeroU64::new(1).expect("nonzero")),
            100,
        ),
        surface_id: 7,
        kind: DesktopWindowKind::Managed,
        window_types: X11WindowTypes::default(),
        decoration_hints: Default::default(),
        override_redirect: false,
        geometry: X11Geometry {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
        },
        metadata: WindowMetadata {
            app_id: Some("fake-x11-client".into()),
            title: Some("Fake X11 client".into()),
            pid: None,
        },
        constraints: WindowConstraints::default(),
        state: X11PublishedState::default(),
        transient_for: None,
        supports_delete: true,
        supports_take_focus: true,
        accepts_input: Some(true),
        window_role: None,
        startup_id: None,
        user_time: None,
        urgency: false,
        supports_sync_request: false,
        sync_counter: None,
    }
}

fn install_test_xwayland_identity(
    server: &mut super::OwnCompositorServer,
    generation: XwaylandGeneration,
) -> std::os::unix::net::UnixStream {
    let (server_stream, peer) = std::os::unix::net::UnixStream::pair().unwrap();
    server
        .insert_xwayland_client(server_stream, generation)
        .expect("install test XWayland identity");
    peer
}

#[test]
fn xwayland_map_lifecycle_keeps_rendering_after_x11_map() {
    assert_ne!(
        X11WindowLifecycle::MapCommanded,
        X11WindowLifecycle::Renderable
    );
    assert_ne!(
        X11WindowLifecycle::MappedAwaitingAssociation,
        X11WindowLifecycle::Renderable
    );
}

#[test]
fn xwayland_popup_map_refreshes_pointer_focus_without_pointer_motion() {
    let mut fixture = stationary_pointer_xwayland_fixture();
    let mut parent = fake_snapshot();
    parent.surface_id = fixture.parent_surface_id;
    parent.geometry.x = 40;
    parent.geometry.y = 40;
    parent.geometry.width = 2;
    parent.geometry.height = 2;
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(parent));

    let parent_placement = fixture.server.renderable_surfaces()[0].placement;
    let pointer_x = f64::from(parent_placement.local_x + 1);
    let pointer_y = f64::from(parent_placement.local_y + 1);
    fixture.server.send_pointer_motion(pointer_x, pointer_y);
    assert_eq!(
        fixture
            .server
            .state
            .pointer_surface
            .as_ref()
            .map(|surface| { crate::compositor::compositor_surface_id(surface) }),
        Some(fixture.parent_surface_id)
    );

    let mut popup = fake_snapshot();
    popup.handle = X11WindowHandle::new(
        XwaylandGeneration::new(NonZeroU64::new(1).expect("generation")),
        101,
    );
    popup.surface_id = fixture.popup_surface_id;
    popup.kind = DesktopWindowKind::OverrideRedirect;
    popup.override_redirect = true;
    popup.geometry = X11Geometry {
        x: parent_placement.local_x,
        y: parent_placement.local_y,
        width: 2,
        height: 2,
    };
    let popup_handle = popup.handle;
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(popup));

    assert_eq!(
        fixture
            .server
            .state
            .pointer_surface
            .as_ref()
            .map(|surface| { crate::compositor::compositor_surface_id(surface) }),
        Some(fixture.popup_surface_id)
    );

    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowWithdrawn(popup_handle));
    assert_eq!(
        fixture
            .server
            .state
            .pointer_surface
            .as_ref()
            .map(|surface| { crate::compositor::compositor_surface_id(surface) }),
        Some(fixture.parent_surface_id)
    );
}

#[test]
fn xwayland_scene_batch_requires_one_explicit_non_nested_commit() {
    let socket = super::unique_socket_name();
    let mut server =
        super::OwnCompositorServer::bind_cpu_composition(&socket).expect("bind compositor server");
    let token = server
        .begin_xwayland_scene_batch()
        .expect("begin XWayland scene batch");
    assert!(server.begin_xwayland_scene_batch().is_err());
    server
        .commit_xwayland_scene_batch(token)
        .expect("commit XWayland scene batch");
    assert!(server.commit_xwayland_scene_batch(token).is_err());
}

#[test]
fn xwayland_scene_batch_abort_has_no_side_effects_and_can_be_retried() {
    let socket = super::unique_socket_name();
    let mut server =
        super::OwnCompositorServer::bind_cpu_composition(&socket).expect("bind compositor server");
    let token = server
        .begin_xwayland_scene_batch()
        .expect("begin XWayland scene batch");
    let commands = server.apply_xwayland_window_event(XwmEvent::WindowReady(fake_snapshot()));
    assert!(
        !commands
            .iter()
            .any(|command| matches!(command, XwmCommand::SyncClientLists { .. }))
    );
    server
        .abort_xwayland_scene_batch(token)
        .expect("abort XWayland scene batch");
    assert!(!server.xwayland_scene_batch_dirty_for_test());
    let retry = server
        .begin_xwayland_scene_batch()
        .expect("retry XWayland scene batch");
    server
        .commit_xwayland_scene_batch(retry)
        .expect("commit retried XWayland scene batch");
}

#[test]
fn xwayland_scene_batch_suppresses_intermediate_popup_target_and_preserves_keyboard_focus() {
    let mut fixture = stationary_pointer_xwayland_fixture();
    let mut parent = fake_snapshot();
    parent.surface_id = fixture.parent_surface_id;
    parent.geometry = X11Geometry {
        x: 40,
        y: 40,
        width: 2,
        height: 2,
    };
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(parent));
    let parent_placement = fixture.server.renderable_surfaces()[0].placement;
    fixture.server.send_pointer_motion(
        f64::from(parent_placement.local_x + 1),
        f64::from(parent_placement.local_y + 1),
    );
    let focused_before = fixture.server.state.focused_window_id;
    let refreshes_before = fixture
        .server
        .xwayland_scene_metrics()
        .pointer_refreshes_committed;

    let token = fixture
        .server
        .begin_xwayland_scene_batch()
        .expect("begin popup scene batch");
    let mut popup = fake_snapshot();
    popup.handle = X11WindowHandle::new(
        XwaylandGeneration::new(NonZeroU64::new(1).expect("generation")),
        107,
    );
    popup.surface_id = fixture.popup_surface_id;
    popup.kind = DesktopWindowKind::OverrideRedirect;
    popup.override_redirect = true;
    popup.geometry = X11Geometry {
        x: parent_placement.local_x,
        y: parent_placement.local_y,
        width: 2,
        height: 2,
    };
    let popup_handle = popup.handle;
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(popup));
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowWithdrawn(popup_handle));
    fixture
        .server
        .commit_xwayland_scene_batch(token)
        .expect("commit popup scene batch");

    assert_eq!(
        fixture
            .server
            .state
            .pointer_surface
            .as_ref()
            .map(crate::compositor::compositor_surface_id),
        Some(fixture.parent_surface_id)
    );
    assert_eq!(fixture.server.state.focused_window_id, focused_before);
    assert_eq!(
        fixture
            .server
            .xwayland_scene_metrics()
            .pointer_refreshes_committed,
        refreshes_before + 1
    );
    assert!(
        fixture
            .server
            .xwayland_scene_metrics()
            .intermediate_pointer_targets_suppressed
            > 0
    );
}

#[test]
fn managed_window_receives_exactly_one_map_command_from_fake_x11_events() {
    let socket =
        std::env::temp_dir().join(format!("typhon-xwayland-map-test-{}", std::process::id()));
    let mut server = super::OwnCompositorServer::bind_cpu_composition(
        PathBuf::from(&socket).to_string_lossy().into_owned(),
    )
    .expect("bind fake compositor server");
    let snapshot = fake_snapshot();
    let first = server.apply_xwayland_window_event(XwmEvent::WindowMapRequested(snapshot.handle));
    assert_eq!(
        first
            .iter()
            .filter(|command| matches!(command, XwmCommand::Map(_)))
            .count(),
        1
    );
    let ready = server.apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));
    assert_eq!(
        ready
            .iter()
            .filter(|command| matches!(command, XwmCommand::Map(_)))
            .count(),
        0
    );
    drop(server);
    let _ = std::fs::remove_file(socket);
}

#[test]
fn override_redirect_never_receives_managed_map_command() {
    let socket =
        std::env::temp_dir().join(format!("typhon-xwayland-override-{}", std::process::id()));
    let mut server = super::OwnCompositorServer::bind_cpu_composition(
        PathBuf::from(&socket).to_string_lossy().into_owned(),
    )
    .expect("bind fake compositor server");
    let mut snapshot = fake_snapshot();
    snapshot.kind = DesktopWindowKind::OverrideRedirect;
    let commands = server.apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));
    assert!(
        !commands
            .iter()
            .any(|command| matches!(command, XwmCommand::Map(_)))
    );
    drop(server);
    let _ = std::fs::remove_file(socket);
}

#[test]
fn xwayland_first_buffer_before_window_is_retained() {
    let mut fixture = first_buffer_fixture();

    assert!(fixture.server.renderable_surfaces().is_empty());
    assert_eq!(
        fixture
            .server
            .current_surface_buffer_id(fixture.surface_id)
            .expect("first buffer retained")
            .get(),
        fixture.initial_buffer_id
    );
    assert_eq!(fixture.server.take_xwayland_buffer_ready_events().len(), 1);
}

#[test]
fn x11_stack_request_publishes_final_client_list_order() {
    let socket = super::unique_socket_name();
    let mut server = super::OwnCompositorServer::bind_cpu_composition(&socket)
        .expect("bind fake compositor server");
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let first = fake_snapshot();
    let mut second = fake_snapshot();
    second.handle = X11WindowHandle::new(generation, 101);
    second.surface_id = 8;
    let first_id = server.state.allocate_window_id().expect("first window id");
    let second_id = server.state.allocate_window_id().expect("second window id");
    server
        .state
        .insert_desktop_window(crate::compositor::DesktopWindow::new_x11(
            first_id,
            first.clone(),
        ))
        .expect("insert first X11 window");
    server
        .state
        .insert_desktop_window(crate::compositor::DesktopWindow::new_x11(
            second_id,
            second.clone(),
        ))
        .expect("insert second X11 window");

    let commands = server.apply_xwayland_window_event(XwmEvent::ConfigureRequested {
        window: first.handle,
        request: X11ConfigureRequest {
            requested: first.geometry,
            fields: X11ConfigureFlags::default(),
            client_event_sequence: None,
            border_width: 0,
            sibling: Some(second.handle),
            stack_mode: Some(crate::xwayland::xwm::X11StackMode::Above),
        },
    });

    assert!(commands.iter().any(|command| matches!(
        command,
        XwmCommand::RestackExact { order, stacking, .. }
            if order == &vec![second.handle, first.handle]
                && stacking == &vec![second.handle, first.handle]
    )));
}

#[test]
fn compositor_x11_raise_emits_restacks_and_client_list_sync() {
    let socket = super::unique_socket_name();
    let mut server = super::OwnCompositorServer::bind_cpu_composition(&socket)
        .expect("bind fake compositor server");
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let first = fake_snapshot();
    let mut second = fake_snapshot();
    second.handle = X11WindowHandle::new(generation, 102);
    second.surface_id = 9;
    let first_id = server.state.allocate_window_id().expect("first window id");
    let second_id = server.state.allocate_window_id().expect("second window id");
    server
        .state
        .insert_desktop_window(crate::compositor::DesktopWindow::new_x11(
            first_id,
            first.clone(),
        ))
        .expect("insert first X11 window");
    server
        .state
        .insert_desktop_window(crate::compositor::DesktopWindow::new_x11(
            second_id,
            second.clone(),
        ))
        .expect("insert second X11 window");
    let _ = server.state.take_backend_commands();

    assert!(server.state.raise_window_id(first_id));
    assert!(server
        .take_xwayland_backend_commands(0)
        .iter()
        .any(|command| matches!(command, XwmCommand::RestackExact { order, .. } if order.contains(&first.handle))));
}

#[test]
fn multiple_xwayland_commits_preserve_ordered_edges_without_deduplication() {
    let mut fixture = first_buffer_fixture();
    let _ = fixture.server.take_xwayland_buffer_level_events();
    let _ = fixture.server.take_xwayland_buffer_ready_events();

    let server = fixture.server;
    let (running, server_thread) = super::spawn_test_server(server);
    let qh = fixture.queue.handle();
    let second_buffer =
        fixture
            ._pool
            .create_buffer(0, 2, 2, 8, client_wl_shm::Format::Argb8888, &qh, ());
    let third_buffer =
        fixture
            ._pool
            .create_buffer(16, 2, 2, 8, client_wl_shm::Format::Argb8888, &qh, ());
    fixture.surface.attach(Some(&second_buffer), 0, 0);
    fixture.surface.damage_buffer(0, 0, 2, 2);
    fixture.surface.commit();
    fixture.surface.attach(Some(&third_buffer), 0, 0);
    fixture.surface.damage_buffer(0, 0, 2, 2);
    fixture.surface.commit();
    fixture
        .connection
        .flush()
        .expect("flush same-cycle XWayland commits");
    fixture
        .queue
        .roundtrip(&mut super::RegistryTestState::default())
        .expect("complete same-cycle XWayland commits");
    fixture.server = super::stop_test_server(running, server_thread);

    let commits = fixture.server.take_xwayland_buffer_ready_events();
    assert_eq!(commits.len(), 2);
    assert_eq!(commits[0].association_serial, commits[1].association_serial);
    assert!(commits[0].commit_sequence < commits[1].commit_sequence);
    assert_ne!(commits[0].buffer_id, commits[1].buffer_id);
}

#[test]
fn xwayland_buffer_committed_before_serial_becomes_ready() {
    let socket_name = super::unique_socket_name();
    let mut server = super::OwnCompositorServer::bind_cpu_composition(&socket_name)
        .expect("bind compositor server");
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).expect("nonzero generation"));
    let (server_stream, client_stream) = std::os::unix::net::UnixStream::pair().unwrap();
    server
        .insert_xwayland_client(server_stream, generation)
        .expect("insert private XWayland client");
    let (running, server_thread) = super::spawn_test_server(server);

    let connection = Connection::from_socket(client_stream).expect("create Wayland client");
    let (globals, mut queue) = registry_queue_init::<super::RegistryTestState>(&connection)
        .expect("read compositor globals");
    let qh = queue.handle();
    let shell: client_xwayland_shell_v1::XwaylandShellV1 =
        globals.bind(&qh, 1..=1, ()).expect("bind XWayland shell");
    let compositor: client_wl_compositor::WlCompositor =
        globals.bind(&qh, 1..=6, ()).expect("bind compositor");
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).expect("bind shm");
    let surface = compositor.create_surface(&qh, ());

    let file = super::create_test_shm_file(&[
        0xffff_0000,
        0xff00_ff00,
        0xff00_00ff,
        0xffff_ffff,
        0xff10_1010,
        0xff20_2020,
        0xff30_3030,
        0xff40_4040,
    ])
    .expect("create shm buffer");
    let pool = shm.create_pool(file.as_fd(), 32, &qh, ());
    let buffer = pool.create_buffer(0, 2, 2, 8, client_wl_shm::Format::Argb8888, &qh, ());
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, 2, 2);
    surface.commit();
    connection.flush().expect("flush unassigned buffer");
    queue
        .roundtrip(&mut super::RegistryTestState::default())
        .expect("complete unassigned buffer commit");

    let xwayland_surface = shell.get_xwayland_surface(&surface, &qh, ());
    xwayland_surface.set_serial(0x0123_4567, 0x89ab_cdef);
    surface.commit();
    connection.flush().expect("flush serial-only association");
    queue
        .roundtrip(&mut super::RegistryTestState::default())
        .expect("complete serial-only association");

    let mut server = super::stop_test_server(running, server_thread);
    let associations = server.take_xwayland_association_events();
    assert_eq!(associations.len(), 1);
    let surface_id = associations
        .iter()
        .find_map(|event| match event {
            XwaylandAssociationEvent::Committed { surface_id, .. } => Some(*surface_id),
            XwaylandAssociationEvent::Removed { .. } => None,
        })
        .expect("association has compositor surface id");
    let initial_buffer_id = server
        .current_surface_buffer_id(surface_id)
        .expect("pre-association buffer retained")
        .get();

    assert_eq!(server.take_xwayland_buffer_level_events().len(), 1);
    assert!(server.take_xwayland_buffer_ready_events().is_empty());
    assert!(server.renderable_surfaces().is_empty());

    let mut snapshot = fake_snapshot();
    snapshot.surface_id = surface_id;
    snapshot.geometry.x = 37;
    snapshot.geometry.y = 42;
    let commands = server.apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));
    assert!(
        commands
            .iter()
            .any(|command| matches!(command, XwmCommand::ConfigureFrame { .. }))
    );
    assert_eq!(server.renderable_surfaces().len(), 1);
    assert_eq!(
        server.renderable_surfaces()[0].buffer_id().get(),
        initial_buffer_id
    );
    assert_eq!(
        server.renderable_surfaces()[0].placement,
        SurfacePlacement::absolute_root_at(
            crate::compositor::render::FIRST_SURFACE_OFFSET.0,
            crate::compositor::render::FIRST_SURFACE_OFFSET.1,
        )
    );
}

#[test]
fn window_ready_publishes_retained_xwayland_buffer() {
    let mut fixture = first_buffer_fixture();
    assert!(fixture.server.renderable_surfaces().is_empty());
    assert_eq!(fixture.server.take_xwayland_buffer_ready_events().len(), 1);

    admit_first_buffer(&mut fixture, 37, 42);
    assert_eq!(fixture.server.renderable_surfaces().len(), 1);
    let surface = &fixture.server.renderable_surfaces()[0];
    assert_eq!(surface.surface_id, fixture.surface_id);
    assert_eq!(surface.buffer_id().get(), fixture.initial_buffer_id);
    assert_eq!(
        surface.placement,
        SurfacePlacement::absolute_root_at(
            crate::compositor::render::FIRST_SURFACE_OFFSET.0,
            crate::compositor::render::FIRST_SURFACE_OFFSET.1,
        )
    );
    assert_eq!(
        fixture.server.render_generation_cause(),
        RenderGenerationCause::SurfaceCommit
    );
    assert_eq!(fixture.server.take_xwayland_buffer_ready_events().len(), 0);
}

#[test]
fn destroying_xwayland_surface_preserves_x11_window_identity() {
    let mut fixture = first_buffer_fixture();
    admit_first_buffer(&mut fixture, 37, 42);

    let handle = fake_snapshot().handle;
    let window_id = fixture
        .server
        .state
        .window_id_for_x11_handle(handle)
        .expect("admitted X11 window");

    fixture
        .server
        .state
        .scrub_surface_lifecycle(fixture.surface_id);

    assert_eq!(
        fixture.server.state.window_id_for_x11_handle(handle),
        Some(window_id),
        "destroying a map-local Xwayland surface must not withdraw the X11 window"
    );
}

#[test]
fn activating_associationless_iconic_x11_window_requests_remap_and_cancels_on_removal() {
    let mut fixture = first_buffer_fixture();
    admit_first_buffer(&mut fixture, 37, 42);

    let handle = fake_snapshot().handle;
    let window_id = fixture
        .server
        .state
        .window_id_for_x11_handle(handle)
        .expect("admitted X11 window");
    assert!(fixture.server.state.minimize_desktop_window(window_id));
    let _ = fixture.server.state.take_backend_commands();

    fixture
        .server
        .state
        .unregister_surface_resource(fixture.surface_id);
    assert_eq!(
        fixture
            .server
            .state
            .window(window_id)
            .and_then(|window| window.x11_surface_id),
        None
    );
    assert!(
        fixture
            .server
            .state
            .window(window_id)
            .is_some_and(|window| window.state.is_minimized())
    );

    assert_eq!(
        fixture
            .server
            .state
            .activate_desktop_window_action(window_id),
        crate::compositor::state::WindowActionOutcome::Changed
    );
    assert!(
        fixture
            .server
            .state
            .take_backend_commands()
            .into_iter()
            .any(|command| matches!(
                command,
                crate::compositor::window_backend::WindowBackendCommand::SetMapped {
                    window,
                    mapped: true,
                } if window == window_id
            ))
    );
    assert!(fixture.server.state.pending_x11_activation.is_some());

    fixture
        .server
        .state
        .remove_desktop_window(window_id)
        .expect("withdrawn X11 window");
    assert!(fixture.server.state.pending_x11_activation.is_none());
}

#[test]
fn xwayland_minimize_publishes_hidden_before_unmapping() {
    let mut fixture = stationary_pointer_xwayland_fixture();
    let mut snapshot = fake_snapshot();
    snapshot.surface_id = fixture.parent_surface_id;
    snapshot.state.maximized = true;
    let handle = snapshot.handle;
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));
    let window_id = fixture
        .server
        .state
        .window_id_for_x11_handle(handle)
        .unwrap();
    let _ = fixture.server.take_xwayland_backend_commands(0);
    fixture
        .server
        .set_lifecycle_animation_renderer_available(false);

    assert!(fixture.server.state.minimize_desktop_window(window_id));
    let commands = fixture.server.take_xwayland_backend_commands(1);
    let hidden_state = commands
        .iter()
        .position(|command| {
            matches!(
                command, XwmCommand::SetState { window, state }
                    if *window == handle && state.hidden && state.maximized && !state.activated
            )
        })
        .expect("minimize must publish hidden, maximized, inactive state");
    let unmap = commands
        .iter()
        .position(|command| matches!(command, XwmCommand::Unmap(window) if *window == handle))
        .expect("minimize must unmap the X11 window");

    assert!(hidden_state < unmap, "hidden state must precede Unmap");
    assert_eq!(
        commands
            .iter()
            .filter(|command| matches!(command, XwmCommand::Unmap(window) if *window == handle))
            .count(),
        1,
        "minimize must issue one effective Unmap"
    );
}

#[test]
fn deferred_xwayland_restore_clears_hidden_before_mapping() {
    let mut fixture = stationary_pointer_xwayland_fixture();
    let mut snapshot = fake_snapshot();
    snapshot.surface_id = fixture.parent_surface_id;
    snapshot.state.maximized = true;
    let handle = snapshot.handle;
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));
    let window_id = fixture
        .server
        .state
        .window_id_for_x11_handle(handle)
        .unwrap();
    fixture
        .server
        .set_lifecycle_animation_renderer_available(false);
    assert!(fixture.server.state.minimize_desktop_window(window_id));
    let _ = fixture.server.take_xwayland_backend_commands(0);

    assert!(
        fixture
            .server
            .state
            .restore_minimized_desktop_window(window_id)
    );
    assert!(
        fixture
            .server
            .state
            .window(window_id)
            .unwrap()
            .state
            .is_minimized()
    );
    assert!(
        fixture
            .server
            .state
            .pending_xwayland_restores
            .contains_key(&window_id)
    );
    let commands = fixture.server.take_xwayland_backend_commands(1);
    let visible_state = commands
        .iter()
        .position(|command| {
            matches!(
                command, XwmCommand::SetState { window, state }
                    if *window == handle && !state.hidden && state.maximized && !state.activated
            )
        })
        .expect("deferred restore must tell the client it is visible before waiting for content");
    let map = commands
        .iter()
        .position(|command| {
            matches!(
                command, XwmCommand::Map(window) if *window == handle
            )
        })
        .expect("restore must remap the X11 window");
    assert!(visible_state < map, "visible state must precede Map");

    fixture.server.state.queue_backend_state(window_id);
    assert!(
        fixture
            .server
            .state
            .restore_minimized_desktop_window(window_id)
    );
    let repeated = fixture.server.take_xwayland_backend_commands(2);
    assert!(
        repeated.iter().any(|command| matches!(
            command, XwmCommand::SetState { window, state } if *window == handle && !state.hidden
        )),
        "state refresh must not re-hide a client whose restore is pending"
    );
    assert!(
        repeated.iter().all(|command| !matches!(
            command, XwmCommand::Map(window) if *window == handle
        )),
        "repeated restore must not start another map epoch"
    );
}

#[test]
fn dock_activation_waits_for_xwayland_content_with_a_live_surface() {
    let mut fixture = stationary_pointer_xwayland_fixture();
    let (window_id, handle, source) =
        prepare_pending_xwayland_restore(&mut fixture, fake_snapshot().geometry);
    let _ = fixture.server.take_xwayland_backend_commands(0);
    assert!(
        fixture
            .server
            .state
            .surface_resource_by_id(fixture.popup_surface_id)
            .is_some()
    );

    for attempt in 0..3 {
        assert_eq!(
            fixture
                .server
                .state
                .activate_desktop_window_action(window_id),
            crate::compositor::state::WindowActionOutcome::Changed,
            "dock activation must retain intent while the live surface lacks matching content"
        );
        assert!(fixture.server.state.pending_x11_activation.is_some());
        assert_eq!(fixture.server.state.focused_window_id, None);
        assert!(
            fixture
                .server
                .state
                .window(window_id)
                .unwrap()
                .state
                .is_minimized()
        );
        let commands = fixture.server.take_xwayland_backend_commands(attempt + 1);
        assert_eq!(
            commands
                .iter()
                .filter(|command| matches!(
                    command, XwmCommand::Map(window) if *window == handle
                ))
                .count(),
            0,
            "repeated activations must not start another map epoch"
        );
        assert!(
            commands.iter().all(|command| !matches!(
                command, XwmCommand::Focus { window: Some(window), .. } if *window == handle
            )),
            "focus must wait for valid content"
        );
    }

    assert!(fixture.server.state.pending_x11_activation.is_some());
    assert!(
        fixture
            .server
            .state
            .pending_xwayland_restores
            .contains_key(&window_id)
    );
    commit_replacement_xwayland_content(&mut fixture, &source, 640, 480, 0, 0);
    assert!(
        fixture
            .server
            .state
            .window(window_id)
            .unwrap()
            .state
            .is_minimized()
    );
    assert_eq!(fixture.server.state.focused_window_id, None);
    commit_replacement_xwayland_content(&mut fixture, &source, 800, 600, 0, 0);
    assert!(fixture.server.state.pending_x11_activation.is_none());
    assert!(
        !fixture
            .server
            .state
            .pending_xwayland_restores
            .contains_key(&window_id)
    );
    assert!(
        !fixture
            .server
            .state
            .window(window_id)
            .unwrap()
            .state
            .is_minimized()
    );
    assert_eq!(
        fixture.server.state.window_id_for_x11_handle(handle),
        Some(window_id)
    );
    assert_eq!(fixture.server.state.focused_window_id, Some(window_id));
    let commands = fixture.server.take_xwayland_backend_commands(5);
    assert_eq!(
        commands
            .iter()
            .filter(|command| matches!(
                command, XwmCommand::Focus { window: Some(window), .. } if *window == handle
            ))
            .count(),
        1,
        "completion must focus the restored window once"
    );
    assert_eq!(
        fixture
            .server
            .state
            .activate_desktop_window_action(window_id),
        crate::compositor::state::WindowActionOutcome::NoChange
    );
    assert!(fixture.server.take_xwayland_backend_commands(6).is_empty());
}

#[test]
fn pending_x11_activation_completes_on_the_same_window_replacement_surface() {
    let mut fixture = stationary_pointer_xwayland_fixture();
    let mut snapshot = fake_snapshot();
    snapshot.surface_id = fixture.parent_surface_id;
    let handle = snapshot.handle;
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));
    let window_id = fixture
        .server
        .state
        .window_id_for_x11_handle(handle)
        .expect("admitted X11 window");
    assert!(fixture.server.state.minimize_desktop_window(window_id));
    let _ = fixture.server.state.take_backend_commands();
    let replacement_source_content = fixture
        .server
        .state
        .current_surface_buffers
        .get(&fixture.parent_surface_id)
        .cloned()
        .expect("admitted root content for replacement commit");
    let replacement_content =
        replacement_xwayland_content(&replacement_source_content, 800, 600, 0, 0);
    // Seed the replacement's already-committed logical content before its
    // association event so attachment can adopt it without another commit.
    fixture
        .server
        .state
        .current_surface_buffers
        .insert(fixture.popup_surface_id, replacement_content);
    fixture
        .server
        .state
        .unregister_surface_resource(fixture.parent_surface_id);
    assert_eq!(
        fixture
            .server
            .state
            .activate_desktop_window_action(window_id),
        crate::compositor::state::WindowActionOutcome::Changed
    );
    assert!(fixture.server.state.pending_x11_activation.is_some());
    assert!(
        fixture
            .server
            .state
            .pending_xwayland_restores
            .contains_key(&window_id)
    );
    let _ = fixture.server.state.take_backend_commands();
    let _ = fixture.server.take_xwayland_backend_commands(0);

    fixture
        .server
        .apply_xwayland_association_event(XwmAssociationEvent::Associated {
            generation: handle.generation(),
            window: handle,
            surface_id: fixture.popup_surface_id,
        });

    assert_eq!(
        fixture.server.state.window_id_for_x11_handle(handle),
        Some(window_id)
    );
    assert_eq!(
        fixture
            .server
            .state
            .window(window_id)
            .and_then(|window| window.x11_surface_id),
        Some(fixture.popup_surface_id)
    );
    assert_eq!(fixture.server.state.focused_window_id, Some(window_id));
    assert_eq!(
        fixture
            .server
            .state
            .focused_surface
            .as_ref()
            .map(crate::compositor::compositor_surface_id),
        Some(fixture.popup_surface_id)
    );
    assert!(fixture.server.state.pending_x11_activation.is_none());
    assert!(
        fixture
            .server
            .state
            .pending_xwayland_restores
            .get(&window_id)
            .is_none(),
        "compatible committed replacement content restores immediately after association"
    );
    assert!(
        fixture
            .server
            .state
            .window(window_id)
            .is_some_and(|window| !window.state.is_minimized())
    );
    let commands = fixture.server.take_xwayland_backend_commands(1);
    assert_eq!(
        commands
            .iter()
            .filter(|command| matches!(
                command,
                XwmCommand::Focus { window: Some(window), .. } if *window == handle
            ))
            .count(),
        1,
        "association must complete activation once without another content commit"
    );
}

#[test]
fn xwayland_association_replacement_keeps_window_id_and_updates_root_surface() {
    let mut fixture = stationary_pointer_xwayland_fixture();
    let mut snapshot = fake_snapshot();
    snapshot.surface_id = fixture.parent_surface_id;
    snapshot.geometry.x = 37;
    snapshot.geometry.y = 42;
    let handle = snapshot.handle;
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));
    let window_id = fixture
        .server
        .state
        .window_id_for_x11_handle(handle)
        .expect("admitted X11 window");

    fixture
        .server
        .apply_xwayland_association_event(XwmAssociationEvent::Removed {
            generation: handle.generation(),
            window: handle,
            surface_id: fixture.parent_surface_id,
        });
    assert_eq!(
        fixture.server.state.window_id_for_x11_handle(handle),
        Some(window_id)
    );
    assert_eq!(
        fixture
            .server
            .state
            .astrea_toplevel_kind_if_eligible(window_id),
        Some(crate::compositor::AstreaToplevelKind::X11Toplevel)
    );

    fixture
        .server
        .apply_xwayland_association_event(XwmAssociationEvent::Associated {
            generation: handle.generation(),
            window: handle,
            surface_id: fixture.popup_surface_id,
        });

    assert_eq!(
        fixture.server.state.window_id_for_x11_handle(handle),
        Some(window_id)
    );
    assert_eq!(
        fixture
            .server
            .state
            .window_id_for_surface(fixture.popup_surface_id),
        Some(window_id)
    );
    assert_eq!(
        fixture
            .server
            .state
            .window_id_for_surface(fixture.parent_surface_id),
        None,
        "the old root surface must no longer own the desktop window"
    );
}

#[test]
fn xwayland_attachment_replacement_preserves_frame_and_keyboard_focus() {
    let mut fixture = stationary_pointer_xwayland_fixture();
    let mut snapshot = fake_snapshot();
    snapshot.surface_id = fixture.parent_surface_id;
    snapshot.geometry.x = 37;
    snapshot.geometry.y = 42;
    let handle = snapshot.handle;
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));
    let window_id = fixture
        .server
        .state
        .window_id_for_x11_handle(handle)
        .expect("admitted X11 window");
    let frame_placement = fixture
        .server
        .state
        .window(window_id)
        .and_then(|window| window.x11_geometry)
        .expect("persistent X11 frame geometry")
        .frame
        .placement;
    let scene_node_id = fixture
        .server
        .state
        .scene_node_id_for_window_group(window_id)
        .expect("admitted window group node");
    let open_effect = assert_window_open_ownership(
        &fixture.server.state,
        fixture.parent_surface_id,
        scene_node_id,
    );
    let open_geometry_transaction = fixture
        .server
        .state
        .presentation_animator
        .track_transaction(scene_node_id)
        .expect("new X11 window starts Open geometry");
    let open_opacity_transaction = fixture
        .server
        .state
        .presentation_animator
        .opacity_track_transaction(scene_node_id);
    assert!(
        fixture
            .server
            .state
            .window_open_presentation_ownership
            .contains_key(&fixture.parent_surface_id),
        "initial WindowOpen ownership is keyed by the attached root"
    );
    assert_eq!(
        open_opacity_transaction,
        (open_effect == crate::animation_control::AnimationEffect::WindowGlide)
            .then_some(open_geometry_transaction),
        "initial opacity ownership follows the effective WindowOpen effect"
    );
    assert_eq!(
        fixture
            .server
            .state
            .focused_surface
            .as_ref()
            .map(crate::compositor::compositor_surface_id),
        Some(fixture.parent_surface_id)
    );
    fixture
        .server
        .apply_xwayland_association_event(XwmAssociationEvent::Associated {
            generation: handle.generation(),
            window: handle,
            surface_id: fixture.popup_surface_id,
        });

    assert_eq!(
        fixture.server.state.window_id_for_x11_handle(handle),
        Some(window_id)
    );
    assert_window_open_ownership(
        &fixture.server.state,
        fixture.popup_surface_id,
        scene_node_id,
    );
    assert!(
        fixture
            .server
            .state
            .window_open_presentation_ownership
            .contains_key(&fixture.popup_surface_id),
        "WindowOpen ownership must follow the replacement root"
    );
    assert!(
        !fixture
            .server
            .state
            .window_open_presentation_ownership
            .contains_key(&fixture.parent_surface_id),
        "retired root must not retain stale WindowOpen ownership"
    );
    assert_eq!(
        fixture
            .server
            .state
            .surface_placement(fixture.popup_surface_id),
        frame_placement,
        "replacement must inherit the persistent frame placement"
    );
    assert_eq!(
        fixture
            .server
            .state
            .focused_surface
            .as_ref()
            .map(crate::compositor::compositor_surface_id),
        Some(fixture.popup_surface_id),
        "keyboard focus must transfer to the replacement surface"
    );
    assert_eq!(fixture.server.state.focused_window_id, Some(window_id));
    assert_eq!(
        fixture
            .server
            .state
            .presentation_animator
            .track_transaction(scene_node_id),
        Some(open_geometry_transaction),
        "backing replacement must preserve the original Open geometry transaction"
    );
    assert_eq!(
        fixture
            .server
            .state
            .presentation_animator
            .opacity_track_transaction(scene_node_id),
        open_opacity_transaction,
        "backing replacement must preserve the effect-specific Open opacity transaction"
    );
    fixture
        .server
        .apply_xwayland_association_event(XwmAssociationEvent::Removed {
            generation: handle.generation(),
            window: handle,
            surface_id: fixture.parent_surface_id,
        });
    assert_eq!(
        fixture.server.state.window_id_for_x11_handle(handle),
        Some(window_id)
    );
    assert_eq!(
        fixture
            .server
            .state
            .focused_surface
            .as_ref()
            .map(crate::compositor::compositor_surface_id),
        Some(fixture.popup_surface_id),
        "late removal of the old attachment must not clear replacement focus"
    );
}

#[test]
fn replaced_xwayland_surface_commits_are_retired_before_resize_events() {
    let mut fixture = stationary_pointer_xwayland_fixture();
    let mut snapshot = fake_snapshot();
    snapshot.surface_id = fixture.parent_surface_id;
    let handle = snapshot.handle;
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));
    let old_pending = fixture
        .server
        .state
        .current_surface_buffers
        .get(&fixture.parent_surface_id)
        .cloned()
        .expect("old attachment buffer");
    let _ = fixture.server.take_xwayland_buffer_ready_events();

    fixture
        .server
        .apply_xwayland_association_event(XwmAssociationEvent::Associated {
            generation: handle.generation(),
            window: handle,
            surface_id: fixture.popup_surface_id,
        });
    fixture.server.state.commit_xwayland_surface_buffer(
        fixture.parent_surface_id,
        old_pending,
        Vec::new(),
        SurfacePublicationSource::Immediate,
    );

    assert!(
        fixture
            .server
            .take_xwayland_buffer_ready_events()
            .is_empty()
    );
    assert!(
        !fixture
            .server
            .state
            .current_surface_buffers
            .contains_key(&fixture.parent_surface_id)
    );
}

#[test]
fn invalid_xwayland_attachment_does_not_withdraw_the_current_surface() {
    let mut fixture = first_buffer_fixture();
    admit_first_buffer(&mut fixture, 37, 42);
    let handle = fake_snapshot().handle;
    let window_id = fixture
        .server
        .state
        .window_id_for_x11_handle(handle)
        .expect("admitted X11 window");

    fixture
        .server
        .apply_xwayland_association_event(XwmAssociationEvent::Associated {
            generation: handle.generation(),
            window: handle,
            surface_id: 9999,
        });

    assert_eq!(
        fixture.server.state.window_id_for_x11_handle(handle),
        Some(window_id)
    );
    assert_eq!(
        fixture
            .server
            .state
            .window(window_id)
            .map(|window| window.root_surface_id),
        Some(fixture.surface_id),
        "invalid replacement must leave the existing attachment active"
    );
    assert!(
        fixture
            .server
            .renderable_surfaces()
            .iter()
            .any(|surface| surface.surface_id == fixture.surface_id)
    );
}

#[test]
fn xwayland_minimize_restore_waits_for_replacement_content_and_keeps_window_identity() {
    let mut fixture = stationary_pointer_xwayland_fixture();
    let mut snapshot = fake_snapshot();
    snapshot.surface_id = fixture.parent_surface_id;
    snapshot.geometry.x = 37;
    snapshot.geometry.y = 42;
    let handle = snapshot.handle;
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));
    let window_id = fixture
        .server
        .state
        .window_id_for_x11_handle(handle)
        .expect("admitted X11 window");
    let replacement_source_content = fixture
        .server
        .state
        .current_surface_buffers
        .get(&fixture.parent_surface_id)
        .cloned()
        .expect("initial root buffer");
    let replacement_content =
        replacement_xwayland_content(&replacement_source_content, 800, 600, 0, 0);
    let frame_placement = fixture
        .server
        .state
        .window(window_id)
        .and_then(|window| window.x11_geometry)
        .expect("persistent X11 frame geometry")
        .frame
        .placement;
    fixture
        .server
        .set_lifecycle_animation_renderer_available(false);
    assert!(fixture.server.state.minimize_desktop_window(window_id));
    assert!(fixture.server.renderable_surfaces().is_empty());

    fixture
        .server
        .state
        .remove_current_surface_buffer(fixture.popup_surface_id);

    fixture
        .server
        .apply_xwayland_association_event(XwmAssociationEvent::Associated {
            generation: handle.generation(),
            window: handle,
            surface_id: fixture.popup_surface_id,
        });
    assert_eq!(
        fixture.server.state.window_id_for_x11_handle(handle),
        Some(window_id)
    );
    assert_eq!(
        fixture
            .server
            .state
            .window(window_id)
            .map(|window| window.root_surface_id),
        Some(fixture.popup_surface_id)
    );
    assert!(
        fixture.server.renderable_surfaces().is_empty(),
        "replacement commits must remain hidden while minimized"
    );

    fixture
        .server
        .state
        .window_mut(window_id)
        .unwrap()
        .state
        .set_minimized_lifecycle_target(Some(
            crate::window_lifecycle_animation::ResolvedLifecycleTarget {
                rect: crate::compositor::PresentationRect::new(12.0, 18.0, 96.0, 28.0)
                    .expect("valid remembered minimize target"),
                provenance:
                    crate::window_lifecycle_animation::LifecycleTargetProvenance::DockPublished,
            },
        ));
    assert!(
        fixture
            .server
            .state
            .restore_minimized_desktop_window(window_id)
    );
    assert!(
        fixture
            .server
            .state
            .window(window_id)
            .is_some_and(|window| window.state.is_minimized()),
        "a restore without replacement source content remains pending"
    );
    assert!(
        fixture
            .server
            .state
            .pending_xwayland_restores
            .contains_key(&window_id)
    );
    assert!(
        fixture.server.state.pending_xwayland_restores[&window_id]
            .minimized_target
            .is_some()
    );
    assert!(fixture.server.renderable_surfaces().is_empty());
    let map_commands = fixture.server.state.take_backend_commands();
    assert_eq!(
        map_commands
            .iter()
            .filter(|command| matches!(
                command,
                crate::compositor::window_backend::WindowBackendCommand::SetMapped {
                    window,
                    mapped: true,
                } if *window == window_id
            ))
            .count(),
        1,
        "repeated restore remains idempotent while waiting for the matching surface"
    );
    assert!(
        fixture
            .server
            .state
            .restore_minimized_desktop_window(window_id)
    );
    assert!(fixture.server.state.take_backend_commands().is_empty());

    fixture
        .server
        .set_lifecycle_animation_renderer_available(true);
    assert!(fixture.server.state.commit_xwayland_surface_buffer(
        fixture.popup_surface_id,
        replacement_content,
        Vec::new(),
        SurfacePublicationSource::Immediate,
    ));
    assert!(
        fixture
            .server
            .state
            .pending_xwayland_restores
            .get(&window_id)
            .is_none()
    );
    assert!(
        !fixture
            .server
            .state
            .window(window_id)
            .is_some_and(|window| window.state.is_minimized())
    );
    assert!(fixture.server.state.window_id_for_x11_handle(handle) == Some(window_id));
    assert_eq!(
        fixture.server.state.window_id_for_x11_handle(handle),
        Some(window_id)
    );
    assert_eq!(
        fixture
            .server
            .state
            .surface_placement(fixture.popup_surface_id),
        frame_placement
    );
    assert_eq!(
        fixture
            .server
            .renderable_surfaces()
            .iter()
            .map(|surface| surface.surface_id)
            .collect::<Vec<_>>(),
        vec![fixture.popup_surface_id]
    );
    assert_eq!(
        fixture
            .server
            .state
            .window_id_for_surface(fixture.parent_surface_id),
        None,
        "the old map-local surface must not retain root ownership"
    );
}

#[test]
fn xwayland_restore_waits_for_authoritative_logical_geometry() {
    let mut fixture = stationary_pointer_xwayland_fixture();
    let geometry = X11Geometry {
        x: 37,
        y: 42,
        width: 800,
        height: 600,
    };
    let (window_id, _, replacement_source_content) =
        prepare_pending_xwayland_restore(&mut fixture, geometry);
    fixture
        .server
        .set_lifecycle_animation_renderer_available(true);

    commit_replacement_xwayland_content(
        &mut fixture,
        &replacement_source_content,
        1920,
        1080,
        0,
        0,
    );

    assert!(
        fixture
            .server
            .state
            .window(window_id)
            .is_some_and(|window| window.state.is_minimized())
    );
    assert!(
        fixture
            .server
            .state
            .pending_xwayland_restores
            .contains_key(&window_id)
    );
    assert!(fixture.server.renderable_surfaces().is_empty());
    let oversized = fixture
        .server
        .state
        .window(window_id)
        .and_then(|window| {
            window
                .state
                .minimized_root_surface(fixture.popup_surface_id)
        })
        .expect("oversized replacement remains minimized");
    assert_eq!((oversized.width, oversized.height), (1920, 1080));
    assert!(oversized.render_target_size.is_none());

    commit_replacement_xwayland_content(&mut fixture, &replacement_source_content, 800, 600, 0, 0);

    assert!(
        fixture
            .server
            .state
            .window(window_id)
            .is_some_and(|window| !window.state.is_minimized())
    );
    assert!(
        !fixture
            .server
            .state
            .pending_xwayland_restores
            .contains_key(&window_id)
    );
    assert_xwayland_restore_lifecycle_rect(
        &fixture,
        window_id,
        crate::compositor::PresentationRect::new(37.0, 42.0, 800.0, 600.0)
            .expect("expected authoritative X11 client rectangle"),
    );
}

#[test]
fn xwayland_restore_accepts_cascaded_frame_with_materialized_position() {
    let mut fixture = stationary_pointer_xwayland_fixture();
    let geometry = X11Geometry {
        x: 137,
        y: 91,
        width: 800,
        height: 600,
    };
    let (window_id, _, replacement_source_content) =
        prepare_pending_xwayland_restore(&mut fixture, geometry);
    let cascaded_placement = SurfacePlacement::root_at(17, -11);
    {
        let window = fixture
            .server
            .state
            .window_mut(window_id)
            .expect("managed X11 window");
        let frame = window.x11_geometry.expect("persistent X11 geometry").frame;
        window.x11_geometry.as_mut().unwrap().frame =
            crate::compositor::WindowGeometry::new(cascaded_placement, frame.width, frame.height);
    }
    fixture
        .server
        .state
        .set_surface_placement(fixture.popup_surface_id, cascaded_placement);
    fixture
        .server
        .set_lifecycle_animation_renderer_available(true);

    commit_replacement_xwayland_content(&mut fixture, &replacement_source_content, 800, 600, 0, 0);

    assert!(
        fixture
            .server
            .state
            .window(window_id)
            .is_some_and(|window| !window.state.is_minimized()),
        "a valid CascadedWindow representation must not block deferred restore"
    );
    assert!(
        !fixture
            .server
            .state
            .pending_xwayland_restores
            .contains_key(&window_id)
    );
    let expected = crate::compositor::PresentationRect::new(137.0, 91.0, 800.0, 600.0)
        .expect("materialized authoritative client rectangle");
    assert_xwayland_restore_lifecycle_rect(&fixture, window_id, expected);
    let restored_root = fixture
        .server
        .renderable_surfaces()
        .iter()
        .find(|surface| surface.surface_id == fixture.popup_surface_id)
        .expect("replacement root is visible after readiness");
    assert_eq!(
        restored_root.render_placement,
        Some(SurfacePlacement::absolute_root_at(137, 91)),
        "the ordinary scene must finish at the same materialized rectangle"
    );
}

#[test]
fn xwayland_restore_tracks_authoritative_geometry_changes_while_pending() {
    let mut fixture = stationary_pointer_xwayland_fixture();
    let initial_geometry = X11Geometry {
        x: 137,
        y: 91,
        width: 800,
        height: 600,
    };
    let (window_id, handle, replacement_source_content) =
        prepare_pending_xwayland_restore(&mut fixture, initial_geometry);
    let current_geometry = X11Geometry {
        x: 177,
        y: 122,
        width: 1024,
        height: 768,
    };
    assert!(
        fixture
            .server
            .state
            .set_x11_geometry(handle, current_geometry)
    );
    fixture
        .server
        .set_lifecycle_animation_renderer_available(true);

    commit_replacement_xwayland_content(&mut fixture, &replacement_source_content, 800, 600, 0, 0);

    assert!(
        fixture
            .server
            .state
            .window(window_id)
            .is_some_and(|window| window.state.is_minimized())
    );
    assert!(
        fixture
            .server
            .state
            .pending_xwayland_restores
            .contains_key(&window_id)
    );
    assert!(fixture.server.renderable_surfaces().is_empty());

    commit_replacement_xwayland_content(&mut fixture, &replacement_source_content, 1024, 768, 0, 0);

    assert!(
        fixture
            .server
            .state
            .window(window_id)
            .is_some_and(|window| !window.state.is_minimized())
    );
    assert!(
        !fixture
            .server
            .state
            .pending_xwayland_restores
            .contains_key(&window_id)
    );
    assert_xwayland_restore_lifecycle_rect(
        &fixture,
        window_id,
        crate::compositor::PresentationRect::new(177.0, 122.0, 1024.0, 768.0)
            .expect("latest authoritative X11 client rectangle"),
    );
}

#[test]
fn xwayland_restore_materializes_replacement_root_offset_at_authoritative_position() {
    let mut fixture = stationary_pointer_xwayland_fixture();
    let geometry = X11Geometry {
        x: 137,
        y: 91,
        width: 800,
        height: 600,
    };
    let (window_id, _, replacement_source_content) =
        prepare_pending_xwayland_restore(&mut fixture, geometry);
    fixture
        .server
        .set_lifecycle_animation_renderer_available(true);

    commit_replacement_xwayland_content(
        &mut fixture,
        &replacement_source_content,
        800,
        600,
        17,
        -11,
    );

    assert!(
        fixture
            .server
            .state
            .window(window_id)
            .is_some_and(|window| !window.state.is_minimized()),
        "a root content offset can be normalized without stretching the committed content"
    );
    assert!(
        !fixture
            .server
            .state
            .pending_xwayland_restores
            .contains_key(&window_id)
    );
    assert_xwayland_restore_lifecycle_rect(
        &fixture,
        window_id,
        crate::compositor::PresentationRect::new(137.0, 91.0, 800.0, 600.0)
            .expect("authoritative X11 client rectangle"),
    );
    let root = fixture
        .server
        .renderable_surfaces()
        .iter()
        .find(|surface| surface.surface_id == fixture.popup_surface_id)
        .expect("restored XWayland root");
    assert_eq!(
        root.render_placement,
        Some(SurfacePlacement::absolute_root_at(120, 102))
    );
    assert!(root.render_target_size.is_none());
}

#[test]
fn active_xwayland_minimize_reverses_without_entering_deferred_restore() {
    let mut fixture = stationary_pointer_xwayland_fixture();
    let mut snapshot = fake_snapshot();
    snapshot.surface_id = fixture.parent_surface_id;
    let handle = snapshot.handle;
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));
    let window_id = fixture
        .server
        .state
        .window_id_for_x11_handle(handle)
        .expect("admitted X11 window");
    fixture
        .server
        .state
        .window_mut(window_id)
        .expect("X11 window")
        .state
        .set_minimized_lifecycle_target(Some(
            crate::window_lifecycle_animation::ResolvedLifecycleTarget {
                rect: crate::compositor::PresentationRect::new(12.0, 18.0, 96.0, 28.0)
                    .expect("valid remembered minimize target"),
                provenance:
                    crate::window_lifecycle_animation::LifecycleTargetProvenance::DockPublished,
            },
        ));
    fixture
        .server
        .set_lifecycle_animation_renderer_available(true);

    assert!(fixture.server.state.minimize_desktop_window(window_id));
    let scene_node_id = fixture
        .server
        .state
        .scene_node_id_for_window_group(window_id)
        .expect("window lifecycle SceneNode");
    let identity = fixture
        .server
        .state
        .presentation_animator
        .active_retained_visual(
            scene_node_id,
            crate::presentation_animation::PresentationRetainedVisualKind::WindowLifecycle,
        )
        .expect("minimize starts an active retained lifecycle");
    let payload_id = fixture
        .server
        .state
        .retained_lifecycle_payloads
        .get_exact(identity)
        .expect("active lifecycle retains its payload")
        .clone();

    assert!(
        fixture
            .server
            .state
            .restore_minimized_desktop_window(window_id)
    );

    assert!(
        !fixture
            .server
            .state
            .pending_xwayland_restores
            .contains_key(&window_id)
    );
    let reversed_identity = fixture
        .server
        .state
        .presentation_animator
        .active_retained_visual(
            scene_node_id,
            crate::presentation_animation::PresentationRetainedVisualKind::WindowLifecycle,
        )
        .expect("restore keeps an active retained lifecycle");
    let reversed_payload = fixture
        .server
        .state
        .retained_lifecycle_payloads
        .get_exact(reversed_identity)
        .expect("reversal transfers the exact retained payload");
    assert_ne!(reversed_identity, identity);
    assert_eq!(reversed_payload.payload_id, payload_id.payload_id);
    assert!(std::sync::Arc::ptr_eq(reversed_payload, &payload_id));
    assert_eq!(reversed_payload.visual_group, payload_id.visual_group);
    assert_eq!(
        fixture
            .server
            .state
            .window_lifecycle_animator
            .sample(
                reversed_identity,
                crate::presentation_animation::AnimationTime::monotonic_now()
                    .expect("monotonic lifecycle time"),
            )
            .map(|sample| sample.direction),
        Some(crate::window_lifecycle_animation::LifecycleDirection::Restore)
    );
}

#[test]
fn pending_xwayland_restore_is_cancelled_when_its_generation_ends() {
    let mut fixture = stationary_pointer_xwayland_fixture();
    let mut snapshot = fake_snapshot();
    snapshot.surface_id = fixture.parent_surface_id;
    let handle = snapshot.handle;
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));
    let window_id = fixture
        .server
        .state
        .window_id_for_x11_handle(handle)
        .expect("admitted X11 window");
    fixture
        .server
        .set_lifecycle_animation_renderer_available(false);
    assert!(fixture.server.state.minimize_desktop_window(window_id));
    fixture
        .server
        .state
        .withdraw_xwayland_surface_content(fixture.parent_surface_id);

    assert!(
        fixture
            .server
            .state
            .restore_minimized_desktop_window(window_id)
    );
    assert!(
        fixture
            .server
            .state
            .pending_xwayland_restores
            .contains_key(&window_id)
    );

    fixture
        .server
        .state
        .clear_xwayland_generation(handle.generation());

    assert!(
        !fixture
            .server
            .state
            .pending_xwayland_restores
            .contains_key(&window_id)
    );
    assert!(fixture.server.state.window(window_id).is_none());
}

#[test]
fn pending_x11_activation_waits_for_replacement_readiness() {
    let mut fixture = stationary_pointer_xwayland_fixture();
    let mut snapshot = fake_snapshot();
    snapshot.surface_id = fixture.parent_surface_id;
    let handle = snapshot.handle;
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));
    let window_id = fixture
        .server
        .state
        .window_id_for_x11_handle(handle)
        .expect("admitted X11 window");
    let source = fixture
        .server
        .state
        .current_surface_buffers
        .get(&fixture.parent_surface_id)
        .cloned()
        .expect("admitted root content for replacement commits");
    fixture
        .server
        .set_lifecycle_animation_renderer_available(false);
    assert!(fixture.server.state.minimize_desktop_window(window_id));
    let _ = fixture.server.state.take_backend_commands();
    fixture
        .server
        .state
        .remove_current_surface_buffer(fixture.popup_surface_id);
    fixture
        .server
        .state
        .unregister_surface_resource(fixture.parent_surface_id);
    assert_eq!(
        fixture
            .server
            .state
            .activate_desktop_window_action(window_id),
        crate::compositor::state::WindowActionOutcome::Changed
    );
    assert!(fixture.server.state.pending_x11_activation.is_some());
    assert!(
        fixture
            .server
            .state
            .pending_xwayland_restores
            .contains_key(&window_id)
    );
    let _ = fixture.server.take_xwayland_backend_commands(0);

    fixture
        .server
        .apply_xwayland_association_event(XwmAssociationEvent::Associated {
            generation: handle.generation(),
            window: handle,
            surface_id: fixture.popup_surface_id,
        });
    assert!(fixture.server.state.pending_x11_activation.is_some());
    assert!(
        fixture
            .server
            .state
            .pending_xwayland_restores
            .contains_key(&window_id)
    );
    assert!(
        fixture
            .server
            .state
            .window(window_id)
            .is_some_and(|window| window.state.is_minimized())
    );
    assert_eq!(fixture.server.state.focused_window_id, None);
    assert!(
        fixture
            .server
            .take_xwayland_backend_commands(1)
            .iter()
            .all(|command| !matches!(
                command,
                XwmCommand::Focus { window: Some(window), .. } if *window == handle
            ))
    );

    commit_replacement_xwayland_content(&mut fixture, &source, 640, 480, 0, 0);
    assert!(fixture.server.state.pending_x11_activation.is_some());
    assert!(
        fixture
            .server
            .state
            .pending_xwayland_restores
            .contains_key(&window_id)
    );
    assert!(
        fixture
            .server
            .state
            .window(window_id)
            .is_some_and(|window| window.state.is_minimized())
    );
    assert!(
        fixture
            .server
            .take_xwayland_backend_commands(1)
            .iter()
            .all(|command| !matches!(
                command,
                XwmCommand::Focus { window: Some(window), .. } if *window == handle
            ))
    );

    let mismatched_generation = XwaylandGeneration::new(
        NonZeroU64::new(handle.generation().get() + 1).expect("next generation"),
    );
    fixture
        .server
        .state
        .xwayland
        .surface_states
        .get_mut(&fixture.popup_surface_id)
        .expect("live replacement surface state")
        .generation = mismatched_generation;
    assert!(
        !fixture
            .server
            .state
            .complete_pending_xwayland_restore_for_surface(fixture.popup_surface_id)
    );
    fixture.server.state.complete_pending_x11_activation(handle);
    assert!(fixture.server.state.pending_x11_activation.is_some());
    assert!(
        fixture
            .server
            .state
            .pending_xwayland_restores
            .contains_key(&window_id)
    );
    assert!(
        fixture
            .server
            .state
            .window(window_id)
            .is_some_and(|window| window.state.is_minimized())
    );
    assert!(
        fixture
            .server
            .take_xwayland_backend_commands(1)
            .iter()
            .all(|command| !matches!(
                command,
                XwmCommand::Focus { window: Some(window), .. } if *window == handle
            ))
    );

    fixture
        .server
        .state
        .xwayland
        .surface_states
        .get_mut(&fixture.popup_surface_id)
        .expect("live replacement surface state")
        .generation = handle.generation();
    commit_replacement_xwayland_content(&mut fixture, &source, 800, 600, 0, 0);
    assert!(fixture.server.state.pending_x11_activation.is_none());
    assert!(
        !fixture
            .server
            .state
            .pending_xwayland_restores
            .contains_key(&window_id)
    );
    assert!(
        fixture
            .server
            .state
            .window(window_id)
            .is_some_and(|window| !window.state.is_minimized())
    );
    assert_eq!(fixture.server.state.focused_window_id, Some(window_id));
    assert_eq!(
        fixture
            .server
            .take_xwayland_backend_commands(2)
            .iter()
            .filter(|command| matches!(
                command,
                XwmCommand::Focus { window: Some(window), .. } if *window == handle
            ))
            .count(),
        1,
        "compatible content with the matching generation completes activation exactly once"
    );
}

#[test]
fn another_x11_windows_surface_cannot_satisfy_a_pending_restore() {
    let mut fixture = stationary_pointer_xwayland_fixture();
    let mut first_snapshot = fake_snapshot();
    first_snapshot.surface_id = fixture.parent_surface_id;
    let first_handle = first_snapshot.handle;
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(first_snapshot));
    let first_window_id = fixture
        .server
        .state
        .window_id_for_x11_handle(first_handle)
        .expect("first X11 window");

    let second_handle = X11WindowHandle::new(
        first_handle.generation(),
        first_handle.xid().saturating_add(1),
    );
    fixture
        .server
        .apply_xwayland_association_event(XwmAssociationEvent::Associated {
            generation: second_handle.generation(),
            window: second_handle,
            surface_id: fixture.popup_surface_id,
        });
    let mut second_snapshot = fake_snapshot();
    second_snapshot.handle = second_handle;
    second_snapshot.surface_id = fixture.popup_surface_id;
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(second_snapshot));
    let second_window_id = fixture
        .server
        .state
        .window_id_for_x11_handle(second_handle)
        .expect("second X11 window");
    let second_content = fixture
        .server
        .state
        .current_surface_buffers
        .get(&fixture.popup_surface_id)
        .cloned()
        .expect("second window content");

    fixture
        .server
        .set_lifecycle_animation_renderer_available(false);
    assert!(
        fixture
            .server
            .state
            .minimize_desktop_window(first_window_id)
    );
    fixture
        .server
        .state
        .withdraw_xwayland_surface_content(fixture.parent_surface_id);
    assert!(
        fixture
            .server
            .state
            .restore_minimized_desktop_window(first_window_id)
    );
    assert!(
        fixture
            .server
            .state
            .pending_xwayland_restores
            .contains_key(&first_window_id)
    );

    assert!(fixture.server.state.commit_xwayland_surface_buffer(
        fixture.popup_surface_id,
        second_content,
        Vec::new(),
        SurfacePublicationSource::Immediate,
    ));

    assert_eq!(
        fixture.server.state.window_id_for_x11_handle(second_handle),
        Some(second_window_id)
    );
    assert!(
        fixture
            .server
            .state
            .pending_xwayland_restores
            .contains_key(&first_window_id)
    );
    assert!(
        fixture
            .server
            .state
            .window(first_window_id)
            .is_some_and(|window| window.state.is_minimized())
    );
}

#[test]
fn pending_xwayland_restore_is_cancelled_when_its_window_is_destroyed() {
    let mut fixture = stationary_pointer_xwayland_fixture();
    let mut snapshot = fake_snapshot();
    snapshot.surface_id = fixture.parent_surface_id;
    let handle = snapshot.handle;
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));
    let window_id = fixture
        .server
        .state
        .window_id_for_x11_handle(handle)
        .expect("admitted X11 window");
    fixture
        .server
        .set_lifecycle_animation_renderer_available(false);
    assert!(fixture.server.state.minimize_desktop_window(window_id));
    fixture
        .server
        .state
        .withdraw_xwayland_surface_content(fixture.parent_surface_id);
    assert!(
        fixture
            .server
            .state
            .restore_minimized_desktop_window(window_id)
    );
    assert!(
        fixture
            .server
            .state
            .pending_xwayland_restores
            .contains_key(&window_id)
    );

    assert!(
        fixture
            .server
            .state
            .remove_desktop_window(window_id)
            .is_some()
    );

    assert!(
        !fixture
            .server
            .state
            .pending_xwayland_restores
            .contains_key(&window_id)
    );
}

#[test]
fn destroyed_minimized_xwayland_surface_is_not_restored_as_stale_content() {
    let mut fixture = first_buffer_fixture();
    admit_first_buffer(&mut fixture, 37, 42);

    let handle = fake_snapshot().handle;
    let window_id = fixture
        .server
        .state
        .window_id_for_x11_handle(handle)
        .expect("admitted X11 window");
    assert!(fixture.server.state.minimize_desktop_window(window_id));
    assert!(fixture.server.renderable_surfaces().is_empty());

    fixture
        .server
        .state
        .unregister_surface_resource(fixture.surface_id);
    assert!(
        fixture
            .server
            .state
            .restore_minimized_desktop_window(window_id)
    );
    assert!(
        fixture
            .server
            .renderable_surfaces()
            .iter()
            .all(|surface| surface.surface_id != fixture.surface_id)
    );
}

#[test]
fn replacement_surface_commit_stays_hidden_while_x11_window_is_minimized() {
    let mut fixture = first_buffer_fixture();
    admit_first_buffer(&mut fixture, 37, 42);

    let handle = fake_snapshot().handle;
    let window_id = fixture
        .server
        .state
        .window_id_for_x11_handle(handle)
        .expect("admitted X11 window");
    assert!(fixture.server.state.minimize_desktop_window(window_id));

    let replacement_surface_id = fixture.surface_id.saturating_add(1);
    fixture
        .server
        .state
        .attach_x11_surface(handle, replacement_surface_id)
        .expect("attach replacement surface");
    let pending = fixture
        .server
        .state
        .current_surface_buffers
        .get(&fixture.surface_id)
        .cloned()
        .expect("replacement commit buffer");
    let pending = replacement_xwayland_content(&pending, 800, 600, 0, 0);
    fixture.server.state.commit_xwayland_surface_buffer(
        replacement_surface_id,
        pending,
        Vec::new(),
        SurfacePublicationSource::Immediate,
    );

    assert!(fixture.server.renderable_surfaces().is_empty());
}

#[test]
fn restore_adopts_active_xwayland_surface_after_old_surface_is_retired() {
    let mut fixture = first_buffer_fixture();
    admit_first_buffer(&mut fixture, 37, 42);

    let handle = fake_snapshot().handle;
    let window_id = fixture
        .server
        .state
        .window_id_for_x11_handle(handle)
        .expect("admitted X11 window");
    assert!(fixture.server.state.minimize_desktop_window(window_id));

    let replacement_surface_id = fixture.surface_id.saturating_add(1);
    fixture.server.state.surface_role_lifecycles.insert(
        replacement_surface_id,
        SurfaceRoleLifecycle {
            permanent: Some(PermanentSurfaceRole::Xwayland),
            live_instance: Some(LiveRoleInstance::Xwayland),
            xdg_association: false,
        },
    );
    fixture.server.state.xwayland.surface_states.insert(
        replacement_surface_id,
        XwaylandSurfaceState {
            generation: handle.generation(),
            pending_serial: None,
            committed_serial: None,
            association_object_alive: true,
        },
    );
    fixture
        .server
        .state
        .withdraw_xwayland_surface_content(fixture.surface_id);
    fixture
        .server
        .state
        .attach_x11_surface(handle, replacement_surface_id)
        .expect("attach replacement surface");
    let pending = fixture
        .server
        .state
        .current_surface_buffers
        .get(&fixture.surface_id)
        .cloned()
        .expect("replacement commit buffer");
    let pending = replacement_xwayland_content(&pending, 800, 600, 0, 0);
    fixture.server.state.commit_xwayland_surface_buffer(
        replacement_surface_id,
        pending,
        Vec::new(),
        SurfacePublicationSource::Immediate,
    );

    assert!(fixture.server.renderable_surfaces().is_empty());
    assert!(
        fixture
            .server
            .state
            .restore_minimized_desktop_window(window_id)
    );
    assert_eq!(
        fixture.server.state.window_id_for_x11_handle(handle),
        Some(window_id)
    );
    assert!(
        fixture
            .server
            .renderable_surfaces()
            .iter()
            .any(|surface| surface.surface_id == replacement_surface_id)
    );
    assert!(
        fixture
            .server
            .renderable_surfaces()
            .iter()
            .all(|surface| surface.surface_id != fixture.surface_id)
    );
}

#[test]
fn x11_window_ready_initial_focus_activates_normal_toplevel() {
    let mut fixture = first_buffer_fixture();
    let mut snapshot = fake_snapshot();
    snapshot.surface_id = fixture.surface_id;
    let handle = snapshot.handle;

    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));

    let window_id = fixture
        .server
        .state
        .window_id_for_x11_handle(handle)
        .expect("normal X11 window admitted");
    let window = fixture
        .server
        .state
        .window(window_id)
        .expect("admitted window");
    let canonical_frame = window
        .x11_geometry
        .as_ref()
        .expect("canonical X11 frame after initial state")
        .frame;
    let scene_node_id = fixture
        .server
        .state
        .scene_node_id_for_window_group(window_id)
        .expect("window group node");
    let open_effect =
        assert_window_open_ownership(&fixture.server.state, fixture.surface_id, scene_node_id);
    let open_start = fixture
        .server
        .state
        .presentation_animator
        .sample_at_transition_start_for_scene_node(scene_node_id)
        .expect("admission starts Geometry after canonical state is applied");
    let target = fixture
        .server
        .state
        .current_presentation_rect_for_root(fixture.surface_id)
        .expect("final canonical X11 target");
    let expected_start = match open_effect {
        crate::animation_control::AnimationEffect::WindowScale => {
            crate::presentation_animation::PresentationRect::new(
                target.x() + target.width() * 0.03,
                target.y() + target.height() * 0.03,
                target.width() * 0.94,
                target.height() * 0.94,
            )
            .expect("scale start rect from post-admission canonical geometry")
        }
        crate::animation_control::AnimationEffect::WindowGlide => {
            crate::presentation_animation::PresentationRect::new(
                target.x(),
                target.y() + 24.0,
                target.width(),
                target.height(),
            )
            .expect("glide start rect below post-admission canonical geometry")
        }
        _ => unreachable!("WindowOpen helper validates the effective effect"),
    };
    assert_eq!(
        open_start.rect, expected_start,
        "WindowOpen source geometry must match the effective effect"
    );
    assert!(canonical_frame.width > 0 && canonical_frame.height > 0);
    assert_eq!(fixture.server.state.focused_window_id, Some(window_id));
    assert_eq!(
        fixture
            .server
            .state
            .focused_surface
            .as_ref()
            .map(crate::compositor::compositor_surface_id),
        Some(fixture.surface_id)
    );

    assert!(
        fixture
            .server
            .take_xwayland_backend_commands(0)
            .iter()
            .any(|command| matches!(
                command,
                XwmCommand::Focus {
                    window: Some(window),
                    ..
                } if *window == handle
            ))
    );
}

#[test]
fn x11_window_ready_initial_focus_skips_auxiliary_popup() {
    let mut fixture = first_buffer_fixture();
    let mut snapshot = fake_snapshot();
    snapshot.surface_id = fixture.surface_id;
    snapshot.window_types = X11WindowTypes::new(vec![X11WindowType::PopupMenu]);
    let handle = snapshot.handle;

    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));

    if let Some(window_id) = fixture.server.state.window_id_for_x11_handle(handle)
        && let Some(scene_node_id) = fixture
            .server
            .state
            .scene_node_id_for_window_group(window_id)
    {
        assert!(
            !fixture
                .server
                .state
                .presentation_animator
                .has_track(scene_node_id)
        );
    }

    assert!(
        fixture
            .server
            .take_xwayland_backend_commands(0)
            .iter()
            .all(|command| !matches!(
                command,
                XwmCommand::Focus {
                    window: Some(window),
                    ..
                } if *window == handle
            ))
    );
}

#[test]
fn late_kind_change_removes_normal_membership_without_focus_flash() {
    let mut fixture = first_buffer_fixture();
    let mut snapshot = fake_snapshot();
    snapshot.surface_id = fixture.surface_id;
    let handle = snapshot.handle;

    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));
    let _ = fixture.server.take_xwayland_backend_commands(0);

    let metadata_commands = fixture
        .server
        .apply_xwayland_window_event(XwmEvent::MetadataChanged {
            window: handle,
            delta: crate::xwayland::xwm::X11MetadataDelta::Kind(
                DesktopWindowKind::OverrideRedirect,
            ),
        });

    assert!(
        metadata_commands
            .iter()
            .all(|command| !matches!(command, XwmCommand::Raise(_)))
    );
    assert!(metadata_commands.iter().any(|command| matches!(
        command,
        XwmCommand::ConfigureFrame {
            window,
            geometry,
            ..
        }
            if *window == handle && *geometry == handle_geometry(&fixture.server, handle)
    )));

    assert!(fixture.server.state.x11_client_lists().0.is_empty());
    assert!(
        fixture
            .server
            .take_xwayland_backend_commands(0)
            .iter()
            .all(|command| !matches!(
                command,
                XwmCommand::Focus {
                    window: Some(window),
                    ..
                } if *window == handle
            ))
    );
}

fn handle_geometry(server: &super::OwnCompositorServer, handle: X11WindowHandle) -> X11Geometry {
    server
        .state
        .x11_authoritative_geometry(handle)
        .expect("X11 geometry")
}

#[test]
fn x11_client_moveresize_requires_held_button_and_starts_move() {
    let mut fixture = first_buffer_fixture();
    let mut snapshot = fake_snapshot();
    snapshot.surface_id = fixture.surface_id;
    snapshot.geometry = X11Geometry {
        x: 100,
        y: 100,
        width: 2,
        height: 2,
    };
    let handle = snapshot.handle;
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));

    let request = XwmEvent::MoveResizeRequested {
        window: handle,
        request: X11MoveResizeRequest {
            root_x: 101,
            root_y: 101,
            direction: X11MoveResizeDirection::Move,
            button: 1,
            source: 1,
        },
    };
    fixture.server.apply_xwayland_window_event(request.clone());
    assert!(!fixture.server.window_interaction_active());

    fixture.server.send_pointer_motion(101.0, 101.0);
    fixture.server.send_pointer_button(0x110, true);
    fixture.server.apply_xwayland_window_event(request);

    let interaction = fixture
        .server
        .window_interaction_debug_snapshot()
        .expect("X11 client move interaction");
    assert_eq!(
        interaction.kind,
        crate::compositor::WindowInteractionKind::Move
    );
    assert_eq!(
        interaction.source,
        crate::compositor::WindowInteractionSource::X11NetWmMoveResize
    );
    assert_eq!(interaction.trigger_button, Some(0x110));
}

#[test]
fn x11_moveresize_uses_seat_button_state_across_surface_boundary() {
    let mut fixture = first_buffer_fixture();
    let mut snapshot = fake_snapshot();
    snapshot.surface_id = fixture.surface_id;
    let handle = snapshot.handle;
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));

    fixture.server.send_pointer_motion(101.0, 101.0);
    fixture.server.send_pointer_button(0x110, true);
    fixture
        .server
        .state
        .held_pointer_buttons
        .last_mut()
        .expect("held seat button")
        .root_surface_id = fixture.surface_id.saturating_add(1);

    let result = fixture.server.state.begin_x11_client_window_interaction(
        handle,
        101.0,
        101.0,
        crate::compositor::WindowInteractionKind::Move,
        1,
    );
    assert_eq!(result, X11MoveResizeBeginResult::Began);
}

#[test]
fn release_after_client_message_does_not_retroactively_reject_request() {
    let mut fixture = first_buffer_fixture();
    let mut snapshot = fake_snapshot();
    snapshot.surface_id = fixture.surface_id;
    let handle = snapshot.handle;
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));
    fixture.server.send_pointer_motion(101.0, 101.0);
    fixture.server.send_pointer_button(0x110, true);

    let result = fixture.server.state.begin_x11_client_window_interaction(
        handle,
        101.0,
        101.0,
        crate::compositor::WindowInteractionKind::Move,
        1,
    );
    assert_eq!(result, X11MoveResizeBeginResult::Began);
    assert!(
        fixture
            .server
            .end_window_interaction_for_button(0x110)
            .ended()
    );
    fixture.server.send_pointer_button(0x110, false);
    assert!(!fixture.server.window_interaction_active());
}

#[test]
fn release_before_client_message_rejects_stale_request() {
    let mut fixture = first_buffer_fixture();
    let mut snapshot = fake_snapshot();
    snapshot.surface_id = fixture.surface_id;
    let handle = snapshot.handle;
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));
    fixture.server.send_pointer_motion(101.0, 101.0);
    fixture.server.send_pointer_button(0x110, true);
    fixture.server.send_pointer_button(0x110, false);

    let result = fixture.server.state.begin_x11_client_window_interaction(
        handle,
        101.0,
        101.0,
        crate::compositor::WindowInteractionKind::Move,
        1,
    );
    assert_eq!(result, X11MoveResizeBeginResult::NoPressedButton);
}

#[test]
fn moveresize_button_mismatch_is_observable() {
    let mut fixture = first_buffer_fixture();
    let mut snapshot = fake_snapshot();
    snapshot.surface_id = fixture.surface_id;
    let handle = snapshot.handle;
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));
    fixture.server.send_pointer_motion(101.0, 101.0);
    fixture.server.send_pointer_button(0x110, true);

    let result = fixture.server.state.begin_x11_client_window_interaction(
        handle,
        101.0,
        101.0,
        crate::compositor::WindowInteractionKind::Move,
        3,
    );
    assert_eq!(result, X11MoveResizeBeginResult::ButtonMismatch);
}

#[test]
fn x11_client_moveresize_maps_edges_and_accepts_cancel() {
    let mut fixture = first_buffer_fixture();
    let mut snapshot = fake_snapshot();
    snapshot.surface_id = fixture.surface_id;
    snapshot.geometry = X11Geometry {
        x: 100,
        y: 100,
        width: 2,
        height: 2,
    };
    let handle = snapshot.handle;
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));
    fixture.server.send_pointer_motion(101.0, 101.0);
    fixture.server.send_pointer_button(0x110, true);

    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::MoveResizeRequested {
            window: handle,
            request: X11MoveResizeRequest {
                root_x: 101,
                root_y: 101,
                direction: X11MoveResizeDirection::TopLeft,
                button: 1,
                source: 1,
            },
        });
    assert_eq!(
        fixture
            .server
            .window_interaction_debug_snapshot()
            .expect("X11 client resize interaction")
            .kind,
        crate::compositor::WindowInteractionKind::Resize(crate::compositor::ResizeEdges::new(
            true, false, true, false
        ))
    );

    let other_handle = X11WindowHandle::new(
        XwaylandGeneration::new(NonZeroU64::new(1).expect("generation")),
        handle.xid().saturating_add(1),
    );
    assert!(
        !fixture
            .server
            .state
            .cancel_x11_client_window_interaction(other_handle)
    );
    assert!(fixture.server.window_interaction_active());

    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::MoveResizeRequested {
            window: handle,
            request: X11MoveResizeRequest {
                root_x: 101,
                root_y: 101,
                direction: X11MoveResizeDirection::Cancel,
                button: 1,
                source: 1,
            },
        });
    assert!(!fixture.server.window_interaction_active());
}

#[test]
fn x11_partial_moveresize_preserves_unrequested_geometry() {
    let mut fixture = first_buffer_fixture();
    let mut snapshot = fake_snapshot();
    snapshot.surface_id = fixture.surface_id;
    snapshot.geometry = X11Geometry {
        x: 100,
        y: 120,
        width: 640,
        height: 480,
    };
    let handle = snapshot.handle;
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));

    let commands = fixture
        .server
        .apply_xwayland_window_event(XwmEvent::ConfigureRequested {
            window: handle,
            request: X11ConfigureRequest {
                requested: X11Geometry {
                    x: 200,
                    y: 0,
                    width: 0,
                    height: 0,
                },
                fields: X11ConfigureFlags {
                    x: true,
                    ..X11ConfigureFlags::default()
                },
                client_event_sequence: None,
                border_width: 0,
                sibling: None,
                stack_mode: None,
            },
        });

    assert!(matches!(
        commands.as_slice(),
        [XwmCommand::Configure { geometry, fields, .. }]
            if *geometry == X11Geometry {
                x: 200,
                y: crate::compositor::render::FIRST_SURFACE_OFFSET.1,
                width: 640,
                height: 480,
            } && fields.x
    ));
}

#[test]
fn floating_x11_resize_request_stays_inside_the_usable_work_area() {
    let mut fixture = first_buffer_fixture();
    let mut snapshot = fake_snapshot();
    snapshot.surface_id = fixture.surface_id;
    snapshot.geometry = X11Geometry {
        x: 136,
        y: 136,
        width: 800,
        height: 600,
    };
    let handle = snapshot.handle;
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));
    let current = handle_geometry(&fixture.server, handle);
    let usable = fixture.server.state.usable_output_geometry();
    let extents = fixture.server.state.x11_decoration_frame_extents(handle);

    let commands = fixture
        .server
        .apply_xwayland_window_event(XwmEvent::ConfigureRequested {
            window: handle,
            request: X11ConfigureRequest {
                requested: X11Geometry {
                    x: 0,
                    y: 0,
                    width: 1_920,
                    height: 1_080,
                },
                fields: X11ConfigureFlags {
                    width: true,
                    height: true,
                    ..X11ConfigureFlags::default()
                },
                client_event_sequence: None,
                border_width: 0,
                sibling: None,
                stack_mode: None,
            },
        });
    let accepted = match commands.as_slice() {
        [XwmCommand::Configure { geometry, .. }] => *geometry,
        other => panic!("expected one normalized Configure command, got {other:?}"),
    };

    assert_eq!(accepted.x, current.x, "width-only resize must preserve x");
    assert_eq!(accepted.y, current.y, "height-only resize must preserve y");
    assert!(accepted.width < 1_920 || accepted.height < 1_080);
    let frame_left = f64::from(accepted.x) - f64::from(extents[0]);
    let frame_top = f64::from(accepted.y) - f64::from(extents[2]);
    let frame_right = f64::from(accepted.x) + f64::from(accepted.width) + f64::from(extents[1]);
    let frame_bottom = f64::from(accepted.y) + f64::from(accepted.height) + f64::from(extents[3]);
    assert!(frame_left >= usable.x);
    assert!(frame_top >= usable.y);
    assert!(frame_right <= usable.x + usable.width);
    assert!(frame_bottom <= usable.y + usable.height);
    assert_eq!(
        fixture.server.state.x11_authoritative_geometry(handle),
        Some(accepted),
        "only the accepted geometry becomes managed authority"
    );
}

#[test]
fn floating_x11_explicit_position_is_clamped_with_its_server_frame() {
    let mut fixture = first_buffer_fixture();
    let mut snapshot = fake_snapshot();
    snapshot.surface_id = fixture.surface_id;
    snapshot.geometry = X11Geometry {
        x: 136,
        y: 136,
        width: 800,
        height: 600,
    };
    let handle = snapshot.handle;
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));
    let usable = fixture.server.state.usable_output_geometry();
    let extents = fixture.server.state.x11_decoration_frame_extents(handle);

    let commands = fixture
        .server
        .apply_xwayland_window_event(XwmEvent::ConfigureRequested {
            window: handle,
            request: X11ConfigureRequest {
                requested: X11Geometry {
                    x: -400,
                    y: -200,
                    width: 0,
                    height: 0,
                },
                fields: X11ConfigureFlags {
                    x: true,
                    y: true,
                    ..X11ConfigureFlags::default()
                },
                client_event_sequence: None,
                border_width: 0,
                sibling: None,
                stack_mode: None,
            },
        });
    let accepted = match commands.as_slice() {
        [XwmCommand::Configure { geometry, .. }] => *geometry,
        other => panic!("expected one normalized Configure command, got {other:?}"),
    };

    assert!(f64::from(accepted.x) - f64::from(extents[0]) >= usable.x);
    assert!(f64::from(accepted.y) - f64::from(extents[2]) >= usable.y);
    assert!(
        f64::from(accepted.x) + f64::from(accepted.width) + f64::from(extents[1])
            <= usable.x + usable.width
    );
    assert!(
        f64::from(accepted.y) + f64::from(accepted.height) + f64::from(extents[3])
            <= usable.y + usable.height
    );
}

#[test]
fn pending_xwayland_restore_tracks_work_area_accepted_configure_geometry() {
    let mut fixture = stationary_pointer_xwayland_fixture();
    let managed = X11Geometry {
        x: 37,
        y: 42,
        width: 800,
        height: 600,
    };
    let (window_id, handle, source_content) =
        prepare_pending_xwayland_restore(&mut fixture, managed);
    let usable = fixture.server.state.usable_output_geometry();
    let extents = fixture.server.state.x11_decoration_frame_extents(handle);

    let commands = fixture
        .server
        .apply_xwayland_window_event(XwmEvent::ConfigureRequested {
            window: handle,
            request: X11ConfigureRequest {
                requested: X11Geometry {
                    x: -1,
                    y: -1,
                    width: 1_920,
                    height: 1_080,
                },
                fields: X11ConfigureFlags {
                    width: true,
                    height: true,
                    ..X11ConfigureFlags::default()
                },
                client_event_sequence: None,
                border_width: 0,
                sibling: None,
                stack_mode: None,
            },
        });
    let accepted = match commands.as_slice() {
        [XwmCommand::Configure { geometry, .. }] => *geometry,
        other => panic!("expected one normalized Configure command, got {other:?}"),
    };
    assert_eq!((accepted.x, accepted.y), (managed.x, managed.y));
    assert!(accepted.width < 1_920 || accepted.height < 1_080);
    assert!(f64::from(accepted.x) - f64::from(extents[0]) >= usable.x);
    assert!(f64::from(accepted.y) - f64::from(extents[2]) >= usable.y);
    assert!(
        f64::from(accepted.x) + f64::from(accepted.width) + f64::from(extents[1])
            <= usable.x + usable.width
    );
    assert!(
        f64::from(accepted.y) + f64::from(accepted.height) + f64::from(extents[3])
            <= usable.y + usable.height
    );
    assert_eq!(
        fixture.server.state.x11_authoritative_geometry(handle),
        Some(accepted)
    );
    assert!(
        fixture
            .server
            .state
            .pending_xwayland_restores
            .contains_key(&window_id)
    );

    commit_replacement_xwayland_content(&mut fixture, &source_content, 1_920, 1_080, 0, 0);
    assert!(
        fixture
            .server
            .state
            .pending_xwayland_restores
            .contains_key(&window_id)
    );
    assert_eq!(
        fixture.server.state.x11_authoritative_geometry(handle),
        Some(accepted),
        "a stale backing commit cannot change accepted managed geometry"
    );
    commit_replacement_xwayland_content(
        &mut fixture,
        &source_content,
        accepted.width,
        accepted.height,
        0,
        0,
    );
    assert!(
        !fixture
            .server
            .state
            .pending_xwayland_restores
            .contains_key(&window_id)
    );
    let rect = fixture
        .server
        .state
        .window(window_id)
        .and_then(|window| window.x11_materialized_client_rect)
        .expect("accepted X11 geometry remains materialized after restore");
    assert_eq!(
        (rect.width(), rect.height()),
        (f64::from(accepted.width), f64::from(accepted.height))
    );
}

#[test]
fn xwayland_stale_content_publication_keeps_managed_aperture_for_render_and_input() {
    let mut fixture = first_buffer_fixture_with_buffer_size(1_920, 1_080);
    let mut snapshot = fake_snapshot();
    snapshot.surface_id = fixture.surface_id;
    snapshot.geometry = X11Geometry {
        x: 136,
        y: 136,
        width: 800,
        height: 600,
    };
    let handle = snapshot.handle;
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));
    let window_id = fixture
        .server
        .state
        .window_id_for_x11_handle(handle)
        .expect("managed X11 window");
    let accepted_geometry = fixture
        .server
        .state
        .x11_authoritative_geometry(handle)
        .expect("accepted X11 geometry");
    let accepted_rect = fixture
        .server
        .state
        .window(window_id)
        .and_then(|window| window.x11_materialized_client_rect)
        .expect("materialized X11 client rectangle");
    assert_eq!(
        (accepted_geometry.width, accepted_geometry.height),
        (800, 600)
    );

    let stale_content = fixture
        .server
        .state
        .current_surface_buffers
        .get(&fixture.surface_id)
        .cloned()
        .expect("committed XWayland content");
    assert!(fixture.server.state.commit_xwayland_surface_buffer(
        fixture.surface_id,
        stale_content,
        Vec::new(),
        SurfacePublicationSource::Immediate,
    ));

    assert_eq!(
        fixture.server.state.x11_authoritative_geometry(handle),
        Some(accepted_geometry),
        "wl_surface publication updates content, never managed geometry"
    );
    assert_eq!(
        fixture
            .server
            .state
            .window(window_id)
            .and_then(|window| { window.x11_materialized_client_rect }),
        Some(accepted_rect)
    );
    let root = fixture
        .server
        .state
        .renderable_surface(fixture.surface_id)
        .expect("published stale XWayland surface");
    assert_eq!(
        root.render_target_size, None,
        "stale content is never stretched"
    );
    assert_eq!((root.width, root.height), (1_920, 1_080));
    let scene_surfaces = fixture.server.state.active_scene_surfaces();
    let scene_assignments = fixture
        .server
        .state
        .active_scene_surface_render_assignments();
    let root_index = scene_surfaces
        .iter()
        .position(|surface| surface.surface_id == fixture.surface_id)
        .unwrap_or_else(|| {
            panic!(
                "XWayland root missing from production scene: root={root:?}, scene_surfaces={scene_surfaces:?}"
            )
        });
    let assignment = scene_assignments
        .get(root_index)
        .expect("production scene assignment matches its surface order");
    let expected_visible_target = SurfaceTargetRect::new(
        accepted_rect.x().round() as i32,
        accepted_rect.y().round() as i32,
        accepted_rect.width().round() as u32,
        accepted_rect.height().round() as u32,
    );
    let element = crate::compositor::RenderSceneElement::from_surface_with_aperture(
        root,
        assignment.target,
        assignment.visual_clip.clone(),
    );
    assert_eq!(
        element.visible_target(),
        expected_visible_target,
        "stale backing pixels remain bounded by the accepted managed rectangle"
    );
    assert_eq!(
        crate::compositor::render::surface_local_point_for_assignment(
            root,
            assignment,
            accepted_rect.x() + accepted_rect.width() / 2.0,
            accepted_rect.y() + accepted_rect.height() / 2.0,
        ),
        Some((400.0, 300.0)),
        "input uses the same production assignment and logical surface mapping"
    );
    assert_eq!(
        crate::compositor::render::surface_local_point_for_assignment(
            root,
            assignment,
            accepted_rect.x() + accepted_rect.width() + 1.0,
            accepted_rect.y() + accepted_rect.height() / 2.0,
        ),
        None,
        "input outside the visible managed aperture cannot hit stale content"
    );
}

#[test]
fn x11_client_configure_left_resize_preserves_right_edge() {
    let mut fixture = first_buffer_fixture();
    let mut snapshot = fake_snapshot();
    snapshot.surface_id = fixture.surface_id;
    snapshot.geometry = X11Geometry {
        x: 100,
        y: 120,
        width: 640,
        height: 480,
    };
    let handle = snapshot.handle;
    fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));
    let managed_y = handle_geometry(&fixture.server, handle).y;

    let commands = fixture
        .server
        .apply_xwayland_window_event(XwmEvent::ConfigureRequested {
            window: handle,
            request: X11ConfigureRequest {
                requested: X11Geometry {
                    x: 120,
                    y: 0,
                    width: 620,
                    height: 0,
                },
                fields: X11ConfigureFlags {
                    x: true,
                    width: true,
                    ..X11ConfigureFlags::default()
                },
                client_event_sequence: None,
                border_width: 0,
                sibling: None,
                stack_mode: None,
            },
        });

    let expected = X11Geometry {
        x: 120,
        y: managed_y,
        width: 620,
        height: 480,
    };
    assert!(matches!(
        commands.as_slice(),
        [XwmCommand::Configure { geometry, .. }] if *geometry == expected
    ));
    assert_eq!(handle_geometry(&fixture.server, handle), expected);
    assert_eq!(expected.x + i32::try_from(expected.width).unwrap(), 740);

    let surface = &fixture.server.renderable_surfaces()[0];
    assert_eq!(
        (surface.width, surface.height),
        (2, 2),
        "client geometry must not replace the committed wl_surface extent"
    );
    assert_eq!(
        surface.render_target_size, None,
        "an Xwayland geometry update must not scale stale client content"
    );

    let server = fixture.server;
    let (running, server_thread) = super::spawn_test_server(server);
    let qh = fixture.queue.handle();
    let next_buffer =
        fixture
            ._pool
            .create_buffer(16, 2, 2, 8, client_wl_shm::Format::Argb8888, &qh, ());
    fixture.surface.attach(Some(&next_buffer), 0, 0);
    fixture.surface.damage_buffer(0, 0, 2, 2);
    fixture.surface.commit();
    fixture.connection.flush().expect("flush resize buffer");
    fixture
        .queue
        .roundtrip(&mut super::RegistryTestState::default())
        .expect("complete resize buffer commit");
    fixture.server = super::stop_test_server(running, server_thread);

    let surface = &fixture.server.renderable_surfaces()[0];
    assert_eq!((surface.width, surface.height), (2, 2));
    assert_eq!(
        surface.render_target_size, None,
        "an Xwayland publication must keep stale content at its committed extent"
    );
}
#[test]
fn x11_configure_notify_does_not_mutate_committed_buffer_extent() {
    let mut fixture = first_buffer_fixture();
    admit_first_buffer(&mut fixture, 100, 120);
    let handle = fake_snapshot().handle;

    assert_eq!(
        fixture.server.renderable_surfaces()[0].width,
        2,
        "fixture starts with a 2-pixel committed buffer"
    );
    assert_eq!(fixture.server.renderable_surfaces()[0].height, 2);

    fixture.server.state.reconcile_x11_configure_notify(
        handle,
        X11Geometry {
            x: 200,
            y: 220,
            width: 1200,
            height: 900,
        },
    );

    let committed = &fixture.server.renderable_surfaces()[0];
    assert_eq!(committed.width, 2);
    assert_eq!(committed.height, 2);
}

#[test]
fn minimize_uses_managed_x11_client_rect_instead_of_backing_surface_size() {
    let mut fixture = first_buffer_fixture();
    admit_first_buffer(&mut fixture, 136, 136);
    let handle = fake_snapshot().handle;
    let window_id = fixture
        .server
        .state
        .window_id_for_x11_handle(handle)
        .expect("managed X11 window");
    let managed_rect =
        crate::presentation_animation::PresentationRect::new(136.0, 136.0, 800.0, 600.0)
            .expect("managed client rectangle");
    {
        let window = fixture
            .server
            .state
            .window_mut(window_id)
            .expect("managed X11 window state");
        window.x11_materialized_client_rect = Some(managed_rect);
        let geometry = window.x11_geometry.as_mut().expect("X11 geometry");
        geometry.frame.width = 800;
        geometry.frame.height = 600;
    }
    let backing = fixture
        .server
        .state
        .renderable_surfaces
        .iter_mut()
        .find(|surface| surface.surface_id == fixture.surface_id)
        .expect("backing surface");
    backing.width = 1920;
    backing.height = 1080;
    backing.render_target_size =
        Some(crate::render_backend::buffer::BufferSize::new(800, 600).unwrap());

    assert_eq!(
        fixture
            .server
            .state
            .lifecycle_window_rect(fixture.surface_id),
        Some(managed_rect),
        "lifecycle geometry comes from the managed X11 window"
    );
    fixture
        .server
        .set_lifecycle_animation_renderer_available(false);
    assert!(fixture.server.state.minimize_desktop_window(window_id));
    assert_eq!(
        fixture
            .server
            .state
            .window(window_id)
            .and_then(|window| window.x11_materialized_client_rect),
        Some(managed_rect),
        "minimization cannot rewrite X11 geometry from backing dimensions"
    );
}

#[test]
fn minimize_lifecycle_bounds_follow_rendered_xwayland_aperture() {
    let mut fixture = first_buffer_fixture();
    admit_first_buffer(&mut fixture, 136, 136);
    let handle = fake_snapshot().handle;
    let window_id = fixture
        .server
        .state
        .window_id_for_x11_handle(handle)
        .expect("managed X11 window");
    let managed_rect =
        crate::presentation_animation::PresentationRect::new(136.0, 136.0, 800.0, 600.0)
            .expect("managed client rectangle");
    {
        let window = fixture
            .server
            .state
            .window_mut(window_id)
            .expect("managed X11 window state");
        window.x11_materialized_client_rect = Some(managed_rect);
        let geometry = window.x11_geometry.as_mut().expect("X11 geometry");
        geometry.client = X11Geometry {
            x: 136,
            y: 136,
            width: 800,
            height: 600,
        };
        geometry.frame.placement = SurfacePlacement::absolute_root_at(136, 136);
        geometry.frame.width = 800;
        geometry.frame.height = 600;
    }
    let backing = fixture
        .server
        .state
        .renderable_surfaces
        .iter_mut()
        .find(|surface| surface.surface_id == fixture.surface_id)
        .expect("backing surface");
    backing.width = 1920;
    backing.height = 1080;
    backing.placement = SurfacePlacement::absolute_root_at(136, 136);
    backing.render_placement = Some(SurfacePlacement::absolute_root_at(136, 136));
    backing.visual_clip = Some(crate::compositor::SurfaceVisualAperture::logical_only(
        SurfaceTargetRect::new(136, 136, 800, 600),
    ));
    backing.render_target_size = None;
    fixture.server.state.install_x11_visual_geometry(
        fixture.surface_id,
        crate::compositor::WindowGeometry::new(
            SurfacePlacement::absolute_root_at(136, 136),
            800,
            600,
        ),
    );

    assert_eq!(
        fixture
            .server
            .state
            .lifecycle_visible_surface_bounds_for_root(
                fixture.surface_id,
                &fixture.server.state.renderable_surfaces
            ),
        vec![managed_rect],
        "lifecycle planning derives the same visible bound as the ordinary renderer"
    );
    let decoration_bounds = fixture
        .server
        .state
        .native_decoration_render_instances_for_scale(
            &fixture.server.state.renderable_surfaces,
            1.0,
        )
        .into_iter()
        .find(|decoration| decoration.root_surface_id() == fixture.surface_id)
        .and_then(|decoration| {
            let (x, y, width, height) = decoration.scene_snapshot().bounds();
            crate::presentation_animation::PresentationRect::new(
                f64::from(x),
                f64::from(y),
                f64::from(width),
                f64::from(height),
            )
        });
    let expected_visual = crate::window_lifecycle_animation::canonical_visual_rect(
        managed_rect,
        [managed_rect],
        decoration_bounds,
    )
    .expect("canonical lifecycle visual bounds");

    let scene_directory = std::env::temp_dir().join(format!(
        "typhon-xwayland-visible-bounds-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock")
            .as_nanos()
    ));
    std::fs::create_dir(&scene_directory).expect("create animation configuration directory");
    fixture.server.state.lifecycle_squash_renderer_available = Some(true);
    fixture.server.state.animation_control =
        crate::animation_control::AnimationControlState::from_store(
            crate::animation_control::AnimationConfigurationStore::new(scene_directory.clone())
                .expect("create animation configuration store"),
        );
    let mut candidate = fixture
        .server
        .state
        .animation_control
        .configuration()
        .clone();
    candidate.overrides.insert(
        crate::animation_control::AnimationSlot::WindowMinimize,
        crate::animation_control::AnimationEffect::MinimizeSquash,
    );
    fixture
        .server
        .state
        .set_animation_configuration(candidate)
        .expect("persist Squash selection");
    let active_assignment = crate::compositor::render::surface_render_space_assignments(
        &fixture.server.state.renderable_surfaces,
        1.0,
    );
    let surface = fixture
        .server
        .state
        .renderable_surfaces
        .iter()
        .find(|surface| surface.surface_id == fixture.surface_id)
        .expect("backing surface");
    let assignment = active_assignment
        .iter()
        .find(|assignment| assignment.target.x() == 136 && assignment.target.y() == 136)
        .expect("active scene render assignment");
    let element = crate::compositor::RenderSceneElement::from_surface_with_aperture(
        surface,
        assignment.target,
        assignment.visual_clip.clone(),
    );
    assert_eq!(
        element.visible_target(),
        SurfaceTargetRect::new(136, 136, 800, 600),
        "ordinary renderer exposes only the managed client aperture"
    );

    assert!(fixture.server.state.minimize_desktop_window(window_id));
    let scene_node_id = fixture
        .server
        .state
        .scene_node_id_for_window_group(window_id)
        .expect("window lifecycle scene node");
    let visual_group = fixture
        .server
        .state
        .lifecycle_visual_group_for_scene_node(scene_node_id)
        .expect("minimize lifecycle visual group");
    assert_eq!(visual_group.canonical_client_rect, managed_rect);
    assert_eq!(
        visual_group.canonical_visual_rect, expected_visual,
        "the Lamp footprint follows rendered visibility instead of backing size"
    );
    let _ = std::fs::remove_dir_all(scene_directory);
}

#[test]
fn single_frame_x11_client_becomes_renderable_without_second_commit() {
    let mut fixture = first_buffer_fixture();
    admit_first_buffer(&mut fixture, 0, 0);

    assert_eq!(fixture.server.renderable_surfaces().len(), 1);
    assert_eq!(
        fixture.server.renderable_surfaces()[0].buffer_id().get(),
        fixture.initial_buffer_id
    );
}

#[test]
fn retained_buffer_uses_compositor_placement_for_managed_window() {
    let mut fixture = first_buffer_fixture();
    admit_first_buffer(&mut fixture, 123, 456);

    assert_eq!(
        fixture.server.renderable_surfaces()[0].placement,
        SurfacePlacement::absolute_root_at(
            crate::compositor::render::FIRST_SURFACE_OFFSET.0,
            crate::compositor::render::FIRST_SURFACE_OFFSET.1,
        )
    );
}

#[test]
fn future_buffer_replaces_adopted_initial_buffer() {
    let mut fixture = first_buffer_fixture();
    admit_first_buffer(&mut fixture, 0, 0);
    let initial_buffer_id = fixture.initial_buffer_id;
    assert_eq!(fixture.server.take_xwayland_buffer_ready_events().len(), 1);

    let server = fixture.server;
    let (running, server_thread) = super::spawn_test_server(server);
    let qh = fixture.queue.handle();
    let second_buffer =
        fixture
            ._pool
            .create_buffer(16, 2, 2, 8, client_wl_shm::Format::Argb8888, &qh, ());
    fixture.surface.attach(Some(&second_buffer), 0, 0);
    fixture.surface.damage_buffer(0, 0, 2, 2);
    fixture.surface.commit();
    fixture
        .connection
        .flush()
        .expect("flush replacement buffer");
    fixture
        .queue
        .roundtrip(&mut super::RegistryTestState::default())
        .expect("complete replacement buffer commit");
    fixture.server = super::stop_test_server(running, server_thread);

    let replacement_id = fixture
        .server
        .current_surface_buffer_id(fixture.surface_id)
        .expect("replacement buffer retained")
        .get();
    assert_ne!(replacement_id, initial_buffer_id);
    assert_eq!(fixture.server.renderable_surfaces().len(), 1);
    assert_eq!(
        fixture.server.renderable_surfaces()[0].buffer_id().get(),
        replacement_id
    );
    assert_eq!(fixture.server.take_xwayland_buffer_ready_events().len(), 1);
}

#[test]
fn mapped_xwayland_frame_callback_completes_after_output_sample_before_present() {
    let mut fixture = first_buffer_fixture();
    admit_first_buffer(&mut fixture, 100, 120);
    // The window-open animation is visual work of its own; this test is
    // about a frame callback that is the only pending work.
    fixture
        .server
        .state
        .presentation_animator
        .set_enabled(false);

    let server = fixture.server;
    let (running, server_thread) = super::spawn_test_server(server);
    let qh = fixture.queue.handle();
    let next_buffer =
        fixture
            ._pool
            .create_buffer(16, 2, 2, 8, client_wl_shm::Format::Argb8888, &qh, ());
    let _frame_callback = fixture.surface.frame(&qh, ());
    fixture.surface.attach(Some(&next_buffer), 0, 0);
    fixture.surface.damage_buffer(0, 0, 2, 2);
    fixture.surface.commit();
    fixture
        .connection
        .flush()
        .expect("flush paced Xwayland commit");
    fixture
        .queue
        .roundtrip(&mut super::RegistryTestState::default())
        .expect("complete paced Xwayland commit");
    fixture.server = super::stop_test_server(running, server_thread);

    assert!(
        fixture.server.has_only_pending_surface_frame_callbacks(),
        "a lone frame callback must not be reported as visual work"
    );
    fixture.server.capture_frame_callbacks_for_render();
    fixture.server.mark_frame_callbacks_rendered_for_prepared();
    let batch_id = fixture
        .server
        .prepared_frame_batch_id()
        .expect("XWayland sample must own a prepared batch");
    fixture
        .server
        .complete_frame_callbacks_after_admission(batch_id, FrameCallbackAdmission::Immediate);
    assert!(
        !fixture.server.has_pending_frame_callbacks(),
        "a sampled output frame must release wl_surface.frame before pageflip"
    );
    let metrics = fixture.server.frame_callback_metrics();
    assert_eq!(metrics.callbacks_requested, 1);
    assert_eq!(metrics.callbacks_captured, 1);
    assert_eq!(metrics.callbacks_completed_after_immediate_admission, 1);
    assert_eq!(metrics.callbacks_found_at_pageflip, 0);

    fixture.server.finish_frame();
    assert!(
        !fixture.server.has_pending_frame_callbacks(),
        "pageflip completion must not send the callback a second time"
    );
}

#[test]
fn window_admission_failure_does_not_publish_retained_buffer() {
    let mut fixture = first_buffer_fixture();
    let mut snapshot = fake_snapshot();
    snapshot.surface_id = fixture.surface_id;
    snapshot.handle = X11WindowHandle::new(
        XwaylandGeneration::new(NonZeroU64::new(2).expect("nonzero")),
        snapshot.handle.xid(),
    );

    assert!(
        fixture
            .server
            .apply_xwayland_window_event(XwmEvent::WindowReady(snapshot))
            .is_empty()
    );
    assert!(fixture.server.renderable_surfaces().is_empty());
    assert_eq!(
        fixture
            .server
            .current_surface_buffer_id(fixture.surface_id)
            .expect("retained buffer remains")
            .get(),
        fixture.initial_buffer_id
    );
    assert_eq!(
        fixture
            .server
            .xwayland_scene_metrics()
            .pre_admission_popup_cancellations,
        0
    );
}

#[test]
fn stale_generation_buffer_is_not_adopted() {
    let mut fixture = first_buffer_fixture();
    let mut snapshot = fake_snapshot();
    snapshot.surface_id = fixture.surface_id;
    snapshot.handle = X11WindowHandle::new(
        XwaylandGeneration::new(NonZeroU64::new(2).expect("nonzero")),
        snapshot.handle.xid(),
    );

    let _ = fixture
        .server
        .apply_xwayland_window_event(XwmEvent::WindowReady(snapshot));
    assert!(fixture.server.renderable_surfaces().is_empty());
}

#[test]
fn adoption_does_not_emit_duplicate_buffer_ready() {
    let mut fixture = first_buffer_fixture();
    assert_eq!(fixture.server.take_xwayland_buffer_ready_events().len(), 1);

    admit_first_buffer(&mut fixture, 0, 0);

    assert!(
        fixture
            .server
            .take_xwayland_buffer_ready_events()
            .is_empty()
    );
}
