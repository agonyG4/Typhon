//! A client that leaves resize configures unanswered must not hold the window
//! edge back from the pointer.

use super::*;

/// Longer than `ResizeConfigureLead::stall_limit` with no output attached.
const PAST_STALL_LIMIT: Duration = Duration::from_millis(80);
const START: (i32, i32, u32, u32) = (0, 0, 300, 200);

/// Frame and content of the only window, relative to its first position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Probe {
    frame: (i32, i32, u32, u32),
    content: (i32, i32, u32, u32),
    previewed: bool,
}

struct Drag {
    server: Option<std::thread::JoinHandle<OwnCompositorServer>>,
    commands: Sender<ServerCommand>,
    connection: Connection,
    queue: EventQueue<RegistryTestState>,
    qh: QueueHandle<RegistryTestState>,
    shm: client_wl_shm::WlShm,
    surface: client_wl_surface::WlSurface,
    _xdg: (
        client_xdg_surface::XdgSurface,
        client_xdg_toplevel::XdgToplevel,
    ),
    state: RegistryTestState,
    grab: (f64, f64),
}

impl Drag {
    /// Maps a 300x200 window and grabs its frame at `grab`, relative to the
    /// window's origin.
    fn begin(grab: (i32, i32)) -> Self {
        let socket_name = unique_socket_name();
        let mut server = OwnCompositorServer::bind(&socket_name).unwrap();
        server.set_resize_visual_client_led_for_test(true);
        let socket_path = runtime_socket_path(&socket_name);
        let (commands, server) = spawn_controllable_test_server(server);
        let connection =
            Connection::from_socket(UnixStream::connect(socket_path).unwrap()).unwrap();
        let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
        let qh = queue.handle();
        let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ()).unwrap();
        let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ()).unwrap();
        let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
        let (surface, xdg_surface, toplevel) =
            create_test_buffered_toplevel(&compositor, &wm_base, &shm, &qh, 300, 200).unwrap();
        surface.commit();
        connection.flush().unwrap();
        let mut state = RegistryTestState::default();
        queue.roundtrip(&mut state).unwrap();

        let offset = render::FIRST_SURFACE_OFFSET;
        let grab = (f64::from(offset.0 + grab.0), f64::from(offset.1 + grab.1));
        commands
            .send(ServerCommand::BeginFrameAction {
                x: grab.0,
                y: grab.1,
            })
            .unwrap();
        Self {
            server: Some(server),
            commands,
            connection,
            queue,
            qh,
            shm,
            surface,
            _xdg: (xdg_surface, toplevel),
            state,
            grab,
        }
    }

    /// Moves the pointer to `delta` from the grab and draws a frame.
    fn drag_to(&self, delta: (i32, i32)) -> Probe {
        self.commands
            .send(ServerCommand::UpdateInteraction {
                x: self.grab.0 + f64::from(delta.0),
                y: self.grab.1 + f64::from(delta.1),
            })
            .unwrap();
        self.commands.send(ServerCommand::PresentFrame).unwrap();
        self.probe()
    }

    fn inspect<T: Send + 'static>(
        &self,
        read: impl Fn(&mut OwnCompositorServer) -> T + Send + Sync + 'static,
    ) -> T {
        let (reply, receiver) = mpsc::channel();
        self.commands
            .send(ServerCommand::Inspect(Arc::new(move |server| {
                let _ = reply.send(read(server));
            })))
            .unwrap();
        receiver.recv_timeout(Duration::from_secs(5)).unwrap()
    }

    fn probe(&self) -> Probe {
        self.inspect(|server| {
            let offset = render::FIRST_SURFACE_OFFSET;
            let surface = &server.renderable_surfaces()[0];
            let origin = render::surface_origins(server.renderable_surfaces())[0];
            let content = (
                origin.0 - offset.0,
                origin.1 - offset.1,
                surface.width,
                surface.height,
            );
            let clip = surface.visual_clip.as_ref().map(|clip| {
                let clip = clip.logical_target();
                (
                    clip.x() - offset.0,
                    clip.y() - offset.1,
                    clip.width(),
                    clip.height(),
                )
            });
            Probe {
                frame: clip.unwrap_or(content),
                content,
                previewed: clip.is_some(),
            }
        })
    }

    /// Reads the configures the client has been ignoring and answers the last.
    fn client_commits_configured_size(&mut self) -> Probe {
        self.queue.roundtrip(&mut self.state).unwrap();
        let (width, height) = (self.state.toplevel_width, self.state.toplevel_height);
        commit_test_buffered_surface(
            &self.surface,
            &self.shm,
            &self.qh,
            width as usize,
            height as usize,
        )
        .unwrap();
        self.connection.flush().unwrap();
        self.queue.roundtrip(&mut self.state).unwrap();
        self.probe()
    }

    fn release(&self) {
        self.commands.send(ServerCommand::EndInteraction).unwrap();
        wait_for_server_commands(&self.commands);
    }
}

impl Drop for Drag {
    fn drop(&mut self) {
        let _ = self.commands.send(ServerCommand::Stop);
        if let Some(server) = self.server.take() {
            let _ = server.join();
        }
    }
}

/// `START` with the edges under `grab` moved by `delta`.
fn dragged(grab: (i32, i32), delta: (i32, i32)) -> (i32, i32, u32, u32) {
    let axis = |grab: i32, size: u32, delta: i32| {
        if grab < 0 {
            (delta, size.strict_add_signed(-delta))
        } else if grab > size as i32 {
            (0, size.strict_add_signed(delta))
        } else {
            (0, size)
        }
    };
    let (x, width) = axis(grab.0, START.2, delta.0);
    let (y, height) = axis(grab.1, START.3, delta.1);
    (x, y, width, height)
}

const LEFT: (i32, i32) = (-3, 100);
const RIGHT: (i32, i32) = (303, 100);
const BOTTOM: (i32, i32) = (150, 203);
const BOTTOM_LEFT: (i32, i32) = (-3, 203);

#[test]
fn edge_follows_the_pointer_when_the_client_never_answers() {
    for grab in [LEFT, RIGHT, BOTTOM, BOTTOM_LEFT] {
        let drag = Drag::begin(grab);
        // Within the limit the window still waits for the client.
        assert_eq!(drag.drag_to((-20, -20)).frame, START, "grab {grab:?}");
        std::thread::sleep(PAST_STALL_LIMIT);
        // Well past the configures the client may have in flight.
        for step in [30, 60, 20, -20, -50, -40, 45] {
            let probe = drag.drag_to((step, step));
            assert_eq!(probe.frame, dragged(grab, (step, step)), "grab {grab:?}");
            // The stale content does not slide along with the dragged edge.
            assert_eq!(probe.content, START, "grab {grab:?}");
        }
    }
}

#[test]
fn the_frame_can_be_hit_where_it_is_drawn_while_the_content_lags() {
    for (grab, delta) in [(LEFT, (-60, 0)), (LEFT, (60, 0)), (BOTTOM_LEFT, (60, -40))] {
        let drag = Drag::begin(grab);
        drag.drag_to((-20, -20));
        std::thread::sleep(PAST_STALL_LIMIT);
        let frame = drag.drag_to(delta).frame;
        assert_eq!(frame, dragged(grab, delta));
        let root = drag.inspect(|server| server.renderable_surfaces()[0].surface_id);
        let origin = drag.inspect(move |server| {
            let content = render::surface_origins(server.renderable_surfaces())[0];
            server.state.window_frame_origin(root, content)
        });
        let offset = render::FIRST_SURFACE_OFFSET;
        assert_eq!(
            (origin.0 - offset.0, origin.1 - offset.1),
            (frame.0, frame.1),
            "grab {grab:?}"
        );
    }
}

#[test]
fn edge_catches_up_with_a_pointer_that_stopped() {
    let drag = Drag::begin(LEFT);
    // Taken before the drag, so a slow machine does not pass the limit here.
    let start = Instant::now();
    assert_eq!(drag.drag_to((-40, 0)).frame, START);

    let deadline = drag
        .inspect(move |server| server.service_resize_stall(start))
        .expect("an unanswered configure arms the takeover");
    assert_eq!(drag.probe().frame, START);

    let (again, before, after) = drag.inspect(move |server| {
        let before = server.render_generation();
        let again = server.service_resize_stall(deadline);
        (again, before, server.render_generation())
    });
    assert_eq!(again, None);
    assert!(after > before, "the takeover has to be drawn");
    assert_eq!(drag.probe().frame, dragged(LEFT, (-40, 0)));
}

#[test]
fn late_commits_land_on_the_fixed_edge_and_end_at_the_pointer_size() {
    for grab in [LEFT, RIGHT, BOTTOM, BOTTOM_LEFT] {
        let mut drag = Drag::begin(grab);
        drag.drag_to((-20, -20));
        std::thread::sleep(PAST_STALL_LIMIT);
        drag.drag_to((-50, 40));
        assert!(drag.probe().previewed);

        // Mid-drag the late content fills in under a frame that stays put.
        let caught_up = drag.client_commits_configured_size();
        let target = dragged(grab, (-50, 40));
        assert_eq!((caught_up.frame, caught_up.content), (target, target));

        // The pointer goes on; the content is anchored to the fixed edge.
        let ahead = drag.drag_to((-70, 60));
        assert_eq!(ahead.frame, dragged(grab, (-70, 60)));
        assert_eq!(ahead.content, target);

        drag.release();
        assert_eq!(drag.probe().frame, ahead.frame);
        let settled = drag.client_commits_configured_size();
        assert_eq!(settled.content, ahead.frame, "grab {grab:?}");
        assert!(!settled.previewed);
        assert!(
            !drag
                .state
                .toplevel_has_state(client_xdg_toplevel::State::Resizing)
        );
    }
}

#[test]
fn a_frame_that_outgrew_its_content_is_filled_until_the_client_returns() {
    let mut drag = Drag::begin(RIGHT);
    drag.drag_to((20, 0));
    std::thread::sleep(PAST_STALL_LIMIT);
    let fill = |drag: &Drag| {
        drag.inspect(|server| {
            let surface = &server.renderable_surfaces()[0];
            let (content, filled) = surface.visual_clip.as_ref()?.edge_fill_targets()?;
            Some((content.width(), filled.width()))
        })
    };
    drag.drag_to((60, 0));
    assert_eq!(fill(&drag), Some((START.2, START.2 + 60)));
    drag.drag_to((-60, 0));
    assert_eq!(fill(&drag), None);
    drag.drag_to((60, 0));
    drag.client_commits_configured_size();
    assert_eq!(fill(&drag), None);
}

#[test]
fn a_client_that_answers_in_time_keeps_leading_the_frame() {
    let mut drag = Drag::begin(LEFT);
    let start = Instant::now();
    let mut shown = START;
    let mut step = 0;
    // The drag lasts longer than the limit; no single answer does.
    while start.elapsed() < PAST_STALL_LIMIT * 2 {
        step -= 1;
        let before = Instant::now();
        let delta = (-10 + step % 50, 0);
        let probe = drag.drag_to(delta);
        if before.elapsed() > Duration::from_millis(40) {
            // The machine stalled, not the client.
            return;
        }
        assert_eq!((probe.frame, probe.previewed), (shown, false));
        shown = dragged(LEFT, delta);
        assert_eq!(drag.client_commits_configured_size().content, shown);
        assert_eq!(
            drag.inspect(|server| server.service_resize_stall(Instant::now())),
            None,
            "an answered client is not on the clock"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}
