//! zwp_text_input_v3 + zwp_input_method_v2 + zwp_virtual_keyboard_v1.

use super::*;
use std::fs::File;
use std::os::fd::AsFd;
use std::sync::{Arc, Mutex};
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3 as client_ti_manager, zwp_text_input_v3 as client_ti,
};
use wayland_protocols_misc::zwp_input_method_v2::client::{
    zwp_input_method_keyboard_grab_v2 as client_grab,
    zwp_input_method_manager_v2 as client_im_manager, zwp_input_method_v2 as client_im,
    zwp_input_popup_surface_v2 as client_popup,
};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1 as client_vk_manager, zwp_virtual_keyboard_v1 as client_vk,
};

#[derive(Debug, Clone, PartialEq)]
enum Seen {
    Enter(u32),
    Leave,
    Preedit(Option<String>, i32, i32),
    CommitString(Option<String>),
    Delete(u32, u32),
    Done(u32),
    Activate,
    Deactivate,
    Surrounding(String, u32, u32),
    ContentType(u32, u32),
    ChangeCause(u32),
    ImDone,
    Unavailable,
    GrabKeymap,
    GrabKey(u32, bool),
    PopupRectangle(i32, i32, i32, i32),
}

type Log = Arc<Mutex<Vec<Seen>>>;

fn push(log: &Log, seen: Seen) {
    log.lock().unwrap().push(seen);
}

macro_rules! silent_dispatch {
    ($($interface:ty),*) => {$(
        impl Dispatch<$interface, ()> for RegistryTestState {
            fn event(
                _: &mut Self,
                _: &$interface,
                _: <$interface as wayland_client::Proxy>::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
    )*};
}

silent_dispatch!(
    client_ti_manager::ZwpTextInputManagerV3,
    client_im_manager::ZwpInputMethodManagerV2,
    client_vk_manager::ZwpVirtualKeyboardManagerV1,
    client_vk::ZwpVirtualKeyboardV1
);

impl Dispatch<client_ti::ZwpTextInputV3, Log> for RegistryTestState {
    fn event(
        _: &mut Self,
        _: &client_ti::ZwpTextInputV3,
        event: client_ti::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let seen = match event {
            client_ti::Event::Enter { surface } => Seen::Enter(surface.id().protocol_id()),
            client_ti::Event::Leave { .. } => Seen::Leave,
            client_ti::Event::PreeditString {
                text,
                cursor_begin,
                cursor_end,
            } => Seen::Preedit(text, cursor_begin, cursor_end),
            client_ti::Event::CommitString { text } => Seen::CommitString(text),
            client_ti::Event::DeleteSurroundingText {
                before_length,
                after_length,
            } => Seen::Delete(before_length, after_length),
            client_ti::Event::Done { serial } => Seen::Done(serial),
            _ => return,
        };
        push(log, seen);
    }
}

impl Dispatch<client_im::ZwpInputMethodV2, Log> for RegistryTestState {
    fn event(
        _: &mut Self,
        _: &client_im::ZwpInputMethodV2,
        event: client_im::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let seen = match event {
            client_im::Event::Activate => Seen::Activate,
            client_im::Event::Deactivate => Seen::Deactivate,
            client_im::Event::SurroundingText {
                text,
                cursor,
                anchor,
            } => Seen::Surrounding(text, cursor, anchor),
            client_im::Event::ContentType { hint, purpose } => {
                Seen::ContentType(u32::from(hint), u32::from(purpose))
            }
            client_im::Event::TextChangeCause { cause } => Seen::ChangeCause(u32::from(cause)),
            client_im::Event::Done => Seen::ImDone,
            client_im::Event::Unavailable => Seen::Unavailable,
            _ => return,
        };
        push(log, seen);
    }
}

impl Dispatch<client_grab::ZwpInputMethodKeyboardGrabV2, Log> for RegistryTestState {
    fn event(
        _: &mut Self,
        _: &client_grab::ZwpInputMethodKeyboardGrabV2,
        event: client_grab::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let seen = match event {
            client_grab::Event::Keymap { .. } => Seen::GrabKeymap,
            client_grab::Event::Key { key, state, .. } => Seen::GrabKey(
                key,
                state == WEnum::Value(client_wl_keyboard::KeyState::Pressed),
            ),
            _ => return,
        };
        push(log, seen);
    }
}

struct Peer {
    connection: Connection,
    queue: EventQueue<RegistryTestState>,
    state: RegistryTestState,
}

impl Peer {
    fn sync(&mut self) {
        self.connection.flush().unwrap();
        self.queue.roundtrip(&mut self.state).unwrap();
    }
}

fn connect(socket_path: &PathBuf) -> (Peer, wayland_client::globals::GlobalList) {
    let connection = Connection::from_socket(UnixStream::connect(socket_path).unwrap()).unwrap();
    let (globals, queue) = registry_queue_init::<RegistryTestState>(&connection).unwrap();
    (
        Peer {
            connection,
            queue,
            state: RegistryTestState::default(),
        },
        globals,
    )
}

/// A focused toplevel with a keyboard and one text input.
struct TextField {
    peer: Peer,
    surface_id: u32,
    text_input: client_ti::ZwpTextInputV3,
    log: Log,
    _keep: Vec<Box<dyn std::any::Any>>,
}

impl TextField {
    fn connect(socket_path: &PathBuf, commands: &Sender<ServerCommand>) -> Self {
        let (mut peer, globals) = connect(socket_path);
        let qh = peer.queue.handle();
        let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ()).unwrap();
        let wm_base: client_xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=6, ()).unwrap();
        let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
        let seat: client_wl_seat::WlSeat = globals.bind(&qh, 1..=7, ()).unwrap();
        let manager: client_ti_manager::ZwpTextInputManagerV3 =
            globals.bind(&qh, 1..=2, ()).unwrap();
        let keyboard = seat.get_keyboard(&qh, ());
        let log = Log::default();
        let text_input = manager.get_text_input(&seat, &qh, log.clone());
        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        surface.commit();
        peer.sync();
        commit_test_buffered_surface(&surface, &shm, &qh, 32, 32).unwrap();
        peer.connection.flush().unwrap();
        wait_for_server_commands(commands);
        peer.sync();
        let surface_id = surface.id().protocol_id();
        Self {
            peer,
            surface_id,
            text_input,
            log,
            _keep: vec![
                Box::new(keyboard),
                Box::new(surface),
                Box::new(xdg_surface),
                Box::new(toplevel),
                Box::new(manager),
                Box::new(seat),
            ],
        }
    }

    fn take(&self) -> Vec<Seen> {
        std::mem::take(&mut *self.log.lock().unwrap())
    }
}

struct InputMethod {
    peer: Peer,
    input_method: client_im::ZwpInputMethodV2,
    log: Log,
    grab_log: Log,
    seat: client_wl_seat::WlSeat,
    virtual_keyboards: client_vk_manager::ZwpVirtualKeyboardManagerV1,
    _keep: Vec<Box<dyn std::any::Any>>,
}

impl InputMethod {
    fn connect(socket_path: &PathBuf) -> Self {
        let (mut peer, globals) = connect(socket_path);
        let qh = peer.queue.handle();
        let seat: client_wl_seat::WlSeat = globals.bind(&qh, 1..=7, ()).unwrap();
        let manager: client_im_manager::ZwpInputMethodManagerV2 =
            globals.bind(&qh, 1..=1, ()).unwrap();
        let virtual_keyboards: client_vk_manager::ZwpVirtualKeyboardManagerV1 =
            globals.bind(&qh, 1..=1, ()).unwrap();
        let log = Log::default();
        let input_method = manager.get_input_method(&seat, &qh, log.clone());
        peer.sync();
        Self {
            peer,
            input_method,
            log,
            grab_log: Log::default(),
            seat,
            virtual_keyboards,
            _keep: vec![Box::new(manager)],
        }
    }

    fn grab_keyboard(&mut self) -> client_grab::ZwpInputMethodKeyboardGrabV2 {
        let qh = self.peer.queue.handle();
        let grab = self.input_method.grab_keyboard(&qh, self.grab_log.clone());
        self.peer.sync();
        grab
    }

    fn take(&self) -> Vec<Seen> {
        std::mem::take(&mut *self.log.lock().unwrap())
    }

    fn take_grab(&self) -> Vec<Seen> {
        std::mem::take(&mut *self.grab_log.lock().unwrap())
    }
}

fn spawn_server() -> (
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

fn key(commands: &Sender<ServerCommand>, key: u32, pressed: bool) {
    commands
        .send(ServerCommand::KeyboardKey { key, pressed })
        .unwrap();
    wait_for_server_commands(commands);
}

fn enable(field: &mut TextField, im: &mut InputMethod) {
    field.text_input.enable();
    field
        .text_input
        .set_surrounding_text("olá mundo".to_owned(), 4, 4);
    field.text_input.set_content_type(
        client_ti::ContentHint::Spellcheck,
        client_ti::ContentPurpose::Normal,
    );
    field.text_input.commit();
    field.peer.sync();
    im.peer.sync();
}

#[test]
fn input_method_strings_reach_the_enabled_text_input_of_the_focused_surface() {
    let (commands, server_thread, socket_path) = spawn_server();
    let mut field = TextField::connect(&socket_path, &commands);
    assert_eq!(field.take(), vec![Seen::Enter(field.surface_id)]);
    let mut im = InputMethod::connect(&socket_path);
    assert!(im.take().is_empty(), "nothing is active yet");

    enable(&mut field, &mut im);
    assert_eq!(
        im.take(),
        vec![
            Seen::Activate,
            Seen::Surrounding("olá mundo".to_owned(), 4, 4),
            Seen::ChangeCause(0),
            Seen::ContentType(
                u32::from(client_ti::ContentHint::Spellcheck),
                u32::from(client_ti::ContentPurpose::Normal)
            ),
            Seen::ImDone,
        ]
    );

    im.input_method.set_preedit_string("ç".to_owned(), 0, 2);
    im.input_method.commit(1);
    im.input_method.commit_string("é".to_owned());
    im.input_method.delete_surrounding_text(1, 0);
    im.input_method.commit(1);
    im.peer.sync();
    field.peer.sync();
    assert_eq!(
        field.take(),
        vec![
            Seen::Preedit(Some("ç".to_owned()), 0, 2),
            Seen::Done(1),
            Seen::Delete(1, 0),
            Seen::CommitString(Some("é".to_owned())),
            Seen::Done(1),
        ]
    );

    // A second input method is refused.
    let mut second = InputMethod::connect(&socket_path);
    assert_eq!(second.take(), vec![Seen::Unavailable]);
    // Inert requests and destroying the refused object cannot mutate the
    // primary input method or deliver text to the focused client.
    second.input_method.commit_string("ignored".to_owned());
    second.input_method.commit(1);
    second.peer.sync();
    field.peer.sync();
    assert!(field.take().is_empty());
    second.input_method.destroy();
    second.peer.sync();
    im.input_method.commit_string("primary".to_owned());
    im.input_method.commit(1);
    im.peer.sync();
    field.peer.sync();
    assert_eq!(
        field.take(),
        vec![
            Seen::CommitString(Some("primary".to_owned())),
            Seen::Done(1)
        ]
    );

    field.text_input.disable();
    field.text_input.commit();
    field.peer.sync();
    im.peer.sync();
    assert_eq!(im.take(), vec![Seen::Deactivate, Seen::ImDone]);

    let server = stop_controllable_test_server(commands, server_thread);
    assert_eq!(server.state.compliance_metrics.protocol_errors_total, 0);
}

#[test]
fn text_input_pending_requests_cannot_cross_focus_boundaries() {
    let (commands, server_thread, socket_path) = spawn_server();
    let mut first = TextField::connect(&socket_path, &commands);
    assert_eq!(first.take(), vec![Seen::Enter(first.surface_id)]);
    let first_root = capture_focused_surface_id(&commands).unwrap();
    let mut im = InputMethod::connect(&socket_path);
    first.text_input.enable();
    first.peer.sync();

    let mut second = TextField::connect(&socket_path, &commands);
    let second_root = capture_focused_surface_id(&commands).unwrap();
    assert_ne!(first_root, second_root);
    first.peer.sync();
    assert_eq!(first.take(), vec![Seen::Leave]);
    assert_eq!(second.take(), vec![Seen::Enter(second.surface_id)]);
    // Both a pending enable from the previous focus and requests submitted
    // while unfocused must be ignored, even after the surface regains focus.
    first.text_input.enable();
    first.text_input.commit();
    first.text_input.enable();
    first.peer.sync();
    im.peer.sync();
    assert!(im.take().is_empty());

    commands
        .send(ServerCommand::FocusRootWindow(first_root))
        .unwrap();
    wait_for_server_commands(&commands);
    first.peer.sync();
    second.peer.sync();
    assert_eq!(first.take(), vec![Seen::Enter(first.surface_id)]);
    first.text_input.commit();
    first.peer.sync();
    im.peer.sync();
    assert!(im.take().is_empty());

    enable(&mut first, &mut im);
    assert!(im.take().contains(&Seen::Activate));
    stop_controllable_test_server(commands, server_thread);
}

#[test]
fn input_method_activation_resets_inactive_pending_requests() {
    let (commands, server_thread, socket_path) = spawn_server();
    let mut field = TextField::connect(&socket_path, &commands);
    field.take();
    let mut im = InputMethod::connect(&socket_path);
    im.input_method.commit_string("stale".to_owned());
    im.peer.sync();
    enable(&mut field, &mut im);
    im.take();
    im.input_method.commit(1);
    im.peer.sync();
    field.peer.sync();
    assert_eq!(field.take(), vec![Seen::Done(1)]);
    stop_controllable_test_server(commands, server_thread);
}

#[test]
fn text_input_validates_surrounding_text_and_resets_change_cause() {
    let (commands, server_thread, socket_path) = spawn_server();
    let mut field = TextField::connect(&socket_path, &commands);
    let mut im = InputMethod::connect(&socket_path);
    enable(&mut field, &mut im);
    im.take();
    field
        .text_input
        .set_text_change_cause(client_ti::ChangeCause::Other);
    field.text_input.commit();
    field.peer.sync();
    im.peer.sync();
    assert!(im.take().contains(&Seen::ChangeCause(1)));

    for (text, cursor, anchor) in [
        ("é".to_owned(), 1, 2),
        ("a".to_owned(), -1, 0),
        ("a".to_owned(), 0, 2),
        ("a".repeat(4001), 0, 0),
    ] {
        field.text_input.set_surrounding_text(text, cursor, anchor);
        field.text_input.commit();
        field.peer.sync();
        im.peer.sync();
        let events = im.take();
        assert!(events.contains(&Seen::ChangeCause(0)));
        assert!(events.contains(&Seen::Surrounding("olá mundo".to_owned(), 4, 4)));
    }
    stop_controllable_test_server(commands, server_thread);
}

#[test]
fn keyboard_grab_takes_keys_only_while_a_text_input_is_active() {
    let (commands, server_thread, socket_path) = spawn_server();
    let mut field = TextField::connect(&socket_path, &commands);
    let mut im = InputMethod::connect(&socket_path);
    let _grab = im.grab_keyboard();
    assert_eq!(im.take_grab(), vec![Seen::GrabKeymap]);

    // No active text input: keys go to the focused client.
    key(&commands, 30, true);
    key(&commands, 30, false);
    field.peer.sync();
    im.peer.sync();
    assert_eq!(field.peer.state.keyboard_keys, vec![30, 30]);
    assert!(im.take_grab().is_empty());

    enable(&mut field, &mut im);
    key(&commands, 31, true);
    key(&commands, 31, false);
    field.peer.sync();
    im.peer.sync();
    assert_eq!(field.peer.state.keyboard_keys, vec![30, 30], "grabbed");
    assert_eq!(
        im.take_grab(),
        vec![Seen::GrabKey(31, true), Seen::GrabKey(31, false)]
    );

    // The input method forwards a key back through a virtual keyboard; it
    // reaches the client, not the grab.
    let qh = im.peer.queue.handle();
    let virtual_keyboard = im
        .virtual_keyboards
        .create_virtual_keyboard(&im.seat, &qh, ());
    let (keymap, size, _, _) = test_virtual_keymap("us");
    virtual_keyboard.keymap(1, keymap.as_fd(), size);
    virtual_keyboard.key(0, 32, 1);
    virtual_keyboard.key(0, 32, 0);
    im.peer.sync();
    field.peer.sync();
    assert_eq!(field.peer.state.keyboard_keys, vec![30, 30, 32, 32]);
    assert!(im.take_grab().is_empty());

    // A key pressed while grabbed is released to the grab even after the
    // text input is disabled; new presses go to the client again.
    key(&commands, 33, true);
    field.text_input.disable();
    field.text_input.commit();
    field.peer.sync();
    key(&commands, 33, false);
    key(&commands, 34, true);
    field.peer.sync();
    im.peer.sync();
    assert_eq!(
        im.take_grab(),
        vec![Seen::GrabKey(33, true), Seen::GrabKey(33, false)]
    );
    assert_eq!(field.peer.state.keyboard_keys, vec![30, 30, 32, 32, 34]);

    let server = stop_controllable_test_server(commands, server_thread);
    assert_eq!(server.state.compliance_metrics.protocol_errors_total, 0);
}

fn test_virtual_keymap(layout: &str) -> (File, u32, Vec<u8>, u32) {
    use xkbcommon::xkb;
    let context = xkb::Context::new(xkb::CONTEXT_NO_ENVIRONMENT_NAMES);
    let keymap = xkb::Keymap::new_from_names(
        &context,
        "",
        "",
        layout,
        "",
        None,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .unwrap();
    let text = keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
    let shift = 1u32 << keymap.mod_get_index("Shift");
    let (file, size) = super::super::keyboard::virtual_keymap_file(&text).unwrap();
    let mut bytes = text.into_bytes();
    bytes.push(0);
    (file, size, bytes, shift)
}

#[test]
fn virtual_keyboard_uses_own_map_modifiers_and_restores_physical_state() {
    let (commands, server_thread, socket_path) = spawn_server();
    let mut field = TextField::connect(&socket_path, &commands);
    let physical = field.peer.state.keyboard_keymap_bytes.clone();
    let mut im = InputMethod::connect(&socket_path);
    let qh = im.peer.queue.handle();
    let vk = im
        .virtual_keyboards
        .create_virtual_keyboard(&im.seat, &qh, ());
    let (keymap, size, expected, shift) = test_virtual_keymap("us");
    vk.keymap(1, keymap.as_fd(), size);
    vk.modifiers(shift, 0, 0, 0);
    vk.key(20, 30, 1);
    im.peer.sync();
    field.peer.sync();
    assert_eq!(field.peer.state.keyboard_keymap_bytes, expected);
    assert_eq!(
        field.peer.state.keyboard_mods_depressed.last(),
        Some(&shift)
    );
    assert_eq!(field.peer.state.keyboard_keys, vec![30]);

    // Destruction releases a held virtual key and restores the seat map.
    vk.destroy();
    im.peer.sync();
    field.peer.sync();
    assert_eq!(field.peer.state.keyboard_keymap_bytes, physical);
    assert_eq!(field.peer.state.keyboard_mods_depressed.last(), Some(&0));
    assert_eq!(field.peer.state.keyboard_keys, vec![30, 30]);

    key(&commands, 31, true);
    key(&commands, 31, false);
    field.peer.sync();
    assert_eq!(field.peer.state.keyboard_keys, vec![30, 30, 31, 31]);
    let server = stop_controllable_test_server(commands, server_thread);
    assert_eq!(server.state.compliance_metrics.protocol_errors_total, 0);
}

#[test]
fn virtual_keyboard_rejects_empty_keymap() {
    let (commands, server_thread, socket_path) = spawn_server();
    let mut im = InputMethod::connect(&socket_path);
    let qh = im.peer.queue.handle();
    let vk = im
        .virtual_keyboards
        .create_virtual_keyboard(&im.seat, &qh, ());
    let file = File::open("/dev/null").unwrap();
    vk.keymap(1, file.as_fd(), 0);
    im.peer.connection.flush().unwrap();
    assert!(im.peer.queue.roundtrip(&mut im.peer.state).is_err());
    let _ = stop_controllable_test_server(commands, server_thread);
}

#[test]
fn virtual_keyboard_key_before_keymap_is_a_protocol_error() {
    let (commands, server_thread, socket_path) = spawn_server();
    let mut im = InputMethod::connect(&socket_path);
    let qh = im.peer.queue.handle();
    let virtual_keyboard = im
        .virtual_keyboards
        .create_virtual_keyboard(&im.seat, &qh, ());
    virtual_keyboard.key(0, 30, 1);
    im.peer.connection.flush().unwrap();
    assert!(im.peer.queue.roundtrip(&mut im.peer.state).is_err());
    let _ = stop_controllable_test_server(commands, server_thread);
}

impl Dispatch<client_popup::ZwpInputPopupSurfaceV2, Log> for RegistryTestState {
    fn event(
        _: &mut Self,
        _: &client_popup::ZwpInputPopupSurfaceV2,
        event: client_popup::Event,
        log: &Log,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let client_popup::Event::TextInputRectangle {
            x,
            y,
            width,
            height,
        } = event
        {
            push(log, Seen::PopupRectangle(x, y, width, height));
        }
    }
}

/// Origin of the renderable surface of the given logical size; surfaces of
/// different clients can share a protocol id, so tests match by size.
fn origin_of_size(commands: &Sender<ServerCommand>, size: (u32, u32)) -> Option<(i32, i32)> {
    capture_renderable_surface_snapshot(commands)
        .into_iter()
        .find(|surface| (surface.width, surface.height) == size)
        .map(|surface| (surface.origin_x, surface.origin_y))
}

#[test]
fn input_popup_is_drawn_below_the_text_cursor_only_while_active() {
    let (commands, server_thread, socket_path) = spawn_server();
    let mut field = TextField::connect(&socket_path, &commands);
    let field_origin = origin_of_size(&commands, (32, 32)).expect("field is visible");

    let (mut im, globals) = connect(&socket_path);
    let qh = im.queue.handle();
    let compositor: client_wl_compositor::WlCompositor = globals.bind(&qh, 1..=6, ()).unwrap();
    let shm: client_wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
    let seat: client_wl_seat::WlSeat = globals.bind(&qh, 1..=7, ()).unwrap();
    let manager: client_im_manager::ZwpInputMethodManagerV2 = globals.bind(&qh, 1..=1, ()).unwrap();
    let input_method = manager.get_input_method(&seat, &qh, Log::default());
    let popup_log = Log::default();
    let surface = compositor.create_surface(&qh, ());
    let popup = input_method.get_input_popup_surface(&surface, &qh, popup_log.clone());
    // Committed before any text input is active: kept, not drawn.
    commit_test_buffered_surface(&surface, &shm, &qh, 40, 20).unwrap();
    im.sync();
    wait_for_server_commands(&commands);
    assert_eq!(origin_of_size(&commands, (40, 20)), None);

    field.text_input.enable();
    field.text_input.set_cursor_rectangle(10, 5, 2, 16);
    field.text_input.commit();
    field.peer.sync();
    wait_for_server_commands(&commands);
    im.sync();
    assert_eq!(
        origin_of_size(&commands, (40, 20)),
        Some((field_origin.0 + 10, field_origin.1 + 21))
    );
    assert_eq!(
        popup_log.lock().unwrap().last(),
        Some(&Seen::PopupRectangle(0, -16, 2, 16))
    );

    // The cursor moves: the popup follows; a new buffer keeps its place.
    field.text_input.set_cursor_rectangle(30, 5, 2, 16);
    field.text_input.commit();
    field.peer.sync();
    commit_test_buffered_surface(&surface, &shm, &qh, 60, 20).unwrap();
    im.sync();
    wait_for_server_commands(&commands);
    assert_eq!(
        origin_of_size(&commands, (60, 20)),
        Some((field_origin.0 + 30, field_origin.1 + 21))
    );

    field.text_input.disable();
    field.text_input.commit();
    field.peer.sync();
    wait_for_server_commands(&commands);
    im.sync();
    assert_eq!(origin_of_size(&commands, (60, 20)), None);

    drop((popup, input_method, manager, seat, shm, compositor, surface));
    let server = stop_controllable_test_server(commands, server_thread);
    assert_eq!(server.state.compliance_metrics.protocol_errors_total, 0);
}

#[test]
fn input_popup_flips_above_and_shifts_inside_the_output() {
    use crate::compositor::text_input::place_input_popup;
    let output = Some((0, 0, 1920, 1080));
    // Room below: placed under the cursor.
    let below = place_input_popup((100, 100, 2, 20), Some((200, 50)), output);
    assert_eq!((below.x, below.y), (100, 120));
    assert_eq!(below.cursor, (0, -20, 2, 20));
    // No room below: flipped above.
    let above = place_input_popup((100, 1050, 2, 20), Some((200, 50)), output);
    assert_eq!((above.x, above.y), (100, 1000));
    assert_eq!(above.cursor, (0, 50, 2, 20));
    // Past the right edge: shifted left.
    let shifted = place_input_popup((1900, 100, 2, 20), Some((200, 50)), output);
    assert_eq!((shifted.x, shifted.y), (1720, 120));
    assert_eq!(shifted.cursor, (180, -20, 2, 20));
    // Size unknown: plain placement.
    let unknown = place_input_popup((1900, 1070, 2, 20), None, output);
    assert_eq!((unknown.x, unknown.y), (1900, 1090));
}
