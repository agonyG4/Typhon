//! Agent input reaches a window without moving the user's focus.

use super::*;
use crate::control::{ControlCommand, ControlResponse};
use serde_json::{Value, json};

struct Client {
    connection: Connection,
    queue: EventQueue<RegistryTestState>,
    state: RegistryTestState,
}

impl Client {
    /// A mapped toplevel with a keyboard and a pointer.
    fn map(socket_path: &PathBuf, app_id: &str) -> Self {
        let connection =
            Connection::from_socket(UnixStream::connect(socket_path).unwrap()).unwrap();
        let (globals, mut queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
        let qh = queue.handle();
        let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ()).unwrap();
        let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ()).unwrap();
        let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
        let seat: client_wl_seat::WlSeat = globals.bind(&qh, 1..=7, ()).unwrap();
        let _keyboard = seat.get_keyboard(&qh, ());
        let _pointer = seat.get_pointer(&qh, ());
        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        toplevel.set_app_id(app_id.to_string());
        surface.commit();
        let mut state = RegistryTestState::default();
        queue.roundtrip(&mut state).unwrap();
        commit_test_buffered_surface(&surface, &shm, &qh, 32, 32).unwrap();
        queue.roundtrip(&mut state).unwrap();
        Self {
            connection,
            queue,
            state,
        }
    }

    fn sync(&mut self) -> &RegistryTestState {
        self.connection.flush().unwrap();
        self.queue.roundtrip(&mut self.state).unwrap();
        &self.state
    }
}

fn on_server<T: Send + 'static>(
    commands: &Sender<ServerCommand>,
    act: impl Fn(&mut OwnCompositorServer) -> T + Send + Sync + 'static,
) -> T {
    let (reply, receiver) = mpsc::channel();
    commands
        .send(ServerCommand::Inspect(Arc::new(move |server| {
            reply.send(act(server)).unwrap();
        })))
        .unwrap();
    receiver.recv_timeout(Duration::from_secs(2)).unwrap()
}

/// Runs one `agent.*` command and returns its result or error message.
fn agent(
    commands: &Sender<ServerCommand>,
    command: ControlCommand,
    args: Value,
    now_ns: u64,
) -> Result<Value, String> {
    let response: ControlResponse = on_server(commands, move |server| {
        server.dispatch_agent_control(1, command, args.clone(), now_ns)
    });
    match response.error {
        Some(error) => Err(error.message),
        None => Ok(response.result.expect("result")),
    }
}

/// The granted windows, as `(id, app_id, user_busy)`.
fn windows(commands: &Sender<ServerCommand>) -> Vec<(u64, String, bool)> {
    agent(commands, ControlCommand::AgentWindows, json!({}), 1).expect("windows")["windows"]
        .as_array()
        .expect("array")
        .iter()
        .map(|window| {
            (
                window["id"].as_u64().expect("id"),
                window["app_id"].as_str().expect("app id").to_string(),
                window["user_busy"].as_bool().expect("busy"),
            )
        })
        .collect()
}

fn grant(commands: &Sender<ServerCommand>, app_id: &'static str) {
    agent(
        commands,
        ControlCommand::AgentAllow,
        json!({"app_id": app_id}),
        1,
    )
    .expect("request");
    let granted = on_server(commands, |server| server.agent_confirm_grant(2));
    assert_eq!(granted.as_deref(), Some(app_id));
}

/// Enter and leave must strictly alternate, or a client saw two enters.
fn assert_focus_events_alternate(log: &[&str]) {
    let mut entered = false;
    for event in log {
        match *event {
            "keyboard_enter" => {
                assert!(!entered, "second enter without leave: {log:?}");
                entered = true;
            }
            "keyboard_leave" => {
                assert!(entered, "leave without enter: {log:?}");
                entered = false;
            }
            "keyboard_key" => assert!(entered, "key while not entered: {log:?}"),
            _ => {}
        }
    }
}

fn start() -> (
    Sender<ServerCommand>,
    JoinHandle<OwnCompositorServer>,
    PathBuf,
) {
    let socket_name = unique_socket_name();
    let server = OwnCompositorServer::bind(&socket_name).unwrap();
    let socket_path = runtime_socket_path(&socket_name);
    let (commands, server_thread) = spawn_controllable_test_server(server);
    (commands, server_thread, socket_path)
}

#[test]
fn nothing_is_reachable_until_the_user_confirms() {
    let (commands, server_thread, socket_path) = start();
    let mut target = Client::map(&socket_path, "agent.target");
    let _user = Client::map(&socket_path, "agent.user");
    let type_into = |window: u64| json!({"window": window, "text": "a"});

    assert!(windows(&commands).is_empty());
    // Ids are small and guessable, so refusal must not depend on listing.
    for id in 1..=2 {
        assert_eq!(
            agent(&commands, ControlCommand::AgentType, type_into(id), 1),
            Err("not_granted".to_string())
        );
    }
    // A request alone grants nothing, and cannot be swapped while pending.
    let allow = |app_id: &str, now_ns| {
        agent(
            &commands,
            ControlCommand::AgentAllow,
            json!({"app_id": app_id}),
            now_ns,
        )
    };
    assert!(allow("agent.target", 1).is_ok());
    assert!(windows(&commands).is_empty());
    assert_eq!(
        allow("agent.user", 2),
        Err("request_already_pending".to_string())
    );
    assert_eq!(
        allow("org.kde.polkit-agent", 2),
        Err("application_not_grantable".to_string())
    );
    // Revoking does not cancel the request, so it cannot be swapped that way.
    agent(&commands, ControlCommand::AgentRevoke, json!({}), 2).expect("revoke");
    assert_eq!(
        allow("agent.user", 2),
        Err("request_already_pending".to_string())
    );
    // An expired request cannot be confirmed.
    let late = on_server(&commands, |server| server.agent_confirm_grant(u64::MAX));
    assert_eq!(late, None);

    grant(&commands, "agent.target");
    let listed = windows(&commands);
    assert_eq!(listed.len(), 1, "only the granted application is visible");
    assert_eq!(listed[0].1, "agent.target");

    // The stop binding also cancels whatever is pending.
    assert!(allow("agent.user", u64::MAX / 2).is_ok());
    on_server(&commands, |server| server.agent_stop());
    assert!(windows(&commands).is_empty());
    let after_stop = on_server(&commands, |server| server.agent_confirm_grant(2));
    assert_eq!(after_stop, None);
    assert!(target.sync().keyboard_keys.is_empty());
    let _ = stop_controllable_test_server(commands, server_thread);
}

#[test]
fn agent_input_reaches_an_unfocused_window_and_yields_to_the_user() {
    let (commands, server_thread, socket_path) = start();
    let mut target = Client::map(&socket_path, "agent.target");
    let mut user = Client::map(&socket_path, "agent.user");
    grant(&commands, "agent.user");
    grant(&commands, "agent.target");
    let listed = windows(&commands);
    let id = |app_id: &str| {
        listed
            .iter()
            .find(|window| window.1 == app_id)
            .expect("listed")
            .0
    };
    let (target_id, user_id) = (id("agent.target"), id("agent.user"));
    let type_into = |window: u64| json!({"window": window, "text": "a"});

    assert_eq!(
        agent(&commands, ControlCommand::AgentType, type_into(user_id), 1),
        Err("client_busy".to_string())
    );
    assert_eq!(
        agent(
            &commands,
            ControlCommand::AgentType,
            type_into(target_id),
            1
        ),
        Ok(json!({}))
    );
    assert_eq!(target.sync().keyboard_keys, vec![30, 30]);
    assert!(user.sync().keyboard_keys.is_empty());
    assert_eq!(user.state.keyboard_leave_count, 0, "the user keeps focus");

    // The user moves to the window the agent is entered on.
    on_server(&commands, |server| {
        assert!(server.activate_application_window("agent.target"));
    });
    let state = target.sync();
    assert_focus_events_alternate(&state.keyboard_event_log);
    assert_ne!(state.keyboard_event_log.last(), Some(&"keyboard_leave"));
    // The user's keymap is back before the user's own focus arrives.
    let keymaps = state
        .keyboard_event_log
        .iter()
        .filter(|event| **event == "keyboard_keymap")
        .count();
    assert_eq!(keymaps, 3, "initial, agent, restored");
    assert_eq!(
        agent(
            &commands,
            ControlCommand::AgentType,
            type_into(target_id),
            1
        ),
        Err("client_busy".to_string())
    );

    let _ = stop_controllable_test_server(commands, server_thread);
}

#[test]
fn the_agent_shows_its_own_pointer_while_it_acts() {
    const SECOND_NS: u64 = 1_000_000_000;
    let (commands, server_thread, socket_path) = start();
    let _target = Client::map(&socket_path, "agent.target");
    // Takes the user's focus, which the agent never shares.
    let _user = Client::map(&socket_path, "agent.user");
    grant(&commands, "agent.target");
    let id = windows(&commands)[0].0;
    // One closure: the server loop also ticks, with the real clock.
    on_server(&commands, move |server| {
        let now = crate::presentation_animation::AnimationTime::monotonic_now()
            .expect("clock")
            .as_nanos();
        let pointer = |server: &OwnCompositorServer| {
            server
                .agent_pointer_overlay()
                .map(|(surface, _)| (surface.surface_id, surface.placement))
        };
        let at = json!({"window": id, "x": 4.0, "y": 6.0});
        assert_eq!(pointer(server), None, "no pointer before the agent acts");

        let moved = server.dispatch_agent_control(1, ControlCommand::AgentMove, at.clone(), now);
        let duration_ms = moved.result.expect("moved")["duration_ms"].as_u64();
        assert!(
            duration_ms.expect("duration") > 0,
            "the first move glides in"
        );
        let start = pointer(server).expect("shown");
        assert_eq!(start.0, crate::compositor::AGENT_POINTER_SURFACE_ID);
        assert!(
            server
                .renderable_surfaces()
                .iter()
                .all(|surface| surface.surface_id != start.0),
            "clients, hit testing and window lists never see it"
        );

        assert!(
            server.progress_surface_pacing(now + SECOND_NS).unwrap(),
            "arriving redraws"
        );
        assert_ne!(pointer(server).expect("still shown"), start);
        let synced = server.surface_resource_sync_states([start.0])[0];
        assert!(
            synced.authoritative,
            "the texture is not uploaded every frame"
        );
        server
            .progress_surface_pacing(now + 60 * SECOND_NS)
            .unwrap();
        assert_eq!(pointer(server), None, "it goes away when idle");

        server.dispatch_agent_control(2, ControlCommand::AgentClick, at, now + 61 * SECOND_NS);
        assert!(pointer(server).is_some());
        server.agent_stop();
        assert_eq!(pointer(server), None, "the stop binding removes it");
    });

    let _ = stop_controllable_test_server(commands, server_thread);
}
