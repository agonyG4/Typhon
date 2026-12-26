//! A client that changes its own window size, with the morph effect selected.

use super::*;
use crate::animation_control::{AnimationConfiguration, AnimationEffect, AnimationSlot};
use crate::presentation_animation::AnimationTime;

struct MorphClient {
    commands: Sender<ServerCommand>,
    server_thread: JoinHandle<OwnCompositorServer>,
    connection: Connection,
    queue: EventQueue<RegistryTestState>,
    state: RegistryTestState,
    shm: client_wl_shm::WlShm,
    surface: client_wl_surface::WlSurface,
    root_surface_id: u32,
}

impl MorphClient {
    /// Maps a 340x560 window that has been on screen.
    fn new(effect: Option<AnimationEffect>) -> Self {
        let socket_name = unique_socket_name();
        let mut server = OwnCompositorServer::bind(&socket_name).unwrap();
        let mut configuration = AnimationConfiguration::default();
        configuration
            .overrides
            .insert(AnimationSlot::WindowOpen, AnimationEffect::None);
        if let Some(effect) = effect {
            configuration
                .overrides
                .insert(AnimationSlot::WindowResize, effect);
        }
        server.set_animation_configuration_for_test(configuration);
        let socket_path = runtime_socket_path(&socket_name);
        let (commands, server_thread) = spawn_controllable_test_server(server);

        let connection =
            Connection::from_socket(UnixStream::connect(&socket_path).unwrap()).unwrap();
        let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
        let qh = queue.handle();
        let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ()).unwrap();
        let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ()).unwrap();
        let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
        let _toplevel = xdg_surface.get_toplevel(&qh, ());
        surface.commit();
        let mut state = RegistryTestState::default();
        queue.roundtrip(&mut state).unwrap();
        commit_test_buffered_surface(&surface, &shm, &qh, 340, 560).unwrap();
        connection.flush().unwrap();
        wait_for_server_commands(&commands);
        queue.roundtrip(&mut state).unwrap();
        let root_surface_id = capture_focused_surface_id(&commands).expect("mapped window");

        let mut client = Self {
            commands,
            server_thread,
            connection,
            queue,
            state,
            shm,
            surface,
            root_surface_id,
        };
        client.present();
        client
    }

    fn inspect<T: Send + 'static>(
        &self,
        inspect: impl Fn(&mut OwnCompositorServer) -> T + Send + Sync + 'static,
    ) -> T {
        let (reply, receiver) = mpsc::channel();
        self.commands
            .send(ServerCommand::Inspect(Arc::new(move |server| {
                let _ = reply.send(inspect(server));
            })))
            .unwrap();
        wait_for_server_commands(&self.commands);
        receiver.recv_timeout(Duration::from_secs(1)).unwrap()
    }

    fn present(&mut self) {
        let root = self.root_surface_id;
        self.inspect(move |server| {
            let geometry = server
                .state
                .current_visual_root_window_geometry(root)
                .expect("window geometry");
            let rect = server
                .state
                .presentation_rect_for_geometry(root, geometry)
                .expect("window rectangle");
            server.publish_presented_window_geometry(1, PresentedWindowGeometry::new(root, rect));
        });
    }

    /// Commits these sizes one after the other, without waiting in between.
    fn resize_itself(&mut self, sizes: &[(usize, usize)]) {
        let qh = self.queue.handle();
        for &(width, height) in sizes {
            commit_test_buffered_surface(&self.surface, &self.shm, &qh, width, height).unwrap();
        }
        self.connection.flush().unwrap();
        self.queue.roundtrip(&mut self.state).unwrap();
        wait_for_server_commands(&self.commands);
    }

    fn morphs(&self) -> Vec<ResizeMorphSample> {
        self.inspect(|server| {
            let now = AnimationTime::monotonic_now().unwrap();
            let sample = server.state.presentation_scene_sample_at(now);
            server.resize_morph_samples(&sample)
        })
    }

    fn stop(self) {
        stop_controllable_test_server(self.commands, self.server_thread);
    }
}

#[test]
fn a_window_that_changes_its_own_size_morphs_from_the_old_one() {
    let mut client = MorphClient::new(Some(AnimationEffect::GeometryMorph));
    client.resize_itself(&[(600, 560)]);

    let morphs = client.morphs();
    assert_eq!(morphs.len(), 1);
    let morph = morphs[0];
    assert_eq!(morph.root_surface_id, client.root_surface_id);
    assert_eq!(morph.target_size, (600.0, 560.0));
    assert_eq!(morph.source_rect.width(), 340.0);
    assert!((0.0..1.0).contains(&morph.elapsed), "{morph:?}");
    assert!(morph.presented_rect.width() > 339.0, "{morph:?}");
    client.stop();
}

#[test]
fn a_window_that_changes_its_own_size_does_not_animate_by_default() {
    let mut client = MorphClient::new(None);
    client.resize_itself(&[(600, 560)]);
    assert!(client.morphs().is_empty());
    let root = client.root_surface_id;
    let active = client.inspect(move |server| {
        server
            .state
            .presentation_scene_node_id_for_root(root)
            .is_some_and(|node| server.state.presentation_animator.has_geometry_track(node))
    });
    assert!(!active);
    client.stop();
}

#[test]
fn a_window_animating_its_own_size_is_left_alone() {
    let mut client = MorphClient::new(Some(AnimationEffect::GeometryMorph));
    client.resize_itself(&[(360, 560), (380, 560), (400, 560), (420, 560)]);
    assert!(client.morphs().is_empty());
    client.stop();
}

#[test]
fn returning_to_a_size_configured_earlier_still_morphs() {
    let mut client = MorphClient::new(Some(AnimationEffect::GeometryMorph));
    // The window already has the size of its last configure, and a change of
    // focus repeated that configure under a new serial.
    let root = client.root_surface_id;
    client.inspect(move |server| {
        server
            .state
            .xdg_configure_serials
            .get_mut(&root)
            .expect("configure serials")
            .latest_size = Some((340, 560));
    });
    client.resize_itself(&[(600, 560)]);
    assert_eq!(client.morphs().len(), 1);
    std::thread::sleep(Duration::from_millis(150));
    client.present();
    client.resize_itself(&[(340, 560)]);
    let morphs = client.morphs();
    assert_eq!(morphs.len(), 1);
    assert_eq!(morphs[0].target_size, (340.0, 560.0));
    client.stop();
}
