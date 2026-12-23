use super::*;

fn logical_visual_clip(surface: &RenderableSurface) -> Option<render::SurfaceTargetRect> {
    surface
        .visual_clip
        .as_ref()
        .map(|clip| clip.logical_target())
}

fn root_surface_origin(surfaces: &[RenderableSurfaceSnapshot]) -> Option<(i32, i32)> {
    surfaces
        .iter()
        .find(|surface| surface.parent_surface_id.is_none())
        .map(|surface| (surface.local_x, surface.local_y))
}

fn root_buffer_id(surfaces: &[RenderableSurfaceSnapshot]) -> Option<u64> {
    surfaces
        .iter()
        .find(|surface| surface.parent_surface_id.is_none())
        .map(|surface| surface.buffer_id)
}

fn initial_offset(x: i32, y: i32) -> (i32, i32) {
    (
        render::FIRST_SURFACE_OFFSET.0 + x,
        render::FIRST_SURFACE_OFFSET.1 + y,
    )
}

fn initial_root_placement(x: i32, y: i32) -> SurfacePlacement {
    let (x, y) = initial_offset(x, y);
    SurfacePlacement::absolute_root_at(x, y)
}

fn initial_target_rect(x: i32, y: i32, width: u32, height: u32) -> render::SurfaceTargetRect {
    let (x, y) = initial_offset(x, y);
    render::SurfaceTargetRect::new(x, y, width, height)
}

fn map_exclusive_top_panel(
    socket_path: &PathBuf,
) -> (
    Connection,
    EventQueue<RegistryTestState>,
    client_wl_surface::WlSurface,
    client_zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
) {
    let stream = UnixStream::connect(socket_path).unwrap();
    let connection = Connection::from_socket(stream).unwrap();
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
    let qh = queue.handle();

    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ()).unwrap();
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
    let layer_shell: client_zwlr_layer_shell_v1::ZwlrLayerShellV1 =
        globals.bind(&qh, 4..=4, ()).unwrap();
    let surface = compositor.create_surface(&qh, ());
    let panel = layer_shell.get_layer_surface(
        &surface,
        None,
        client_zwlr_layer_shell_v1::Layer::Top,
        "reserved-panel".to_string(),
        &qh,
        (),
    );
    panel.set_anchor(
        client_zwlr_layer_surface_v1::Anchor::Top
            | client_zwlr_layer_surface_v1::Anchor::Left
            | client_zwlr_layer_surface_v1::Anchor::Right,
    );
    panel.set_size(0, 32);
    panel.set_exclusive_zone(32);
    surface.commit();
    connection.flush().unwrap();

    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state).unwrap();
    commit_test_buffered_surface(&surface, &shm, &qh, 1280, 32).unwrap();
    connection.flush().unwrap();
    queue.roundtrip(&mut state).unwrap();
    (connection, queue, surface, panel)
}

fn map_overlay_layer_surface(
    socket_path: &PathBuf,
) -> (
    Connection,
    client_wl_surface::WlSurface,
    client_zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
) {
    let stream = UnixStream::connect(socket_path).unwrap();
    let connection = Connection::from_socket(stream).unwrap();
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
    let qh = queue.handle();

    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ()).unwrap();
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
    let layer_shell: client_zwlr_layer_shell_v1::ZwlrLayerShellV1 =
        globals.bind(&qh, 4..=4, ()).unwrap();
    let surface = compositor.create_surface(&qh, ());
    let overlay = layer_shell.get_layer_surface(
        &surface,
        None,
        client_zwlr_layer_shell_v1::Layer::Overlay,
        "mode-raise-overlay".to_string(),
        &qh,
        (),
    );
    overlay.set_anchor(
        client_zwlr_layer_surface_v1::Anchor::Top | client_zwlr_layer_surface_v1::Anchor::Left,
    );
    overlay.set_size(100, 100);
    overlay.set_exclusive_zone(-1);
    surface.commit();
    connection.flush().unwrap();

    let mut state = RegistryTestState::default();
    queue.roundtrip(&mut state).unwrap();
    commit_test_buffered_surface(&surface, &shm, &qh, 100, 100).unwrap();
    connection.flush().unwrap();
    queue.roundtrip(&mut state).unwrap();
    (connection, surface, overlay)
}

/// Stacking index in the active scene, which the frame renders and the
/// pointer hit-tests, rather than the raw renderable list.
fn stack_index_of_root(surfaces: &[RenderableSurfaceSnapshot], root_surface_id: u32) -> usize {
    surfaces
        .iter()
        .find(|surface| surface.surface_id == root_surface_id)
        .and_then(|surface| surface.active_scene_index)
        .expect("root surface should be in the active scene")
}

fn stack_index_of_root_with_size(
    surfaces: &[RenderableSurfaceSnapshot],
    width: u32,
    height: u32,
) -> usize {
    surfaces
        .iter()
        .find(|surface| {
            surface.parent_surface_id.is_none()
                && (surface.width, surface.height) == (width, height)
        })
        .and_then(|surface| surface.active_scene_index)
        .unwrap_or_else(|| {
            panic!("root {width}x{height} should be in the active scene: {surfaces:?}")
        })
}

/// Connection, surface and layer surface kept alive for a mapped layer test surface.
type LayerSurfaceHandles = (
    Connection,
    client_wl_surface::WlSurface,
    client_zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
);

/// Sets up a normal window at a non-output rect with a Top panel and an
/// Overlay surface mapped above it, and settles the presentation baseline.
fn mode_raise_fixture(
    socket_path: &PathBuf,
    commands: &Sender<ServerCommand>,
) -> (
    RegistryTestState,
    u32,
    LayerSurfaceHandles,
    LayerSurfaceHandles,
) {
    let state = create_buffered_toplevel_then_window_commands(
        socket_path,
        commands,
        &[
            ServerCommand::CancelFocusedPresentationTransition,
            ServerCommand::DropFocusedToplevelVisualGeometry,
            ServerCommand::SetFocusedRootVisualGeometry {
                placement: SurfacePlacement::absolute_root_at(640, 320),
                width: 800,
                height: 600,
            },
            ServerCommand::PublishTestPresentationAt {
                frame_id: 1,
                at: crate::presentation_animation::AnimationTime::from_nanos(u64::MAX),
            },
        ],
    )
    .unwrap();
    let root_surface_id = capture_renderable_surface_snapshot(commands)
        .into_iter()
        .find(|surface| surface.parent_surface_id.is_none())
        .expect("window root should remain renderable")
        .surface_id;
    let panel = map_exclusive_top_panel(socket_path);
    let overlay = map_overlay_layer_surface(socket_path);
    wait_for_server_commands(commands);
    let surfaces = capture_renderable_surface_snapshot(commands);
    let window_index = stack_index_of_root(&surfaces, root_surface_id);
    let top_index = stack_index_of_root_with_size(&surfaces, 1280, 32);
    let overlay_index = stack_index_of_root_with_size(&surfaces, 100, 100);
    assert!(
        window_index < top_index && top_index < overlay_index,
        "a normal window must stack below the Top panel and Overlay: {surfaces:?}"
    );
    (state, root_surface_id, (panel.0, panel.2, panel.3), overlay)
}

fn assert_window_raised_above_top_and_below_overlay(
    commands: &Sender<ServerCommand>,
    root_surface_id: u32,
    context: &str,
) {
    let surfaces = capture_renderable_surface_snapshot(commands);
    let window_index = stack_index_of_root(&surfaces, root_surface_id);
    let top_index = stack_index_of_root_with_size(&surfaces, 1280, 32);
    let overlay_index = stack_index_of_root_with_size(&surfaces, 100, 100);
    assert!(
        top_index < window_index && window_index < overlay_index,
        "{context}: the window must stack above the Top panel and below Overlay: {surfaces:?}"
    );
}

fn assert_window_below_top(commands: &Sender<ServerCommand>, root_surface_id: u32, context: &str) {
    let surfaces = capture_renderable_surface_snapshot(commands);
    let window_index = stack_index_of_root(&surfaces, root_surface_id);
    let top_index = stack_index_of_root_with_size(&surfaces, 1280, 32);
    assert!(
        window_index < top_index,
        "{context}: the window must return below the Top panel: {surfaces:?}"
    );
}

#[test]
fn fullscreen_enter_raises_window_above_top_panel_and_below_overlay() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let (_state, root_surface_id, _panel, _overlay) = mode_raise_fixture(&socket_path, &commands);
    commands
        .send(ServerCommand::ToggleFullscreenFocused)
        .unwrap();
    wait_for_server_commands(&commands);
    assert!(
        capture_presentation_transition_start(&commands, root_surface_id).is_some(),
        "fullscreen enter animation should be in flight"
    );
    assert_window_raised_above_top_and_below_overlay(
        &commands,
        root_surface_id,
        "during fullscreen enter",
    );

    commands
        .send(ServerCommand::PublishTestPresentationAt {
            frame_id: 2,
            at: crate::presentation_animation::AnimationTime::from_nanos(u64::MAX),
        })
        .unwrap();
    wait_for_server_commands(&commands);
    assert_window_raised_above_top_and_below_overlay(
        &commands,
        root_surface_id,
        "after fullscreen enter settles",
    );
    let _server = stop_controllable_test_server(commands, server_thread);
}

#[test]
fn fullscreen_exit_keeps_window_above_top_panel_until_its_animation_settles() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let (_state, root_surface_id, _panel, _overlay) = mode_raise_fixture(&socket_path, &commands);
    commands
        .send(ServerCommand::ToggleFullscreenFocused)
        .unwrap();
    commands
        .send(ServerCommand::PublishTestPresentationAt {
            frame_id: 2,
            at: crate::presentation_animation::AnimationTime::from_nanos(u64::MAX),
        })
        .unwrap();
    wait_for_server_commands(&commands);
    commands
        .send(ServerCommand::ToggleFullscreenFocused)
        .unwrap();
    wait_for_server_commands(&commands);
    assert!(
        capture_presentation_transition_start(&commands, root_surface_id).is_some(),
        "fullscreen exit animation should be in flight"
    );
    assert_window_raised_above_top_and_below_overlay(
        &commands,
        root_surface_id,
        "during fullscreen exit",
    );

    commands
        .send(ServerCommand::PublishTestPresentationAt {
            frame_id: 3,
            at: crate::presentation_animation::AnimationTime::from_nanos(u64::MAX),
        })
        .unwrap();
    wait_for_server_commands(&commands);
    assert_window_below_top(&commands, root_surface_id, "after fullscreen exit settles");
    let _server = stop_controllable_test_server(commands, server_thread);
}

#[test]
fn maximize_enter_raises_window_above_top_panel_until_its_animation_settles() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let (_state, root_surface_id, _panel, _overlay) = mode_raise_fixture(&socket_path, &commands);
    commands.send(ServerCommand::ToggleMaximizeFocused).unwrap();
    wait_for_server_commands(&commands);
    assert!(
        capture_presentation_transition_start(&commands, root_surface_id).is_some(),
        "maximize enter animation should be in flight"
    );
    let surfaces = capture_renderable_surface_snapshot(&commands);
    let window_index = stack_index_of_root(&surfaces, root_surface_id);
    let top_index = stack_index_of_root_with_size(&surfaces, 1280, 32);
    assert!(
        top_index < window_index,
        "during maximize enter the window must stack above the Top panel: {surfaces:?}"
    );

    commands
        .send(ServerCommand::PublishTestPresentationAt {
            frame_id: 2,
            at: crate::presentation_animation::AnimationTime::from_nanos(u64::MAX),
        })
        .unwrap();
    wait_for_server_commands(&commands);
    assert_window_below_top(&commands, root_surface_id, "after maximize enter settles");
    let _server = stop_controllable_test_server(commands, server_thread);
}

#[test]
fn window_drag_moves_root_surface_without_moving_children_independently() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    create_client_toplevel_with_positioned_subsurface_buffer(&socket_path).unwrap();
    wait_for_server_commands(&commands);
    commands
        .send(ServerCommand::BeginMove {
            x: f64::from(render::FIRST_SURFACE_OFFSET.0) + 1.0,
            y: f64::from(render::FIRST_SURFACE_OFFSET.1) + 1.0,
        })
        .unwrap();
    commands
        .send(ServerCommand::UpdateInteraction {
            x: f64::from(render::FIRST_SURFACE_OFFSET.0) + 33.0,
            y: f64::from(render::FIRST_SURFACE_OFFSET.1) + 25.0,
        })
        .unwrap();
    commands.send(ServerCommand::EndInteraction).unwrap();
    wait_for_server_commands(&commands);
    assert_eq!(
        capture_render_generation_cause(&commands),
        RenderGenerationCause::CursorState
    );
    let server = stop_controllable_test_server(commands, server_thread);

    let origins = render::surface_origins(server.renderable_surfaces());
    assert_eq!(
        server.render_generation_cause(),
        RenderGenerationCause::CursorState
    );
    let parent_index = server
        .renderable_surfaces()
        .iter()
        .position(|surface| surface.width == 2 && surface.height == 2)
        .expect("parent toplevel should remain renderable");
    let child_index = server
        .renderable_surfaces()
        .iter()
        .position(|surface| surface.width == 1 && surface.height == 1)
        .expect("child subsurface should remain renderable");

    assert_eq!(origins[parent_index], (104, 96));
    assert_eq!(origins[child_index], (114, 108));
}

#[test]
fn wayland_client_receives_resize_configure_for_focused_window() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state =
        create_configured_client_toplevel_then_resize_focused(&socket_path, &commands, 960, 640);
    let _server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    assert_eq!(state.toplevel_width, 960);
    assert_eq!(state.toplevel_height, 640);
}

#[test]
fn window_minimize_hides_focused_toplevel_until_restored() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    create_client_toplevel_with_sized_shm_buffer(&socket_path, 300, 200).unwrap();
    wait_for_server_commands(&commands);
    commands.send(ServerCommand::MinimizeFocused).unwrap();
    wait_for_server_commands(&commands);
    commands.send(ServerCommand::RestoreNextMinimized).unwrap();
    wait_for_server_commands(&commands);
    let server = stop_controllable_test_server(commands, server_thread);

    assert_eq!(server.renderable_surfaces().len(), 1);
    assert_eq!(server.renderable_surfaces()[0].width, 300);
    assert_eq!(server.renderable_surfaces()[0].height, 200);
}

#[test]
fn minimized_toplevel_stays_hidden_when_client_commits_new_buffer() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let mut client = LiveTestClient::connect(&socket_path).unwrap();
    let surface = client
        .create_toplevel_surface("oblivion.minimize-commit-test", 300, 200)
        .unwrap();
    wait_for_server_commands(&commands);
    assert_eq!(capture_renderable_surface_count(&commands), 1);

    commands.send(ServerCommand::MinimizeFocused).unwrap();
    wait_for_server_commands(&commands);
    assert_eq!(capture_renderable_surface_count(&commands), 0);

    client.commit_surface(&surface, 320, 220).unwrap();
    wait_for_server_commands(&commands);
    assert_eq!(capture_renderable_surface_count(&commands), 0);

    commands.send(ServerCommand::RestoreNextMinimized).unwrap();
    wait_for_server_commands(&commands);
    let server = stop_controllable_test_server(commands, server_thread);

    assert_eq!(server.renderable_surfaces().len(), 1);
    assert_eq!(server.renderable_surfaces()[0].width, 320);
    assert_eq!(server.renderable_surfaces()[0].height, 220);
}

#[test]
fn window_maximize_configures_focused_toplevel_and_restores_geometry() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_buffered_toplevel_then_toggle_maximize(&socket_path, &commands).unwrap();
    let _server = stop_controllable_test_server(commands, server_thread);

    assert_eq!(state.toplevel_width, 1280);
    assert_eq!(state.toplevel_height, 800);
    assert!(state.toplevel_has_state(client_xdg_toplevel::State::Maximized));
}

#[test]
fn window_maximize_uses_current_output_size() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    commands
        .send(ServerCommand::SetOutputSize {
            width: 1600,
            height: 900,
        })
        .unwrap();
    wait_for_server_commands(&commands);
    let state = create_buffered_toplevel_then_toggle_maximize(&socket_path, &commands).unwrap();
    let _server = stop_controllable_test_server(commands, server_thread);

    assert_eq!(state.toplevel_width, 1600);
    assert_eq!(state.toplevel_height, 900);
    assert!(state.toplevel_has_state(client_xdg_toplevel::State::Maximized));
}

#[test]
fn maximized_uses_reserved_usable_geometry() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);
    let _panel = map_exclusive_top_panel(&socket_path);

    let state = create_buffered_toplevel_then_toggle_maximize(&socket_path, &commands).unwrap();
    let _server = stop_controllable_test_server(commands, server_thread);

    assert_eq!(state.toplevel_width, 1280);
    assert_eq!(state.toplevel_height, 768);
    assert!(state.toplevel_has_state(client_xdg_toplevel::State::Maximized));
    assert!(!state.toplevel_has_state(client_xdg_toplevel::State::Fullscreen));
}

#[test]
fn window_unmaximize_uses_root_only_implicit_geometry_when_no_explicit_geometry_exists() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);
    let connection = Connection::from_socket(UnixStream::connect(&socket_path).unwrap()).unwrap();
    let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
    let qh = queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ()).unwrap();
    let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ()).unwrap();
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
    let (surface, xdg_surface, _toplevel) =
        create_test_buffered_toplevel(&compositor, &wm_base, &shm, &qh, 300, 200).unwrap();
    surface.commit();
    connection.flush().unwrap();
    let mut client_state = RegistryTestState::default();
    queue.roundtrip(&mut client_state).unwrap();
    wait_for_server_commands(&commands);

    let root_surface_id = capture_renderable_surface_snapshot(&commands)
        .into_iter()
        .find(|surface| surface.parent_surface_id.is_none())
        .expect("mapped XDG root")
        .surface_id;
    let initial_normal =
        capture_root_window_geometry(&commands, root_surface_id).expect("initial normal frame");
    commands.send(ServerCommand::ToggleMaximizeFocused).unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut client_state).unwrap();
    let maximized =
        capture_root_window_geometry(&commands, root_surface_id).expect("maximized frame");
    assert_eq!((maximized.width, maximized.height), (1280, 800));
    assert_eq!(
        capture_root_restore_geometry(&commands, root_surface_id),
        Some(initial_normal),
        "root-only implicit XDG geometry is the shared restore-size authority"
    );

    commands.send(ServerCommand::ToggleMaximizeFocused).unwrap();
    wait_for_server_commands(&commands);
    queue.roundtrip(&mut client_state).unwrap();
    assert_eq!(
        (client_state.toplevel_width, client_state.toplevel_height),
        (300, 200)
    );
    assert_eq!(
        capture_root_window_geometry(&commands, root_surface_id),
        Some(initial_normal),
        "the known implicit geometry restores synchronously after ACK"
    );

    xdg_surface.set_window_geometry(10, 10, 520, 410);
    commit_test_buffered_surface(&surface, &shm, &qh, 540, 430).unwrap();
    connection.flush().unwrap();
    queue.roundtrip(&mut client_state).unwrap();
    wait_for_server_commands(&commands);
    let restored = capture_root_window_geometry(&commands, root_surface_id)
        .expect("client response must resolve normal frame");
    let _server = stop_controllable_test_server(commands, server_thread);

    assert_eq!((restored.width, restored.height), (520, 410));
    assert_eq!(restored.placement, initial_normal.placement);
    assert!(!client_state.toplevel_has_state(client_xdg_toplevel::State::Maximized));
}

#[test]
fn fullscreen_transition_starts_from_pre_mutation_geometry_when_visual_history_is_missing() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_buffered_toplevel_then_window_commands(
        &socket_path,
        &commands,
        &[
            ServerCommand::CancelFocusedPresentationTransition,
            ServerCommand::DropFocusedToplevelVisualGeometry,
            ServerCommand::SetFocusedRootVisualGeometry {
                placement: SurfacePlacement::absolute_root_at(640, 320),
                width: 800,
                height: 600,
            },
            ServerCommand::PublishTestPresentationAt {
                frame_id: 1,
                at: crate::presentation_animation::AnimationTime::from_nanos(u64::MAX),
            },
            ServerCommand::ToggleFullscreenFocused,
        ],
    )
    .unwrap();
    let root_surface_id = capture_renderable_surface_snapshot(&commands)
        .into_iter()
        .find(|surface| surface.parent_surface_id.is_none())
        .expect("fullscreen root should remain renderable")
        .surface_id;
    let target = capture_root_window_geometry(&commands, root_surface_id)
        .expect("fullscreen target geometry should be installed");
    let start = capture_presentation_transition_start(&commands, root_surface_id)
        .expect("fullscreen transition should be active");
    let _server = stop_controllable_test_server(commands, server_thread);

    assert!(state.toplevel_has_state(client_xdg_toplevel::State::Fullscreen));
    assert_eq!(
        start.rect,
        PresentationRect::new(640.0, 320.0, 800.0, 600.0).expect("source rect")
    );
    assert_ne!(start.rect.x(), 0.0);
    assert_ne!(start.rect.y(), 0.0);
    assert_eq!(target.placement.local_x, 0);
    assert_eq!(target.placement.local_y, 0);
    assert_eq!((target.width, target.height), (1280, 800));
}

#[test]
fn maximize_transition_starts_from_pre_mutation_geometry_when_visual_history_is_missing() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_buffered_toplevel_then_window_commands(
        &socket_path,
        &commands,
        &[
            ServerCommand::CancelFocusedPresentationTransition,
            ServerCommand::DropFocusedToplevelVisualGeometry,
            ServerCommand::SetFocusedRootVisualGeometry {
                placement: SurfacePlacement::absolute_root_at(640, 320),
                width: 800,
                height: 600,
            },
            ServerCommand::PublishTestPresentationAt {
                frame_id: 1,
                at: crate::presentation_animation::AnimationTime::from_nanos(u64::MAX),
            },
            ServerCommand::ToggleMaximizeFocused,
        ],
    )
    .unwrap();
    let root_surface_id = capture_renderable_surface_snapshot(&commands)
        .into_iter()
        .find(|surface| surface.parent_surface_id.is_none())
        .expect("maximized root should remain renderable")
        .surface_id;
    let start = capture_presentation_transition_start(&commands, root_surface_id)
        .expect("maximize transition should be active");
    let _server = stop_controllable_test_server(commands, server_thread);

    assert!(state.toplevel_has_state(client_xdg_toplevel::State::Maximized));
    assert_eq!(
        start.rect,
        PresentationRect::new(640.0, 320.0, 800.0, 600.0).expect("source rect")
    );
}

#[test]
fn restore_transition_starts_from_previous_mode_geometry_when_visual_history_is_missing() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_buffered_toplevel_then_window_commands(
        &socket_path,
        &commands,
        &[
            ServerCommand::DropFocusedToplevelVisualGeometry,
            ServerCommand::SetFocusedRootVisualGeometry {
                placement: SurfacePlacement::absolute_root_at(640, 320),
                width: 800,
                height: 600,
            },
            ServerCommand::PublishTestPresentationAt {
                frame_id: 1,
                at: crate::presentation_animation::AnimationTime::from_nanos(u64::MAX),
            },
            ServerCommand::ToggleMaximizeFocused,
            ServerCommand::PublishTestPresentationAt {
                frame_id: 2,
                at: crate::presentation_animation::AnimationTime::from_nanos(u64::MAX),
            },
            ServerCommand::DropFocusedToplevelVisualGeometry,
            ServerCommand::SetFocusedRootVisualGeometry {
                placement: SurfacePlacement::absolute_root_at(0, 0),
                width: 1280,
                height: 800,
            },
            ServerCommand::CancelFocusedPresentationTransition,
            ServerCommand::ToggleMaximizeFocused,
        ],
    )
    .unwrap();
    let root_surface_id = capture_renderable_surface_snapshot(&commands)
        .into_iter()
        .find(|surface| surface.parent_surface_id.is_none())
        .expect("restored root should remain renderable")
        .surface_id;
    let start = capture_presentation_transition_start(&commands, root_surface_id)
        .expect("restore transition should be active");
    let _server = stop_controllable_test_server(commands, server_thread);

    assert!(!state.toplevel_has_state(client_xdg_toplevel::State::Maximized));
    assert_eq!(
        start.rect,
        PresentationRect::new(0.0, 0.0, 1280.0, 800.0).expect("maximized source rect")
    );
}

#[test]
fn window_maximize_entry_uses_the_kde_policy_curve_through_real_state() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_buffered_toplevel_then_window_commands(
        &socket_path,
        &commands,
        &[
            ServerCommand::CancelFocusedPresentationTransition,
            ServerCommand::PublishTestPresentationAt {
                frame_id: 1,
                at: crate::presentation_animation::AnimationTime::from_nanos(u64::MAX),
            },
            ServerCommand::ToggleMaximizeFocused,
        ],
    )
    .unwrap();
    let curve = capture_presentation_transition_curve(&commands);
    let _server = stop_controllable_test_server(commands, server_thread);

    assert!(state.toplevel_has_state(client_xdg_toplevel::State::Maximized));
    assert_eq!(
        curve,
        Some(
            PresentationAnimationPolicy::eased()
                .curve_for(PresentationAnimationKind::MaximizeEnter,)
        )
    );
}

#[test]
fn window_maximize_exit_uses_the_kde_policy_curve_through_real_state() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_buffered_toplevel_then_window_commands(
        &socket_path,
        &commands,
        &[
            ServerCommand::CancelFocusedPresentationTransition,
            ServerCommand::PublishTestPresentationAt {
                frame_id: 1,
                at: crate::presentation_animation::AnimationTime::from_nanos(u64::MAX),
            },
            ServerCommand::ToggleMaximizeFocused,
            ServerCommand::PublishTestPresentationAt {
                frame_id: 2,
                at: crate::presentation_animation::AnimationTime::from_nanos(u64::MAX),
            },
            ServerCommand::ToggleMaximizeFocused,
        ],
    )
    .unwrap();
    let curve = capture_presentation_transition_curve(&commands);
    let _server = stop_controllable_test_server(commands, server_thread);

    assert!(!state.toplevel_has_state(client_xdg_toplevel::State::Maximized));
    assert_eq!(
        curve,
        Some(
            PresentationAnimationPolicy::eased()
                .curve_for(PresentationAnimationKind::MaximizeExit,)
        )
    );
}

#[test]
fn window_fullscreen_configures_focused_toplevel_and_uses_the_kde_policy_curve() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_buffered_toplevel_then_toggle_fullscreen(&socket_path, &commands).unwrap();
    let curve = capture_presentation_transition_curve(&commands);
    let _server = stop_controllable_test_server(commands, server_thread);

    assert_eq!(state.toplevel_width, 1280);
    assert_eq!(state.toplevel_height, 800);
    assert!(state.toplevel_has_state(client_xdg_toplevel::State::Fullscreen));
    assert_eq!(
        curve,
        Some(
            PresentationAnimationPolicy::eased()
                .curve_for(PresentationAnimationKind::FullscreenEnter,)
        )
    );
}

#[test]
fn window_fullscreen_exit_uses_the_kde_policy_curve_through_real_state() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_buffered_toplevel_then_window_commands(
        &socket_path,
        &commands,
        &[
            ServerCommand::PublishTestPresentationAt {
                frame_id: 1,
                at: crate::presentation_animation::AnimationTime::from_nanos(u64::MAX),
            },
            ServerCommand::ToggleFullscreenFocused,
            ServerCommand::PublishTestPresentationAt {
                frame_id: 2,
                at: crate::presentation_animation::AnimationTime::from_nanos(u64::MAX),
            },
            ServerCommand::ToggleFullscreenFocused,
        ],
    )
    .unwrap();
    let curve = capture_presentation_transition_curve(&commands);
    let _server = stop_controllable_test_server(commands, server_thread);

    assert!(!state.toplevel_has_state(client_xdg_toplevel::State::Fullscreen));
    assert_eq!(
        curve,
        Some(
            PresentationAnimationPolicy::eased()
                .curve_for(PresentationAnimationKind::FullscreenExit,)
        )
    );
}

#[test]
fn fullscreen_ignores_layer_shell_exclusive_zone_for_main_geometry() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);
    let _panel = map_exclusive_top_panel(&socket_path);

    let state = create_buffered_toplevel_then_toggle_fullscreen(&socket_path, &commands).unwrap();
    let _server = stop_controllable_test_server(commands, server_thread);

    assert_eq!(state.toplevel_width, 1280);
    assert_eq!(state.toplevel_height, 800);
    assert!(state.toplevel_has_state(client_xdg_toplevel::State::Fullscreen));
    assert!(!state.toplevel_has_state(client_xdg_toplevel::State::Maximized));
}

#[test]
fn fullscreen_later_root_uses_absolute_output_origin() {
    let socket_name = unique_socket_name();
    let mut server = OwnCompositorServer::bind(&socket_name).unwrap();
    keep_fullscreen_in_workspace(&mut server);
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let (state, surface_ids) = create_three_buffered_toplevels_then_toggle_mode(
        &socket_path,
        &commands,
        ServerCommand::ToggleFullscreenFocused,
        false,
    )
    .unwrap();
    let snapshots = capture_renderable_surface_snapshot(&commands);
    let fullscreen = snapshots
        .iter()
        .find(|surface| surface.surface_id == surface_ids[2])
        .expect("fullscreen root should be renderable");
    let role = capture_xdg_role_snapshot(&commands, surface_ids[2]);
    let _server = stop_controllable_test_server(commands, server_thread);

    assert!(state.toplevel_has_state(client_xdg_toplevel::State::Fullscreen));
    assert_eq!((fullscreen.origin_x, fullscreen.origin_y), (0, 0));
    assert_eq!((fullscreen.width, fullscreen.height), (1280, 800));
    assert_eq!(
        role.placement.expect("fullscreen placement").root_mode,
        RootPlacementMode::Absolute
    );
}

#[test]
fn fullscreen_origin_is_independent_of_raise_and_focus_order() {
    let socket_name = unique_socket_name();
    let mut server = OwnCompositorServer::bind(&socket_name).unwrap();
    keep_fullscreen_in_workspace(&mut server);
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let (state, surface_ids) = create_three_buffered_toplevels_then_toggle_mode(
        &socket_path,
        &commands,
        ServerCommand::ToggleFullscreenFocused,
        true,
    )
    .unwrap();
    let snapshots = capture_renderable_surface_snapshot(&commands);
    let fullscreen = snapshots
        .iter()
        .find(|surface| surface.surface_id == surface_ids[2])
        .expect("fullscreen root should be renderable");
    let _server = stop_controllable_test_server(commands, server_thread);

    assert!(state.toplevel_has_state(client_xdg_toplevel::State::Fullscreen));
    assert_eq!((fullscreen.origin_x, fullscreen.origin_y), (0, 0));
}

#[test]
fn special_workspace_visibility_controls_fullscreen_composition() {
    let socket_name = unique_socket_name();
    let mut server = OwnCompositorServer::bind(&socket_name).unwrap();
    keep_fullscreen_in_workspace(&mut server);
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let (_state, surface_ids) = create_three_buffered_toplevels_then_toggle_mode(
        &socket_path,
        &commands,
        ServerCommand::ToggleFullscreenFocused,
        false,
    )
    .unwrap();
    let (_panel_connection, _panel_queue, _panel_surface, _panel) =
        map_exclusive_top_panel(&socket_path);

    focus_root_window(&commands, surface_ids[1]);
    commands
        .send(ServerCommand::MoveFocusedWindowToOrFromSpecialWorkspace(
            crate::wm::SpecialWorkspaceId::DEFAULT,
        ))
        .unwrap();
    wait_for_server_commands(&commands);
    commands
        .send(ServerCommand::PublishTestPresentationAt {
            frame_id: 1,
            at: AnimationTime::from_nanos(u64::MAX),
        })
        .unwrap();
    wait_for_server_commands(&commands);

    let hidden_metrics = capture_fullscreen_render_plan_metrics(&commands);
    let hidden_native_ids = capture_native_frame_surface_ids(&commands);
    assert_eq!(hidden_metrics.owner_root_surface_id, Some(surface_ids[2]));
    assert!(hidden_metrics.fullscreen_composition_active);
    assert!(!hidden_metrics.solitary_tree_active);
    assert!(hidden_native_ids.contains(&surface_ids[0]));
    assert!(hidden_native_ids.contains(&surface_ids[2]));
    assert!(!hidden_native_ids.contains(&surface_ids[1]));

    commands
        .send(ServerCommand::SetPointerHitInstrumentationEnabled(true))
        .unwrap();
    wait_for_server_commands(&commands);
    let pointer_hits_before_open = capture_pointer_input_metrics(&commands).pointer_scene_hit_calls;
    let configure_serial_before_open = capture_configure_serial(&commands);
    commands
        .send(ServerCommand::ToggleSpecialWorkspace(
            crate::wm::SpecialWorkspaceId::DEFAULT,
        ))
        .unwrap();
    wait_for_server_commands(&commands);

    let opened_metrics = capture_fullscreen_render_plan_metrics(&commands);
    let opened_native_ids = capture_native_frame_surface_ids(&commands);
    assert_eq!(opened_metrics.owner_root_surface_id, Some(surface_ids[2]));
    assert!(opened_metrics.fullscreen_composition_active);
    assert!(!opened_metrics.solitary_tree_active);
    // A special-workspace application is content of its own.
    assert!(!opened_metrics.cadence_owner_active);
    assert!(opened_native_ids.contains(&surface_ids[0]));
    assert!(opened_native_ids.contains(&surface_ids[1]));
    assert!(opened_native_ids.contains(&surface_ids[2]));
    assert_eq!(opened_metrics.fullscreen_allowed_application_roots, 1);
    assert_eq!(opened_metrics.fullscreen_culled_application_roots, 0);
    assert_eq!(opened_metrics.fullscreen_culled_layer_roots, 1);
    // The shown special window takes focus; the pointer resting over the
    // fullscreen window behind the special must not pull focus back to it.
    assert_ne!(
        capture_configure_serial(&commands),
        configure_serial_before_open
    );
    {
        let (reply, receiver) = std::sync::mpsc::channel();
        commands
            .send(ServerCommand::CaptureFocusedSurfaceId(reply))
            .unwrap();
        assert_eq!(receiver.recv().unwrap(), Some(surface_ids[1]));
    }
    assert_eq!(
        capture_pointer_input_metrics(&commands).pointer_scene_hit_calls,
        pointer_hits_before_open + 1
    );
    assert!(capture_direct_scanout_candidate(&commands).is_err());

    let pointer_hits_before_close =
        capture_pointer_input_metrics(&commands).pointer_scene_hit_calls;
    commands
        .send(ServerCommand::ToggleSpecialWorkspace(
            crate::wm::SpecialWorkspaceId::DEFAULT,
        ))
        .unwrap();
    wait_for_server_commands(&commands);
    let closed_metrics = capture_fullscreen_render_plan_metrics(&commands);
    assert!(closed_metrics.fullscreen_composition_active);
    // The window behind the translucent owner is an underlay: the owner is
    // not the only content.
    assert!(!closed_metrics.solitary_tree_active);
    assert!(!closed_metrics.cadence_owner_active);
    let closed_native_ids = capture_native_frame_surface_ids(&commands);
    assert!(closed_native_ids.contains(&surface_ids[0]));
    assert!(closed_native_ids.contains(&surface_ids[2]));
    assert_eq!(capture_focused_surface_id(&commands), Some(surface_ids[2]));
    assert_eq!(
        capture_pointer_input_metrics(&commands).pointer_scene_hit_calls,
        pointer_hits_before_close + 1
    );

    let _server = stop_controllable_test_server(commands, server_thread);
}

#[test]
fn fullscreen_hides_top_shell_in_each_workspace() {
    let socket_name = unique_socket_name();
    let mut server = OwnCompositorServer::bind(&socket_name).unwrap();
    keep_fullscreen_in_workspace(&mut server);
    let mut animations = server.state.animation_control.configuration().clone();
    animations.overrides.insert(
        crate::animation_control::AnimationSlot::WorkspaceSwitch,
        crate::animation_control::AnimationEffect::None,
    );
    server
        .state
        .set_animation_configuration(animations)
        .unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);
    let (_panel_connection, _panel_queue, _panel_surface, _panel) =
        map_exclusive_top_panel(&socket_path);
    let panel = capture_renderable_surface_snapshot(&commands)[0].surface_id;
    let enter_fullscreen = || {
        create_buffered_toplevel_then_shortcut_fullscreen_with_committed_geometry(
            &socket_path,
            &commands,
        )
        .unwrap();
        let focused = capture_focused_surface_id(&commands).unwrap();
        assert_ne!(focused, panel);
        focused
    };
    let switch = |workspace| {
        commands
            .send(ServerCommand::ActivateWorkspace { workspace })
            .unwrap();
        commands
            .send(ServerCommand::PublishTestPresentationAt {
                frame_id: 1,
                at: AnimationTime::from_nanos(u64::MAX),
            })
            .unwrap();
        wait_for_server_commands(&commands);
    };
    let first_workspace = 1;
    let second_workspace = 2;
    let first = enter_fullscreen();
    switch(second_workspace);
    let second = enter_fullscreen();
    for (workspace, owner) in [(first_workspace, first), (second_workspace, second)] {
        switch(workspace);
        let metrics = capture_fullscreen_render_plan_metrics(&commands);
        assert_eq!(metrics.owner_root_surface_id, Some(owner));
        assert!(metrics.fullscreen_composition_active, "{metrics:?}");
        let visible = capture_native_frame_surface_ids(&commands);
        assert!(visible.contains(&owner));
        assert!(!visible.contains(&panel));
    }
    let _server = stop_controllable_test_server(commands, server_thread);
}

#[test]
fn dedicated_fullscreen_workspace_returns_window_to_its_origin() {
    use crate::wm::WorkspaceId;

    let socket_name = unique_socket_name();
    let mut server = OwnCompositorServer::bind(&socket_name).unwrap();
    let set_enabled = |server: &mut OwnCompositorServer, enabled: bool| {
        let mut configuration = server.state.animation_control.configuration().clone();
        configuration.fullscreen_workspace = enabled;
        server
            .state
            .animation_control
            .apply_configuration(configuration);
    };
    assert!(
        server
            .state
            .animation_control
            .configuration()
            .fullscreen_workspace,
        "dedicated fullscreen workspaces are on by default"
    );
    let primary = server.state.native_output_id().unwrap();
    let secondary = server
        .add_logical_output("SECONDARY", (1280, 0), (1280, 720), 1.0, 60)
        .unwrap();
    let origin = WorkspaceId::new(2).unwrap();
    server.activate_workspace(origin);
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);
    let enter_fullscreen = || {
        create_buffered_toplevel_then_shortcut_fullscreen_with_committed_geometry(
            &socket_path,
            &commands,
        )
        .unwrap();
        capture_focused_surface_id(&commands).unwrap()
    };
    // A window alone on its desktop goes fullscreen in place; this one stays
    // behind so the fullscreen windows get their own Spaces.
    create_buffered_background_toplevel(&socket_path, &commands).unwrap();
    let first = enter_fullscreen();
    commands
        .send(ServerCommand::ActivateWorkspace {
            workspace: origin.get(),
        })
        .unwrap();
    wait_for_server_commands(&commands);
    let second = enter_fullscreen();
    let mut server = stop_controllable_test_server(commands, server_thread);
    let first_space = server
        .state
        .regular_workspace_for_presentation_owner(first)
        .unwrap();
    let second_space = server.state.active_workspace();
    assert_ne!(first_space, origin);
    assert_ne!(second_space, origin);
    assert_ne!(first_space, second_space);
    assert_eq!(
        server.state.workspace_manager.workspace_output(first_space),
        Some(secondary)
    );
    assert_eq!(
        server
            .state
            .workspace_manager
            .workspace_output(second_space),
        Some(secondary)
    );
    assert_eq!(
        server
            .state
            .regular_workspace_for_presentation_owner(second),
        Some(second_space)
    );
    let listed = server.state.workspace_protocol_snapshot();
    assert!(!listed.workspaces[1].hidden, "the origin stays in Spaces");

    set_enabled(&mut server, false);
    assert!(server.toggle_fullscreen_focused_window());
    assert_eq!(server.state.active_workspace(), origin);
    assert_eq!(
        server
            .state
            .regular_workspace_for_presentation_owner(second),
        Some(origin)
    );
    let listed = server.state.workspace_protocol_snapshot();
    assert!(
        listed
            .workspaces
            .iter()
            .any(|item| { item.id == format!("typhon.workspace.{second_space}") && item.hidden })
    );

    assert!(server.toggle_fullscreen_focused_window());
    assert_eq!(server.state.active_workspace(), origin);
    assert!(server.activate_workspace(first_space).is_changed());
    server.state.unregister_toplevel_surface(first);
    assert_eq!(server.state.active_workspace(), origin);
    assert!(server.state.fullscreen_workspaces.is_empty());
    assert_eq!(
        server.state.workspace_manager.workspace_output(first_space),
        Some(primary)
    );
    assert_eq!(
        server
            .state
            .workspace_manager
            .workspace_output(second_space),
        Some(primary)
    );
}

#[test]
fn fullscreen_presentation_ignores_restacked_application_and_top_shell() {
    let socket_name = unique_socket_name();
    let mut server = OwnCompositorServer::bind(&socket_name).unwrap();
    keep_fullscreen_in_workspace(&mut server);
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let (_state, surface_ids) = create_three_buffered_toplevels_then_toggle_mode(
        &socket_path,
        &commands,
        ServerCommand::ToggleFullscreenFocused,
        false,
    )
    .unwrap();
    let (_panel_connection, _panel_queue, _panel_surface, _panel) =
        map_exclusive_top_panel(&socket_path);
    let panel_surface_id = capture_renderable_surface_snapshot(&commands)
        .into_iter()
        .find(|surface| {
            surface.parent_surface_id.is_none() && surface.width == 1280 && surface.height == 32
        })
        .expect("Top shell surface should be renderable")
        .surface_id;
    raise_root_window(&commands, surface_ids[1]);
    commands
        .send(ServerCommand::PublishTestPresentationAt {
            frame_id: 1,
            at: AnimationTime::from_nanos(u64::MAX),
        })
        .unwrap();
    wait_for_server_commands(&commands);

    let metrics = capture_fullscreen_render_plan_metrics(&commands);
    let presented = capture_native_frame_surface_ids(&commands);
    assert!(
        capture_renderable_surface_snapshot(&commands)
            .iter()
            .any(|surface| surface.surface_id == panel_surface_id)
    );
    assert_eq!(metrics.owner_root_surface_id, Some(surface_ids[2]));
    assert!(metrics.fullscreen_composition_active);
    assert!(!metrics.solitary_tree_active);
    // The fullscreen owner family stacks above every ordinary window, so the
    // raised application stays below the owner. It is then an underlay of the
    // unproven owner, like the unraised application, rather than culled. The
    // Top panel also stacks below the owner but a settled fullscreen hides it.
    let stacked = capture_renderable_surface_snapshot(&commands);
    let stack_index = |id: u32| {
        stacked
            .iter()
            .find(|surface| surface.surface_id == id)
            .and_then(|surface| surface.active_scene_index)
            .expect("root should be in the active scene")
    };
    assert!(stack_index(surface_ids[1]) < stack_index(surface_ids[2]));
    assert!(stack_index(panel_surface_id) < stack_index(surface_ids[2]));
    assert!(presented.contains(&surface_ids[0]));
    assert!(presented.contains(&surface_ids[1]));
    assert!(presented.contains(&surface_ids[2]));
    assert!(!presented.contains(&panel_surface_id));
    commands
        .send(ServerCommand::PointerMotion { x: 100.0, y: 16.0 })
        .unwrap();
    wait_for_server_commands(&commands);
    assert_eq!(
        capture_pointer_focus_surface_id(&commands),
        Some(surface_ids[2])
    );

    commands
        .send(ServerCommand::ToggleFullscreenFocused)
        .unwrap();
    wait_for_server_commands(&commands);
    let restored = capture_native_frame_surface_ids(&commands);
    assert!(restored.contains(&surface_ids[1]));
    assert!(restored.contains(&surface_ids[2]));
    assert!(restored.contains(&panel_surface_id));

    let _server = stop_controllable_test_server(commands, server_thread);
}

#[test]
fn focused_application_is_presented_above_existing_fullscreen_owner() {
    let socket_name = unique_socket_name();
    let mut server = OwnCompositorServer::bind(&socket_name).unwrap();
    keep_fullscreen_in_workspace(&mut server);
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);
    let (_, surfaces) = create_three_buffered_toplevels_then_toggle_mode(
        &socket_path,
        &commands,
        ServerCommand::ToggleFullscreenFocused,
        false,
    )
    .unwrap();
    let app = surfaces[1];
    let fullscreen = surfaces[2];

    focus_root_window(&commands, app);
    assert_eq!(capture_focused_surface_id(&commands), Some(app));
    let presented = capture_native_frame_surface_ids(&commands);
    assert!(
        presented.iter().position(|&id| id == app).unwrap()
            > presented.iter().position(|&id| id == fullscreen).unwrap()
    );

    focus_root_window(&commands, fullscreen);
    let presented = capture_native_frame_surface_ids(&commands);
    assert_eq!(presented.last(), Some(&fullscreen));
    assert_eq!(
        capture_fullscreen_render_plan_metrics(&commands).owner_root_surface_id,
        Some(fullscreen)
    );
    let _server = stop_controllable_test_server(commands, server_thread);
}

#[test]
fn newly_mapped_application_is_presented_above_fullscreen() {
    for dedicated in [false, true] {
        let socket_name = unique_socket_name();
        let mut server = OwnCompositorServer::bind(&socket_name).unwrap();
        if !dedicated {
            keep_fullscreen_in_workspace(&mut server);
        }
        let socket_path = runtime_socket_path(&socket_name);
        let (commands, server_thread) = spawn_controllable_test_server(server);
        create_buffered_background_toplevel(&socket_path, &commands).unwrap();
        let background = capture_focused_surface_id(&commands).unwrap();
        create_buffered_toplevel_then_shortcut_fullscreen_with_committed_geometry(
            &socket_path,
            &commands,
        )
        .unwrap();
        let fullscreen = capture_focused_surface_id(&commands).unwrap();
        assert_ne!(background, fullscreen);
        create_buffered_background_toplevel(&socket_path, &commands).unwrap();
        let app = capture_focused_surface_id(&commands).expect("new window focus");
        assert_ne!(app, fullscreen);
        assert_ne!(app, background);
        let presented = capture_native_frame_surface_ids(&commands);
        assert!(
            presented.iter().position(|&id| id == app).unwrap()
                > presented.iter().position(|&id| id == fullscreen).unwrap(),
            "dedicated={dedicated}, frame={presented:?}"
        );
        commands
            .send(ServerCommand::PublishTestPresentationAt {
                frame_id: 2,
                at: AnimationTime::from_nanos(u64::MAX),
            })
            .unwrap();
        wait_for_server_commands(&commands);
        // The small new app cannot cover the output corner. Merely moving
        // over the exposed fullscreen background must not bury it.
        commands
            .send(ServerCommand::PointerMotion {
                x: 1279.0,
                y: 799.0,
            })
            .unwrap();
        wait_for_server_commands(&commands);
        assert_eq!(
            capture_pointer_focus_surface_id(&commands),
            Some(fullscreen)
        );
        assert_eq!(capture_focused_surface_id(&commands), Some(app));
        commands
            .send(ServerCommand::PointerButton {
                button: 0x110,
                pressed: true,
            })
            .unwrap();
        commands
            .send(ServerCommand::PointerButton {
                button: 0x110,
                pressed: false,
            })
            .unwrap();
        wait_for_server_commands(&commands);
        assert_eq!(capture_focused_surface_id(&commands), Some(fullscreen));
        let _server = stop_controllable_test_server(commands, server_thread);
    }
}

#[test]
fn fullscreen_client_request_uses_absolute_output_origin() {
    let socket_name = unique_socket_name();
    let mut server = OwnCompositorServer::bind(&socket_name).unwrap();
    keep_fullscreen_in_workspace(&mut server);
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let (state, surface_ids) =
        create_three_buffered_toplevels_then_client_fullscreen(&socket_path, &commands).unwrap();
    let snapshots = capture_renderable_surface_snapshot(&commands);
    let fullscreen = snapshots
        .iter()
        .find(|surface| surface.surface_id == surface_ids[2])
        .expect("fullscreen root should be renderable");
    let _server = stop_controllable_test_server(commands, server_thread);

    assert!(state.toplevel_has_state(client_xdg_toplevel::State::Fullscreen));
    assert_eq!((fullscreen.origin_x, fullscreen.origin_y), (0, 0));
    assert_eq!((fullscreen.width, fullscreen.height), (1280, 800));
}

#[test]
fn fullscreen_csd_window_geometry_aligns_to_output() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_csd_toplevel_then_client_fullscreen(&socket_path, &commands).unwrap();
    let snapshots = capture_renderable_surface_snapshot(&commands);
    let root = snapshots
        .iter()
        .find(|surface| surface.parent_surface_id.is_none())
        .expect("fullscreen CSD root should be renderable");
    let geometry = capture_committed_window_geometry(&commands);
    let role = capture_xdg_role_snapshot(&commands, root.surface_id);
    let _server = stop_controllable_test_server(commands, server_thread);

    assert!(state.toplevel_has_state(client_xdg_toplevel::State::Fullscreen));
    assert_eq!((state.toplevel_width, state.toplevel_height), (1280, 800));
    assert_eq!(geometry, Some(XdgWindowGeometry::new(20, 20, 1280, 800)));
    assert_eq!((root.origin_x + 20, root.origin_y + 20), (0, 0));
    assert_eq!((root.width, root.height), (1320, 840));
    assert_eq!(
        role.placement.expect("fullscreen CSD placement").root_mode,
        RootPlacementMode::Absolute
    );
}

#[test]
fn unfullscreen_csd_clears_absolute_render_assignment() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let _state = create_csd_toplevel_then_client_fullscreen(&socket_path, &commands).unwrap();
    commands
        .send(ServerCommand::ToggleFullscreenFocused)
        .unwrap();
    wait_for_server_commands(&commands);
    let snapshots = capture_renderable_surface_snapshot(&commands);
    let root = snapshots
        .iter()
        .find(|surface| surface.parent_surface_id.is_none())
        .expect("restored CSD root should be renderable");
    let role = capture_xdg_role_snapshot(&commands, root.surface_id);
    let _server = stop_controllable_test_server(commands, server_thread);

    assert_eq!((root.origin_x, root.origin_y), initial_offset(-20, -20));
    assert_eq!(
        role.placement.unwrap_or_default().root_mode,
        RootPlacementMode::Absolute
    );
}

#[test]
fn maximized_later_root_uses_absolute_usable_output_origin() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let (state, surface_ids) = create_three_buffered_toplevels_then_toggle_mode(
        &socket_path,
        &commands,
        ServerCommand::ToggleMaximizeFocused,
        false,
    )
    .unwrap();
    let usable = capture_usable_output_geometry(&commands);
    let snapshots = capture_renderable_surface_snapshot(&commands);
    let maximized = snapshots
        .iter()
        .find(|surface| surface.surface_id == surface_ids[2])
        .expect("maximized root should be renderable");
    let role = capture_xdg_role_snapshot(&commands, surface_ids[2]);
    let _server = stop_controllable_test_server(commands, server_thread);

    assert!(state.toplevel_has_state(client_xdg_toplevel::State::Maximized));
    assert_eq!(
        (maximized.origin_x, maximized.origin_y),
        (usable.x as i32, usable.y as i32)
    );
    assert_eq!(
        (maximized.width, maximized.height),
        (usable.width as u32, usable.height as u32)
    );
    assert_eq!(
        role.placement.expect("maximized placement").root_mode,
        RootPlacementMode::Absolute
    );
}

#[test]
fn maximized_later_root_respects_reserved_usable_geometry_without_cascade() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);
    let _panel = map_exclusive_top_panel(&socket_path);

    let (state, surface_ids) = create_three_buffered_toplevels_then_toggle_mode(
        &socket_path,
        &commands,
        ServerCommand::ToggleMaximizeFocused,
        false,
    )
    .unwrap();
    let usable = capture_usable_output_geometry(&commands);
    let snapshots = capture_renderable_surface_snapshot(&commands);
    let maximized = snapshots
        .iter()
        .find(|surface| surface.surface_id == surface_ids[2])
        .expect("maximized root should be renderable");
    let _server = stop_controllable_test_server(commands, server_thread);

    assert!(state.toplevel_has_state(client_xdg_toplevel::State::Maximized));
    assert_eq!(
        (maximized.origin_x, maximized.origin_y),
        (usable.x as i32, usable.y as i32)
    );
    assert_eq!(
        (maximized.width, maximized.height),
        (usable.width as u32, usable.height as u32)
    );
}

#[test]
fn fullscreen_exact_cover_requires_absolute_zero_origin() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let _state = create_buffered_toplevel_then_shortcut_fullscreen_with_committed_geometry(
        &socket_path,
        &commands,
    )
    .unwrap();
    let exact = capture_fullscreen_presentation_eligibility(&commands);
    assert!(exact.exactly_covers_output);

    set_focused_root_visual_geometry(
        &commands,
        SurfacePlacement::root_at(
            -render::FIRST_SURFACE_OFFSET.0,
            -render::FIRST_SURFACE_OFFSET.1,
        ),
        1280,
        800,
    );
    assert!(!capture_fullscreen_presentation_eligibility(&commands).exactly_covers_output);

    set_focused_root_visual_geometry(
        &commands,
        SurfacePlacement::absolute_root_at(1, 0),
        1280,
        800,
    );
    assert!(!capture_fullscreen_presentation_eligibility(&commands).exactly_covers_output);

    set_focused_root_visual_geometry(
        &commands,
        SurfacePlacement::absolute_root_at(0, 0),
        1279,
        800,
    );
    let wrong_size = capture_fullscreen_presentation_eligibility(&commands);
    let _server = stop_controllable_test_server(commands, server_thread);

    assert!(!wrong_size.exactly_covers_output);
}

#[test]
fn unfullscreen_restores_exact_previous_floating_placement() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);
    let custom_x = 215;
    let custom_y = 137;

    let state = create_buffered_toplevel_then_window_commands(
        &socket_path,
        &commands,
        &[
            ServerCommand::BeginMove {
                x: f64::from(render::FIRST_SURFACE_OFFSET.0 + 1),
                y: f64::from(render::FIRST_SURFACE_OFFSET.1 + 1),
            },
            ServerCommand::UpdateInteraction {
                x: f64::from(render::FIRST_SURFACE_OFFSET.0 + custom_x + 1),
                y: f64::from(render::FIRST_SURFACE_OFFSET.1 + custom_y + 1),
            },
            ServerCommand::EndInteraction,
            ServerCommand::ToggleFullscreenFocused,
            ServerCommand::ToggleFullscreenFocused,
        ],
    )
    .unwrap();
    let snapshots = capture_renderable_surface_snapshot(&commands);
    let root = snapshots
        .iter()
        .find(|surface| surface.parent_surface_id.is_none())
        .expect("restored root should be renderable");
    let role = capture_xdg_role_snapshot(&commands, root.surface_id);
    let _server = stop_controllable_test_server(commands, server_thread);

    assert_eq!(
        (root.local_x, root.local_y),
        initial_offset(custom_x, custom_y)
    );
    assert_eq!((root.width, root.height), (300, 200));
    assert_eq!(
        role.placement.expect("restored placement").root_mode,
        RootPlacementMode::Absolute
    );
    assert!(!state.toplevel_has_state(client_xdg_toplevel::State::Fullscreen));
}

#[test]
fn unmaximize_restores_exact_previous_floating_placement() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);
    let custom_x = 215;
    let custom_y = 137;

    let state = create_buffered_toplevel_then_window_commands(
        &socket_path,
        &commands,
        &[
            ServerCommand::BeginMove {
                x: f64::from(render::FIRST_SURFACE_OFFSET.0 + 1),
                y: f64::from(render::FIRST_SURFACE_OFFSET.1 + 1),
            },
            ServerCommand::UpdateInteraction {
                x: f64::from(render::FIRST_SURFACE_OFFSET.0 + custom_x + 1),
                y: f64::from(render::FIRST_SURFACE_OFFSET.1 + custom_y + 1),
            },
            ServerCommand::EndInteraction,
            ServerCommand::ToggleMaximizeFocused,
            ServerCommand::ToggleMaximizeFocused,
        ],
    )
    .unwrap();
    let snapshots = capture_renderable_surface_snapshot(&commands);
    let root = snapshots
        .iter()
        .find(|surface| surface.parent_surface_id.is_none())
        .expect("restored root should be renderable");
    let role = capture_xdg_role_snapshot(&commands, root.surface_id);
    let _server = stop_controllable_test_server(commands, server_thread);

    assert_eq!(
        (root.local_x, root.local_y),
        initial_offset(custom_x, custom_y)
    );
    assert_eq!((root.width, root.height), (300, 200));
    assert_eq!(
        role.placement.expect("restored placement").root_mode,
        RootPlacementMode::Absolute
    );
    assert!(!state.toplevel_has_state(client_xdg_toplevel::State::Maximized));
}

#[test]
fn fullscreen_output_resize_preserves_absolute_origin() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_buffered_toplevel_then_mode_and_output_resize(
        &socket_path,
        &commands,
        ServerCommand::ToggleFullscreenFocused,
        1600,
        900,
    )
    .unwrap();
    let snapshots = capture_renderable_surface_snapshot(&commands);
    let root = snapshots
        .iter()
        .find(|surface| surface.parent_surface_id.is_none())
        .expect("fullscreen root should be renderable");
    let role = capture_xdg_role_snapshot(&commands, root.surface_id);
    let _server = stop_controllable_test_server(commands, server_thread);

    assert!(state.toplevel_has_state(client_xdg_toplevel::State::Fullscreen));
    assert_eq!((state.toplevel_width, state.toplevel_height), (1600, 900));
    assert_eq!((root.origin_x, root.origin_y), (0, 0));
    assert_eq!((root.width, root.height), (1600, 900));
    assert_eq!(
        role.placement.expect("fullscreen placement").root_mode,
        RootPlacementMode::Absolute
    );
}

#[test]
fn maximized_output_resize_preserves_absolute_usable_origin() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_buffered_toplevel_then_mode_and_output_resize(
        &socket_path,
        &commands,
        ServerCommand::ToggleMaximizeFocused,
        1600,
        900,
    )
    .unwrap();
    let usable = capture_usable_output_geometry(&commands);
    let snapshots = capture_renderable_surface_snapshot(&commands);
    let root = snapshots
        .iter()
        .find(|surface| surface.parent_surface_id.is_none())
        .expect("maximized root should be renderable");
    let role = capture_xdg_role_snapshot(&commands, root.surface_id);
    let _server = stop_controllable_test_server(commands, server_thread);

    assert!(state.toplevel_has_state(client_xdg_toplevel::State::Maximized));
    assert_eq!((state.toplevel_width, state.toplevel_height), (1600, 900));
    assert_eq!(
        (root.origin_x, root.origin_y),
        (usable.x as i32, usable.y as i32)
    );
    assert_eq!(
        (root.width, root.height),
        (usable.width as u32, usable.height as u32)
    );
    assert_eq!(
        role.placement.expect("maximized placement").root_mode,
        RootPlacementMode::Absolute
    );
}

#[test]
fn maximized_geometry_updates_when_exclusive_panel_maps() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_buffered_toplevel_then_toggle_maximize(&socket_path, &commands).unwrap();
    assert!(state.toplevel_has_state(client_xdg_toplevel::State::Maximized));
    let _panel = map_exclusive_top_panel(&socket_path);
    let usable = capture_usable_output_geometry(&commands);
    let snapshots = capture_renderable_surface_snapshot(&commands);
    let root = snapshots
        .iter()
        .find(|surface| surface.parent_surface_id.is_none())
        .expect("maximized root should be renderable");
    let _server = stop_controllable_test_server(commands, server_thread);

    assert_eq!(
        (root.origin_x, root.origin_y),
        (usable.x as i32, usable.y as i32)
    );
}

#[test]
fn maximized_geometry_updates_when_exclusive_panel_unmaps() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_buffered_toplevel_then_toggle_maximize(&socket_path, &commands).unwrap();
    assert!(state.toplevel_has_state(client_xdg_toplevel::State::Maximized));
    let (panel_connection, mut panel_queue, panel_surface, _panel) =
        map_exclusive_top_panel(&socket_path);
    panel_surface.attach(None, 0, 0);
    panel_surface.commit();
    panel_connection.flush().unwrap();
    wait_for_server_commands(&commands);
    panel_queue
        .roundtrip(&mut RegistryTestState::default())
        .unwrap();
    let usable = capture_usable_output_geometry(&commands);
    let snapshots = capture_renderable_surface_snapshot(&commands);
    let root = snapshots
        .iter()
        .find(|surface| surface.parent_surface_id.is_none())
        .expect("maximized root should be renderable");
    let _server = stop_controllable_test_server(commands, server_thread);

    assert_eq!((usable.x, usable.y), (0.0, 0.0));
    assert_eq!((root.origin_x, root.origin_y), (0, 0));
}

#[test]
fn fullscreen_subsurface_remains_relative_to_absolute_root() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    create_client_toplevel_with_positioned_subsurface_buffer(&socket_path).unwrap();
    wait_for_server_commands(&commands);
    commands
        .send(ServerCommand::ToggleFullscreenFocused)
        .unwrap();
    wait_for_server_commands(&commands);
    let snapshots = capture_renderable_surface_snapshot(&commands);
    let root = snapshots
        .iter()
        .find(|surface| surface.parent_surface_id.is_none())
        .expect("fullscreen root should be renderable");
    let child = snapshots
        .iter()
        .find(|surface| surface.parent_surface_id == Some(root.surface_id))
        .expect("fullscreen child should be renderable");
    let role = capture_xdg_role_snapshot(&commands, root.surface_id);
    let _server = stop_controllable_test_server(commands, server_thread);

    assert_eq!((root.origin_x, root.origin_y), (0, 0));
    assert_eq!(
        role.placement.expect("fullscreen root placement").root_mode,
        RootPlacementMode::Absolute
    );
    assert_eq!((child.local_x, child.local_y), (10, 12));
    assert_eq!((child.origin_x, child.origin_y), (10, 12));
}

#[test]
fn window_resize_drag_sends_configure_for_root_surface() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_buffered_toplevel_then_resize_drag(&socket_path, &commands);
    let _server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    assert_eq!(state.toplevel_width, 300);
    assert_eq!(state.toplevel_height, 200);
}

#[test]
fn resize_drag_sends_latest_geometry_without_serializing_pointer_updates() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_buffered_toplevel_then_coalesced_resize_drag(&socket_path, &commands);
    let server = stop_controllable_test_server(commands, server_thread);
    let origins = render::surface_origins(server.renderable_surfaces());

    let state = state.unwrap();
    assert!(state.toplevel_configure_count >= 2);
    assert_eq!(state.toplevel_width, 340);
    assert_eq!(state.toplevel_height, 230);
    assert!(!state.toplevel_has_state(client_xdg_toplevel::State::Resizing));
    assert_eq!(origins.first().copied(), Some(render::FIRST_SURFACE_OFFSET));
    let metrics = server.resize_flow_metrics();
    assert!(metrics.max_in_flight_configures <= 3);
    assert!(metrics.maximum_retained_configures <= 4);
    assert_eq!(metrics.raw_pointer_resize_updates, 3);
    assert_eq!(metrics.pending_resize_updates_replaced, 2);
    assert_eq!(metrics.resize_updates_applied, 1);
    assert_eq!(metrics.floating_geometry_frame_flushes, 1);
}

#[test]
fn resize_drag_configure_reports_resizing_state_while_active() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_buffered_toplevel_then_active_resize_configure(&socket_path, &commands);
    let _server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    assert!(state.toplevel_has_state(client_xdg_toplevel::State::Resizing));
}

#[test]
fn resize_drag_keeps_configures_bounded_without_client_progress() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_buffered_toplevel_then_resize_drag_without_client_commit_between_frames(
        &socket_path,
        &commands,
    );
    let server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    assert!(state.toplevel_configure_count >= 2);
    let metrics = server.resize_flow_metrics();
    assert!(metrics.max_in_flight_configures <= 3);
    assert!(metrics.maximum_retained_configures <= 4);
}

#[test]
fn resize_update_flushes_configure_before_pending_frame_work_query() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let pending =
        create_buffered_toplevel_then_queue_resize_configure_and_capture_pending_frame_work(
            &socket_path,
            &commands,
        )
        .unwrap();
    let _server = stop_controllable_test_server(commands, server_thread);

    assert!(pending);
}

#[test]
fn unmapping_resized_window_clears_queued_resize_configure() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let pending =
        create_buffered_toplevel_then_queue_resize_configure_and_unmap(&socket_path, &commands)
            .unwrap();
    let _server = stop_controllable_test_server(commands, server_thread);

    assert!(!pending);
}

#[test]
fn prepare_frame_flushes_queued_resize_configure_without_consuming_interaction_visuals() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let (before_prepare, after_prepare) =
        create_buffered_toplevel_then_prepare_queued_resize_configure_and_capture_pending_frame_work(
            &socket_path,
            &commands,
        )
        .unwrap();
    let _server = stop_controllable_test_server(commands, server_thread);

    assert!(before_prepare);
    assert!(after_prepare);
}

#[test]
fn resize_drag_updates_visual_target_before_client_commit() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    create_client_toplevel_with_sized_shm_buffer(&socket_path, 300, 200).unwrap();
    wait_for_server_commands(&commands);
    let committed_generation = capture_renderable_surface_snapshot(&commands)[0].generation;
    commands
        .send(ServerCommand::BeginFrameAction {
            x: f64::from(render::FIRST_SURFACE_OFFSET.0) + 304.0,
            y: f64::from(render::FIRST_SURFACE_OFFSET.1) + 204.0,
        })
        .unwrap();
    commands
        .send(ServerCommand::UpdateInteraction {
            x: f64::from(render::FIRST_SURFACE_OFFSET.0) + 344.0,
            y: f64::from(render::FIRST_SURFACE_OFFSET.1) + 234.0,
        })
        .unwrap();
    commands.send(ServerCommand::PrepareFrame).unwrap();
    commands
        .send(ServerCommand::AdmitInteractiveVisualState {
            render_ahead: false,
        })
        .unwrap();
    wait_for_server_commands(&commands);
    let server = stop_controllable_test_server(commands, server_thread);

    let surface = &server.renderable_surfaces()[0];
    assert_eq!(server.renderable_surfaces().len(), 1);
    assert_eq!(surface.width, 300);
    assert_eq!(surface.height, 200);
    assert_eq!(
        surface.generation, committed_generation,
        "a resize target must not count as new client content"
    );
    assert_eq!(
        logical_visual_clip(surface),
        Some(initial_target_rect(0, 0, 340, 230))
    );
}

fn state_with_preview_resize(
    resizing: bool,
) -> (
    CompositorState,
    u32,
    ResizeCommitSnapshot,
    PendingResizeConfigure,
) {
    let mut state = CompositorState::default();
    let surface_id = 42;
    let identity = BufferIdAllocator::default()
        .allocate()
        .expect("test buffer identity");
    let desired = PendingResizeConfigure {
        surface_id,
        width: 1200,
        height: 700,
        placement: SurfacePlacement::root_at(100, 80),
        edges: ResizeEdges::BOTTOM_RIGHT,
        resizing,
        interaction_id: ResizeInteractionId::new(1),
    };
    let resize = ResizeCommitSnapshot {
        serial: 7,
        sequence: 1,
        commit_sequence: 1,
        width: desired.width,
        height: desired.height,
        placement: desired.placement,
        edges: desired.edges,
        resizing,
        emitted_at: Instant::now(),
        committed_size: Some((944, 502)),
        effective_xdg_window_geometry: None,
        buffer_id: Some(identity.id().get()),
        interaction_id: desired.interaction_id,
    };

    state.append_renderable_surface(RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id,
        x: 0,
        y: 0,
        width: 944,
        height: 502,
        placement: SurfacePlacement::root(),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: None,
        visual_clip: None,
        render_target_size: None,
        content_uv_extent: None,
        generation: 1,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: crate::render_backend::buffer::CommittedSurfaceBuffer::shm_snapshot(
            identity,
            BufferSize::new(944, 502).expect("test size"),
            vec![0; 944 * 502],
        ),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wl_output::Transform::Normal,
        damage: RenderableSurfaceDamage::Full,
    });
    state
        .set_test_effective_xdg_window_geometry(surface_id, XdgWindowGeometry::new(0, 0, 944, 502));
    state.active_toplevel_resizes.insert(
        surface_id,
        ActiveToplevelResize {
            interaction_id: desired.interaction_id,
            flow_sequence: 1,
            edges: desired.edges,
            activated_at: Instant::now(),
            superseded_by_move: false,
        },
    );
    assert!(state.preview_resize_root_window_to(
        surface_id,
        desired.width,
        desired.height,
        desired.placement,
        desired.edges,
        desired.interaction_id,
    ));
    install_captured_resize_snapshot(&mut state, surface_id, desired, resize);
    (state, surface_id, resize, desired)
}

fn install_captured_resize_snapshot(
    state: &mut CompositorState,
    surface_id: u32,
    desired: PendingResizeConfigure,
    snapshot: ResizeCommitSnapshot,
) {
    let flow = state.resize_configure_flows.entry(surface_id).or_default();
    flow.mark_sent(desired, snapshot.serial, snapshot.sequence);
    assert_eq!(flow.ack(snapshot.serial), ResizeAckDecision::Matched);
    let captured = flow
        .capture(snapshot.commit_sequence)
        .expect("resize snapshot should be captured");
    assert_eq!(captured.sequence, snapshot.sequence);
}

#[test]
fn intermediate_geometry_only_commit_preserves_active_resize_preview() {
    let (mut state, surface_id, resize, _desired) = state_with_preview_resize(true);

    assert!(state.complete_pending_resize_from_current_geometry(surface_id, resize));

    assert!(
        !state
            .resize_configure_flows
            .get(&surface_id)
            .is_some_and(ResizeConfigureFlow::has_in_flight)
    );
    let surface = &state.renderable_surfaces[0];
    assert_eq!(
        logical_visual_clip(surface),
        Some(render::SurfaceTargetRect::new(100, 80, 1200, 700))
    );

    let visual = state
        .current_visual_root_window_geometry(surface_id)
        .expect("visual geometry");
    let committed = state
        .current_root_window_geometry(surface_id)
        .expect("committed geometry");

    assert_eq!(visual.width, 1200);
    assert_eq!(visual.height, 700);
    assert_eq!(visual.placement, SurfacePlacement::root_at(100, 80));
    assert_eq!(committed.width, 944);
    assert_eq!(committed.height, 502);
}

#[test]
fn applied_resize_capture_is_removed_from_runtime_flow() {
    let (mut state, surface_id, resize, _desired) = state_with_preview_resize(true);

    assert_eq!(
        state
            .resize_configure_flows
            .get(&surface_id)
            .map_or(0, ResizeConfigureFlow::captured_count),
        1
    );

    assert!(state.complete_applied_resize_transaction(surface_id, resize));

    assert!(!state.resize_configure_flows.contains_key(&surface_id));
}

#[test]
fn final_resize_completion_preserves_a_newer_move_placement() {
    for geometry_only in [false, true] {
        let (mut state, surface_id, resize, _) = state_with_preview_resize(false);
        let moved_placement = SurfacePlacement::root_at(250, 180);
        state.set_surface_placement(surface_id, moved_placement);
        state
            .active_toplevel_resizes
            .get_mut(&surface_id)
            .unwrap()
            .superseded_by_move = true;

        let completed = if geometry_only {
            state.complete_pending_resize_from_current_geometry(surface_id, resize)
        } else {
            state.complete_applied_resize_transaction(surface_id, resize)
        };

        assert!(completed);
        assert_eq!(state.surface_placement(surface_id), moved_placement);
        assert!(!state.active_toplevel_resizes.contains_key(&surface_id));
    }
}

#[test]
fn sequential_successful_resize_commits_do_not_stall_runtime_flow() {
    let (mut state, surface_id, mut resize, desired) = state_with_preview_resize(true);

    for sequence in 1..=17 {
        resize.sequence = sequence;
        resize.commit_sequence = sequence;
        assert!(state.complete_applied_resize_transaction(surface_id, resize));
        if sequence < 17 {
            let next = ResizeCommitSnapshot {
                sequence: sequence + 1,
                commit_sequence: sequence + 1,
                ..resize
            };
            install_captured_resize_snapshot(&mut state, surface_id, desired, next);
            assert_eq!(
                state
                    .resize_configure_flows
                    .get(&surface_id)
                    .map_or(0, ResizeConfigureFlow::in_flight_configure_count),
                0,
                "captured commits no longer consume the protocol-pressure window"
            );
        }
    }

    assert!(!state.resize_configure_flows.contains_key(&surface_id));
    assert_eq!(state.resize_flow_metrics.resize_captures_completed, 17);
}

#[test]
fn resize_flow_keeps_queued_latest_until_current_capture_completes() {
    let (mut state, surface_id, resize, desired) = state_with_preview_resize(true);
    state
        .resize_configure_flows
        .get_mut(&surface_id)
        .expect("flow")
        .queue(PendingResizeConfigure {
            width: desired.width + 10,
            ..desired
        });

    let flow = state
        .resize_configure_flows
        .get_mut(&surface_id)
        .expect("queued flow remains");
    assert!(flow.complete_applied(resize.sequence));
    let next = flow.take_sendable().expect("queued latest");
    assert_eq!(next.width, desired.width + 10);
    assert!(flow.is_empty());
}

#[test]
fn repeated_resize_completion_does_not_leave_stale_active_preview() {
    let (mut state, surface_id, intermediate, desired) = state_with_preview_resize(true);
    assert!(state.complete_applied_resize_transaction(surface_id, intermediate));

    let final_resize = ResizeCommitSnapshot {
        sequence: 2,
        commit_sequence: 2,
        resizing: false,
        ..intermediate
    };
    install_captured_resize_snapshot(&mut state, surface_id, desired, final_resize);

    assert!(state.complete_pending_resize_from_current_geometry(surface_id, final_resize));

    assert!(!state.active_toplevel_resizes.contains_key(&surface_id));
    assert_eq!(
        state
            .toplevel_visual_geometries
            .get(&surface_id)
            .and_then(|visual| visual.active_resize),
        None
    );
    assert!(!state.resize_configure_flows.contains_key(&surface_id));
}

#[test]
fn kitty_like_resize_swapchain_never_selects_destroyed_buffer_identity() {
    let mut ids = BufferIdAllocator::default();
    let old = ids.allocate().expect("old buffer identity");
    let buffer_b = ids.allocate().expect("buffer B identity");
    let buffer_c = ids.allocate().expect("buffer C identity");
    let buffer_d = ids.allocate().expect("buffer D identity");
    let handle = DmabufBufferHandle::new(
        BufferSize::new(1000, 696).expect("cell-aligned test size"),
        DrmFormat::Xrgb8888,
        vec![RenderDmabufPlane::new(
            File::open("/dev/null")
                .expect("dmabuf identity test fd")
                .into(),
            DmabufPlaneDescriptor {
                plane_index: 0,
                offset: 0,
                stride: 4000,
                modifier: DrmModifier::LINEAR,
            },
        )],
    )
    .expect("valid fake dmabuf");
    let old_key = crate::render_backend::buffer::DmabufImageKey::from_handle(old.id(), &handle);
    let keys = [buffer_b, buffer_c, buffer_d].map(|identity| {
        crate::render_backend::buffer::DmabufImageKey::from_handle(identity.id(), &handle)
    });
    let mut fake_renderer_cache = HashMap::from_iter([(old_key.clone(), 'A')]);
    let mut selected = Vec::new();

    fake_renderer_cache.remove(&old_key);
    for (key, frame) in keys.into_iter().zip(['B', 'C', 'D']) {
        fake_renderer_cache.insert(key.clone(), frame);
        selected.push(*fake_renderer_cache.get(&key).expect("new renderer input"));
    }

    assert_eq!(selected, ['B', 'C', 'D']);
    assert!(!fake_renderer_cache.contains_key(&old_key));
    assert!(
        fake_renderer_cache
            .keys()
            .all(|key| key.buffer_id() != old.id())
    );
}

#[test]
fn damage_only_commit_preserves_rendered_size_while_resize_is_pending() {
    let existing = BufferSize {
        width: 300,
        height: 200,
    };
    let requested = BufferSize {
        width: 900,
        height: 600,
    };

    assert_eq!(
        damage_only_rendered_surface_size(existing, requested, true),
        existing
    );
    assert_eq!(
        damage_only_rendered_surface_size(existing, requested, false),
        requested
    );
}

#[test]
fn resize_drag_end_clears_resizing_state() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_buffered_toplevel_then_resize_drag_and_release(&socket_path, &commands);
    let server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    // Includes the activation resend after the initial map.
    assert_eq!(state.toplevel_configure_count, 4);
    assert_eq!(state.toplevel_width, 340);
    assert_eq!(state.toplevel_height, 230);
    assert!(!state.toplevel_has_state(client_xdg_toplevel::State::Resizing));
    let metrics = server.resize_flow_metrics();
    assert_eq!(metrics.max_in_flight_configures, 1);
    assert_eq!(metrics.acks_unknown, 0);
    assert!(metrics.configures_sent >= 2);
    assert!(metrics.commits_captured >= 1);
    assert_eq!(metrics.preview_completions, 0);
}

#[test]
fn alt_resize_from_top_left_grows_left_and_up() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state =
        create_buffered_toplevel_then_alt_top_left_resize_drag_and_release(&socket_path, &commands);
    let server = stop_controllable_test_server(commands, server_thread);
    let origins = render::surface_origins(server.renderable_surfaces());

    let state = state.unwrap();
    assert_eq!(state.toplevel_width, 340);
    assert_eq!(state.toplevel_height, 230);
    assert_eq!(
        origins.first().copied(),
        Some((
            render::FIRST_SURFACE_OFFSET.0 - 40,
            render::FIRST_SURFACE_OFFSET.1 - 30
        ))
    );
}

#[test]
fn csd_buffer_margin_resize_release_keeps_configure_at_window_geometry() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_csd_toplevel_then_resize_drag_commit_buffer_margin_and_release(
        &socket_path,
        &commands,
    );
    let _server = stop_controllable_test_server(commands, server_thread);

    let state = state.unwrap();
    // Includes the activation resend after the initial map.
    assert_eq!(state.toplevel_configure_count, 4);
    assert_eq!(state.toplevel_width, 340);
    assert_eq!(state.toplevel_height, 230);
    assert!(!state.toplevel_has_state(client_xdg_toplevel::State::Resizing));
}

#[test]
fn pending_window_geometry_does_not_move_current_buffer_before_commit() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let snapshots =
        capture_csd_window_geometry_pending_and_committed_resize_snapshots(&socket_path, &commands)
            .unwrap();
    let _server = stop_controllable_test_server(commands, server_thread);

    assert_eq!(
        root_surface_origin(&snapshots.before_pending),
        root_surface_origin(&snapshots.after_pending_without_commit)
    );
    assert_eq!(
        snapshots.before_pending_geometry,
        snapshots.after_pending_without_commit_geometry
    );
}

#[test]
fn geometry_only_commit_is_applied_at_commit_time() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let snapshots =
        capture_csd_window_geometry_pending_and_committed_resize_snapshots(&socket_path, &commands)
            .unwrap();
    let _server = stop_controllable_test_server(commands, server_thread);

    assert_ne!(
        snapshots.after_pending_without_commit_geometry,
        snapshots.after_geometry_commit_geometry
    );
}

#[test]
fn csd_geometry_only_final_commit_keeps_logical_visual_size() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let snapshots =
        capture_csd_consecutive_resize_regression_snapshots(&socket_path, &commands).unwrap();
    let _server = stop_controllable_test_server(commands, server_thread);

    assert_eq!(snapshots.first_final.toplevel_width, 340);
    assert_eq!(snapshots.first_final.toplevel_height, 230);
    assert_eq!(
        snapshots.first_final.visual,
        Some(ToplevelVisualGeometrySnapshot {
            local_x: render::FIRST_SURFACE_OFFSET.0,
            local_y: render::FIRST_SURFACE_OFFSET.1,
            width: 340,
            height: 230,
            active_resize: false,
        })
    );
    assert_eq!(
        snapshots.first_final.window_geometry,
        Some(XdgWindowGeometry::new(16, 10, 340, 230))
    );
    assert!(
        snapshots
            .first_final
            .surfaces
            .iter()
            .all(|surface| !surface.resize_preview_active)
    );
}

#[test]
fn next_csd_resize_starts_from_window_geometry_not_buffer_size() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let snapshots =
        capture_csd_consecutive_resize_regression_snapshots(&socket_path, &commands).unwrap();
    let _server = stop_controllable_test_server(commands, server_thread);

    assert_eq!(snapshots.first_final.toplevel_width, 340);
    assert_eq!(snapshots.second_preview.toplevel_width, 336);
    assert_eq!(snapshots.second_preview.toplevel_height, 230);
    assert_eq!(
        snapshots.second_preview.visual,
        Some(ToplevelVisualGeometrySnapshot {
            local_x: render::FIRST_SURFACE_OFFSET.0,
            local_y: render::FIRST_SURFACE_OFFSET.1,
            width: 336,
            height: 230,
            active_resize: true,
        })
    );
    assert!(
        snapshots
            .second_preview
            .surfaces
            .iter()
            .all(|surface| surface.resize_preview_active)
    );
}

#[test]
fn one_pixel_csd_shrink_never_grows_by_buffer_margins() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let snapshots =
        capture_csd_consecutive_resize_regression_snapshots(&socket_path, &commands).unwrap();
    let _server = stop_controllable_test_server(commands, server_thread);

    assert_eq!(snapshots.second_final.toplevel_width, 336);
    assert_eq!(snapshots.third_preview.toplevel_width, 333);
    assert_eq!(snapshots.third_preview.toplevel_height, 230);
    assert!(
        snapshots.third_preview.toplevel_width < snapshots.second_final.toplevel_width,
        "a small CSD shrink must not grow from the raw buffer margin"
    );
    assert!(
        snapshots
            .second_final
            .surfaces
            .iter()
            .all(|surface| !surface.resize_preview_active)
    );
}

#[test]
fn left_top_csd_resize_anchors_using_logical_window_size() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let snapshots =
        capture_csd_top_left_resize_regression_snapshot(&socket_path, &commands).unwrap();
    let _server = stop_controllable_test_server(commands, server_thread);

    assert_eq!(
        snapshots.top_left_preview.visual,
        Some(ToplevelVisualGeometrySnapshot {
            local_x: snapshots.first_final.visual.unwrap().local_x + 4,
            local_y: snapshots.first_final.visual.unwrap().local_y + 5,
            width: 336,
            height: 225,
            active_resize: true,
        })
    );
    let visual = snapshots
        .top_left_preview
        .visual
        .expect("top-left preview should be active");
    assert_eq!(
        visual.local_x + i32::try_from(visual.width).unwrap(),
        snapshots.first_final.visual.unwrap().local_x + snapshots.first_final.toplevel_width
    );
    assert_eq!(
        visual.local_y + i32::try_from(visual.height).unwrap(),
        snapshots.first_final.visual.unwrap().local_y + snapshots.first_final.toplevel_height
    );
}

#[test]
fn explicit_sync_resize_applies_buffer_and_window_geometry_atomically() {
    let Some(acquire_timeline) =
        test_syncobj_device().and_then(|device| device.create_timeline_for_tests().ok())
    else {
        return;
    };
    let Some(release_timeline) =
        test_syncobj_device().and_then(|device| device.create_timeline_for_tests().ok())
    else {
        return;
    };
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let snapshots = capture_syncobj_resize_window_geometry_snapshots(
        &socket_path,
        &commands,
        &acquire_timeline,
        &release_timeline,
    )
    .unwrap();
    let _server = stop_controllable_test_server(commands, server_thread);

    assert_eq!(
        root_surface_origin(&snapshots.before_blocked_commit),
        root_surface_origin(&snapshots.while_acquire_blocked)
    );
    assert_eq!(
        root_buffer_id(&snapshots.before_blocked_commit),
        root_buffer_id(&snapshots.while_acquire_blocked)
    );
    assert_eq!(
        snapshots.before_blocked_geometry,
        snapshots.blocked_geometry
    );
    assert_eq!(
        snapshots.after_acquire_geometry,
        Some(XdgWindowGeometry::new(16, 30, 356, 242)),
        "resize completion must record the geometry clamped to the newly published buffer"
    );
    assert_ne!(
        root_buffer_id(&snapshots.while_acquire_blocked),
        root_buffer_id(&snapshots.after_acquire_ready)
    );
}

#[test]
fn resize_preview_without_client_commit_advances_render_generation() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let (before_resize, after_resize) =
        create_buffered_toplevel_then_measure_configure_only_resize_generation(
            &socket_path,
            &commands,
        )
        .unwrap();
    let _server = stop_controllable_test_server(commands, server_thread);

    assert!(after_resize > before_resize);
}

#[test]
fn resize_motion_inside_threshold_does_not_report_visual_update() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    create_client_toplevel_with_sized_shm_buffer(&socket_path, 300, 200).unwrap();
    wait_for_server_commands(&commands);
    commands
        .send(ServerCommand::BeginFrameAction {
            x: f64::from(render::FIRST_SURFACE_OFFSET.0) + 304.0,
            y: f64::from(render::FIRST_SURFACE_OFFSET.1) + 204.0,
        })
        .unwrap();
    let updated = update_interaction_and_report(
        &commands,
        f64::from(render::FIRST_SURFACE_OFFSET.0) + 305.0,
        f64::from(render::FIRST_SURFACE_OFFSET.1) + 205.0,
    );
    let _server = stop_controllable_test_server(commands, server_thread);

    assert!(!updated);
}

#[test]
fn resize_motion_at_same_size_does_not_report_repeated_visual_update() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    create_client_toplevel_with_sized_shm_buffer(&socket_path, 300, 200).unwrap();
    wait_for_server_commands(&commands);
    commands
        .send(ServerCommand::BeginFrameAction {
            x: f64::from(render::FIRST_SURFACE_OFFSET.0) + 304.0,
            y: f64::from(render::FIRST_SURFACE_OFFSET.1) + 204.0,
        })
        .unwrap();
    assert!(update_interaction_and_report(
        &commands,
        f64::from(render::FIRST_SURFACE_OFFSET.0) + 344.0,
        f64::from(render::FIRST_SURFACE_OFFSET.1) + 234.0,
    ));
    let updated = update_interaction_and_report(
        &commands,
        f64::from(render::FIRST_SURFACE_OFFSET.0) + 344.0,
        f64::from(render::FIRST_SURFACE_OFFSET.1) + 234.0,
    );
    let _server = stop_controllable_test_server(commands, server_thread);

    assert!(!updated);
}

#[test]
fn frame_corner_resize_click_with_tiny_motion_does_not_resize_window() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_buffered_toplevel_then_frame_corner_resize_click_with_tiny_motion(
        &socket_path,
        &commands,
    )
    .unwrap();
    let _server = stop_controllable_test_server(commands, server_thread);

    // Initial configure plus the activation resend once the window is focused.
    assert_eq!(state.toplevel_configure_count, 2);
}

#[test]
fn left_edge_resize_shrink_updates_visual_target_before_client_commit() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_buffered_toplevel_then_left_edge_shrink_before_client_commit(
        &socket_path,
        &commands,
    )
    .unwrap();
    let server = stop_controllable_test_server(commands, server_thread);
    let origins = render::surface_origins(server.renderable_surfaces());

    assert_eq!(state.toplevel_width, 260);
    assert_eq!(state.toplevel_height, 200);
    assert_eq!(server.renderable_surfaces()[0].width, 300);
    assert_eq!(server.renderable_surfaces()[0].height, 200);
    assert_eq!(
        logical_visual_clip(&server.renderable_surfaces()[0]),
        Some(initial_target_rect(40, 0, 260, 200))
    );
    assert_eq!(
        origins.first().copied(),
        Some((
            render::FIRST_SURFACE_OFFSET.0 + 40,
            render::FIRST_SURFACE_OFFSET.1,
        ))
    );
    assert_eq!(origins[0].0 + 260, render::FIRST_SURFACE_OFFSET.0 + 300);
}

#[test]
fn client_led_left_edge_resize_keeps_committed_visual_before_client_commit() {
    let socket_name = unique_socket_name();
    let mut server = OwnCompositorServer::bind(&socket_name).unwrap();
    server.set_resize_visual_client_led_for_test(true);
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_buffered_toplevel_then_left_edge_shrink_before_client_commit(
        &socket_path,
        &commands,
    )
    .unwrap();
    let server = stop_controllable_test_server(commands, server_thread);
    let origins = render::surface_origins(server.renderable_surfaces());

    // The configure still tracks the pointer...
    assert_eq!(state.toplevel_width, 260);
    assert_eq!(state.toplevel_height, 200);
    // ...but frame and content stay at the committed geometry.
    assert_eq!(server.renderable_surfaces()[0].width, 300);
    assert_eq!(logical_visual_clip(&server.renderable_surfaces()[0]), None);
    assert_eq!(origins.first().copied(), Some(render::FIRST_SURFACE_OFFSET));
}

#[test]
fn client_led_left_edge_resize_moves_with_the_client_commit() {
    let socket_name = unique_socket_name();
    let mut server = OwnCompositorServer::bind(&socket_name).unwrap();
    server.set_resize_visual_client_led_for_test(true);
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state =
        create_buffered_toplevel_then_left_edge_shrink_and_commit_mid_drag(&socket_path, &commands)
            .unwrap();
    let server = stop_controllable_test_server(commands, server_thread);
    let origins = render::surface_origins(server.renderable_surfaces());

    assert_eq!(state.toplevel_width, 260);
    let surface = &server.renderable_surfaces()[0];
    assert_eq!((surface.width, surface.height), (260, 200));
    assert_eq!(logical_visual_clip(surface), None);
    // The right edge stays anchored: the commit moves the origin by 40.
    assert_eq!(
        origins.first().copied(),
        Some((
            render::FIRST_SURFACE_OFFSET.0 + 40,
            render::FIRST_SURFACE_OFFSET.1,
        ))
    );
}

#[test]
fn client_led_resize_is_active_while_the_pointer_drags() {
    let socket_name = unique_socket_name();
    let mut server = OwnCompositorServer::bind(&socket_name).unwrap();
    server.set_resize_visual_client_led_for_test(true);
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    create_buffered_toplevel_then_left_edge_shrink_and_commit_mid_drag(&socket_path, &commands)
        .unwrap();
    let server = stop_controllable_test_server(commands, server_thread);

    assert!(server.client_led_resize_active());
}

#[test]
fn client_led_resize_is_inactive_after_release() {
    let socket_name = unique_socket_name();
    let mut server = OwnCompositorServer::bind(&socket_name).unwrap();
    server.set_resize_visual_client_led_for_test(true);
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    create_buffered_toplevel_then_left_edge_shrink_and_release_before_commit(
        &socket_path,
        &commands,
    )
    .unwrap();
    let server = stop_controllable_test_server(commands, server_thread);

    assert!(!server.client_led_resize_active());
}

#[test]
fn preview_resize_never_holds_the_composite() {
    let socket_name = unique_socket_name();
    let mut server = OwnCompositorServer::bind(&socket_name).unwrap();
    server.set_resize_visual_client_led_for_test(false);
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    create_buffered_toplevel_then_left_edge_shrink_before_client_commit(&socket_path, &commands)
        .unwrap();
    let server = stop_controllable_test_server(commands, server_thread);

    assert!(!server.client_led_resize_active());
}

#[test]
fn client_led_resize_release_before_commit_keeps_the_pointer_target() {
    let socket_name = unique_socket_name();
    let mut server = OwnCompositorServer::bind(&socket_name).unwrap();
    server.set_resize_visual_client_led_for_test(true);
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state = create_buffered_toplevel_then_left_edge_shrink_and_release_before_commit(
        &socket_path,
        &commands,
    )
    .unwrap();
    let _server = stop_controllable_test_server(commands, server_thread);

    // The final configure carries the dragged size, not the size the client
    // last committed (which would snap the window back).
    assert_eq!((state.toplevel_width, state.toplevel_height), (260, 200));
    assert!(!state.toplevel_has_state(client_xdg_toplevel::State::Resizing));
}

#[test]
fn preview_left_edge_resize_commit_mid_drag_lands_at_the_same_place() {
    let socket_name = unique_socket_name();
    let mut server = OwnCompositorServer::bind(&socket_name).unwrap();
    server.set_resize_visual_client_led_for_test(false);
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    create_buffered_toplevel_then_left_edge_shrink_and_commit_mid_drag(&socket_path, &commands)
        .unwrap();
    let server = stop_controllable_test_server(commands, server_thread);
    let origins = render::surface_origins(server.renderable_surfaces());

    assert_eq!(
        origins.first().copied(),
        Some((
            render::FIRST_SURFACE_OFFSET.0 + 40,
            render::FIRST_SURFACE_OFFSET.1,
        ))
    );
}

#[test]
fn resize_preview_clamps_to_toplevel_min_size_before_client_commit() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state =
        create_min_size_toplevel_then_shrink_resize_before_client_commit(&socket_path, &commands)
            .unwrap();
    let server = stop_controllable_test_server(commands, server_thread);

    assert_eq!(state.toplevel_width, 280);
    assert_eq!(state.toplevel_height, 180);
    let surface = server
        .renderable_surfaces()
        .first()
        .expect("toplevel should remain renderable");
    assert_eq!((surface.width, surface.height), (320, 220));
    assert_eq!(
        logical_visual_clip(surface),
        Some(initial_target_rect(0, 0, 280, 180))
    );
}

#[test]
fn scaled_buffer_resize_shrink_does_not_commit_physical_size_as_logical_size() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state =
        create_scaled_buffer_toplevel_then_right_edge_shrink_and_commit(&socket_path, &commands)
            .unwrap();
    let server = stop_controllable_test_server(commands, server_thread);

    assert_eq!(state.toplevel_width, 260);
    let surface = server
        .renderable_surfaces()
        .first()
        .expect("scaled toplevel should remain renderable");
    assert_eq!((surface.width, surface.height), (260, 200));
    assert_eq!(
        (surface.buffer_size().width, surface.buffer_size().height),
        (520, 400)
    );
}

#[test]
fn scaled_buffer_left_edge_shrink_keeps_logical_commit_anchor() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state =
        create_scaled_buffer_toplevel_then_left_edge_shrink_and_commit(&socket_path, &commands)
            .unwrap();
    let server = stop_controllable_test_server(commands, server_thread);
    let origins = render::surface_origins(server.renderable_surfaces());

    assert_eq!(state.toplevel_width, 260);
    let surface = server
        .renderable_surfaces()
        .first()
        .expect("scaled toplevel should remain renderable");
    assert_eq!((surface.width, surface.height), (260, 200));
    assert_eq!(
        (surface.buffer_size().width, surface.buffer_size().height),
        (520, 400)
    );
    assert_eq!(
        origins.first().copied(),
        Some((
            render::FIRST_SURFACE_OFFSET.0 + 40,
            render::FIRST_SURFACE_OFFSET.1
        ))
    );
}

#[test]
fn xdg_toplevel_move_request_starts_interactive_move_from_pointer_serial() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    create_buffered_toplevel_request_move_and_drag(&socket_path, &commands).unwrap();
    let server = stop_controllable_test_server(commands, server_thread);
    let origins = render::surface_origins(server.renderable_surfaces());

    assert_eq!(origins.first().copied(), Some((112, 100)));
}

#[test]
fn xdg_toplevel_move_accepts_an_earlier_serial_while_its_button_is_still_held() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    create_buffered_toplevel_request_move_with_older_held_serial(
        &socket_path,
        &commands,
        false,
        false,
    )
    .unwrap();
    let server = stop_controllable_test_server(commands, server_thread);
    let origins = render::surface_origins(server.renderable_surfaces());

    assert_eq!(origins.first().copied(), Some((112, 100)));
}

#[test]
fn xdg_toplevel_move_rejects_a_serial_after_its_button_is_released() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    create_buffered_toplevel_request_move_with_older_held_serial(
        &socket_path,
        &commands,
        true,
        false,
    )
    .unwrap();
    let server = stop_controllable_test_server(commands, server_thread);
    let origins = render::surface_origins(server.renderable_surfaces());

    assert_eq!(origins.first().copied(), Some((72, 72)));
}

#[test]
fn xdg_toplevel_move_rejects_a_press_from_another_toplevel_in_the_same_client() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    create_buffered_toplevel_request_move_with_older_held_serial(
        &socket_path,
        &commands,
        false,
        true,
    )
    .unwrap();
    let server = stop_controllable_test_server(commands, server_thread);
    let surfaces = server.renderable_surfaces();
    let origins = render::surface_origins(surfaces);
    let first_index = surfaces
        .iter()
        .position(|surface| surface.width == 100 && surface.height == 80)
        .expect("pressed toplevel remains renderable");
    let other_index = surfaces
        .iter()
        .position(|surface| surface.width == 80 && surface.height == 60)
        .expect("requested toplevel remains renderable");

    assert_eq!(origins[first_index], render::cascaded_root_position(0));
    assert_eq!(origins[other_index], render::cascaded_root_position(1));
}

#[test]
fn xdg_toplevel_resize_request_uses_requested_edge() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state =
        create_buffered_toplevel_request_top_left_resize_and_drag(&socket_path, &commands).unwrap();
    let server = stop_controllable_test_server(commands, server_thread);
    let origins = render::surface_origins(server.renderable_surfaces());

    assert_eq!(state.toplevel_width, 340);
    assert_eq!(state.toplevel_height, 230);
    assert_eq!(origins.first().copied(), Some((32, 42)));
}

#[test]
fn future_server_titlebar_area_does_not_move_window_without_client_request() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    create_client_toplevel_with_sized_shm_buffer(&socket_path, 300, 200).unwrap();
    wait_for_server_commands(&commands);
    commands
        .send(ServerCommand::BeginFrameAction {
            x: f64::from(render::FIRST_SURFACE_OFFSET.0) + 60.0,
            y: f64::from(render::FIRST_SURFACE_OFFSET.1) - 18.0,
        })
        .unwrap();
    commands
        .send(ServerCommand::UpdateInteraction {
            x: f64::from(render::FIRST_SURFACE_OFFSET.0) + 102.0,
            y: f64::from(render::FIRST_SURFACE_OFFSET.1) + 9.0,
        })
        .unwrap();
    commands.send(ServerCommand::EndInteraction).unwrap();
    wait_for_server_commands(&commands);
    let server = stop_controllable_test_server(commands, server_thread);
    let origins = render::surface_origins(server.renderable_surfaces());

    assert_eq!(origins.first().copied(), Some(render::FIRST_SURFACE_OFFSET));
}

#[test]
fn frame_hit_testing_keeps_content_and_future_titlebar_clicks_for_clients() {
    assert_eq!(
        window_frame_action_for_local_point(60.0, 18.0, 300, 200),
        None
    );
    assert_eq!(
        window_frame_action_for_local_point(60.0, -18.0, 300, 200),
        None
    );
    assert_eq!(
        window_frame_action_for_local_point(304.0, 204.0, 300, 200),
        Some(WindowInteractionKind::Resize(ResizeEdges::BOTTOM_RIGHT))
    );
    assert_eq!(
        window_frame_action_for_local_point(-3.0, -3.0, 300, 200),
        Some(WindowInteractionKind::Resize(ResizeEdges::new(
            true, false, true, false
        )))
    );
}

#[test]
fn frame_hit_testing_supports_xy_resize_on_all_corners() {
    assert_eq!(
        window_frame_action_for_local_point(-3.0, -3.0, 300, 200),
        Some(WindowInteractionKind::Resize(ResizeEdges::new(
            true, false, true, false
        )))
    );
    assert_eq!(
        window_frame_action_for_local_point(303.0, -3.0, 300, 200),
        Some(WindowInteractionKind::Resize(ResizeEdges::new(
            true, false, false, true
        )))
    );
    assert_eq!(
        window_frame_action_for_local_point(-3.0, 203.0, 300, 200),
        Some(WindowInteractionKind::Resize(ResizeEdges::new(
            false, true, true, false
        )))
    );
    assert_eq!(
        window_frame_action_for_local_point(303.0, 203.0, 300, 200),
        Some(WindowInteractionKind::Resize(ResizeEdges::BOTTOM_RIGHT))
    );
}

#[test]
fn browser_client_chrome_empty_band_click_does_not_start_drag_without_client_request() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    create_client_toplevel_with_app_id_and_sized_shm_buffer(
        &socket_path,
        "brave-browser",
        900,
        600,
    )
    .unwrap();
    wait_for_server_commands(&commands);
    commands
        .send(ServerCommand::BeginFrameAction {
            x: f64::from(render::FIRST_SURFACE_OFFSET.0) + 500.0,
            y: f64::from(render::FIRST_SURFACE_OFFSET.1) + 10.0,
        })
        .unwrap();
    commands
        .send(ServerCommand::UpdateInteraction {
            x: f64::from(render::FIRST_SURFACE_OFFSET.0) + 548.0,
            y: f64::from(render::FIRST_SURFACE_OFFSET.1) + 32.0,
        })
        .unwrap();
    commands.send(ServerCommand::EndInteraction).unwrap();
    wait_for_server_commands(&commands);
    let server = stop_controllable_test_server(commands, server_thread);
    let origins = render::surface_origins(server.renderable_surfaces());

    assert_eq!(origins.first().copied(), Some(render::FIRST_SURFACE_OFFSET));
}

#[test]
fn browser_client_chrome_tab_area_click_does_not_start_drag_fallback() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    create_client_toplevel_with_app_id_and_sized_shm_buffer(
        &socket_path,
        "brave-browser",
        900,
        600,
    )
    .unwrap();
    wait_for_server_commands(&commands);
    commands
        .send(ServerCommand::BeginFrameAction {
            x: f64::from(render::FIRST_SURFACE_OFFSET.0) + 140.0,
            y: f64::from(render::FIRST_SURFACE_OFFSET.1) + 10.0,
        })
        .unwrap();
    commands
        .send(ServerCommand::UpdateInteraction {
            x: f64::from(render::FIRST_SURFACE_OFFSET.0) + 188.0,
            y: f64::from(render::FIRST_SURFACE_OFFSET.1) + 32.0,
        })
        .unwrap();
    commands.send(ServerCommand::EndInteraction).unwrap();
    wait_for_server_commands(&commands);
    let server = stop_controllable_test_server(commands, server_thread);
    let origins = render::surface_origins(server.renderable_surfaces());

    assert_eq!(origins.first().copied(), Some(render::FIRST_SURFACE_OFFSET));
}

#[test]
fn browser_client_chrome_toolbar_center_click_does_not_start_drag_fallback() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    create_client_toplevel_with_app_id_and_sized_shm_buffer(&socket_path, "firefox", 900, 600)
        .unwrap();
    wait_for_server_commands(&commands);
    commands
        .send(ServerCommand::BeginFrameAction {
            x: f64::from(render::FIRST_SURFACE_OFFSET.0) + 500.0,
            y: f64::from(render::FIRST_SURFACE_OFFSET.1) + 10.0,
        })
        .unwrap();
    commands
        .send(ServerCommand::UpdateInteraction {
            x: f64::from(render::FIRST_SURFACE_OFFSET.0) + 548.0,
            y: f64::from(render::FIRST_SURFACE_OFFSET.1) + 32.0,
        })
        .unwrap();
    commands.send(ServerCommand::EndInteraction).unwrap();
    wait_for_server_commands(&commands);
    let server = stop_controllable_test_server(commands, server_thread);
    let origins = render::surface_origins(server.renderable_surfaces());

    assert_eq!(origins.first().copied(), Some(render::FIRST_SURFACE_OFFSET));
}

#[test]
fn non_browser_client_top_content_click_does_not_start_drag_fallback() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    create_client_toplevel_with_app_id_and_sized_shm_buffer(&socket_path, "kitty", 900, 600)
        .unwrap();
    wait_for_server_commands(&commands);
    commands
        .send(ServerCommand::BeginFrameAction {
            x: f64::from(render::FIRST_SURFACE_OFFSET.0) + 500.0,
            y: f64::from(render::FIRST_SURFACE_OFFSET.1) + 10.0,
        })
        .unwrap();
    commands
        .send(ServerCommand::UpdateInteraction {
            x: f64::from(render::FIRST_SURFACE_OFFSET.0) + 548.0,
            y: f64::from(render::FIRST_SURFACE_OFFSET.1) + 32.0,
        })
        .unwrap();
    commands.send(ServerCommand::EndInteraction).unwrap();
    wait_for_server_commands(&commands);
    let server = stop_controllable_test_server(commands, server_thread);
    let origins = render::surface_origins(server.renderable_surfaces());

    assert_eq!(origins.first().copied(), Some(render::FIRST_SURFACE_OFFSET));
}

#[test]
fn frame_corner_drag_resizes_window_without_client_request() {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);

    let state =
        create_buffered_toplevel_then_frame_corner_resize_drag(&socket_path, &commands).unwrap();
    let _server = stop_controllable_test_server(commands, server_thread);

    assert_eq!(state.toplevel_width, 340);
    assert_eq!(state.toplevel_height, 230);
}
