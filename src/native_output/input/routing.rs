use oblivion_one::wm::{SpecialWorkspaceId, WorkspaceId};
use super::*;
use crate::native_output::kms_worker::KmsWorkerQuiesceHandle;
use crate::native_output::runtime::{
    NativePointerConstraintBackendAction, NativePointerTimingPoint, NativePointerTransitionContext,
    capture_timing_point,
};
use crate::system_action::AstreaSystemActionBatch;
use ::input::AsRaw;
use oblivion_one::compositor::KeyboardLeds;
use oblivion_one::pointer_control::PointerConfiguration;
use oblivion_one::compositor::{
    InteractionUpdateOutcome, PointerRestoreDecision, PointerWarpOrigin,
};

#[inline]
fn libinput_event_type_is_pending(event_type: ::input::ffi::libinput_event_type) -> bool {
    event_type != ::input::ffi::libinput_event_type_LIBINPUT_EVENT_NONE
}

#[cfg(test)]
mod keyboard_registry_tests {
    use super::*;

    #[test]
    fn removed_backend_identity_gets_a_fresh_runtime_keyboard_id() {
        let mut allocator = KeyboardDeviceIdAllocator::default();
        let mut registry = KeyboardDeviceRegistry::<u32>::default();
        let first = registry.register(7, &mut allocator).unwrap();
        assert_eq!(registry.register(7, &mut allocator), Some(first));
        assert_eq!(registry.remove(&7), Some(first));

        let replacement = registry.register(7, &mut allocator).unwrap();
        assert_ne!(replacement, first);
        assert_ne!(replacement.get(), 0);
    }
}

fn libinput_queue_has_event(input: &::input::Libinput) -> bool {
    // `Libinput::next` consumes the internal queue, while dispatch only
    // populates it.  Check the queue directly at the bounded-drain boundary
    // so a continuation can consume it without dispatching again.
    let event_type = unsafe { ::input::ffi::libinput_next_event_type(input.as_raw() as *mut _) };
    libinput_event_type_is_pending(event_type)
}

pub(crate) enum NativeInputEventFds<'a> {
    Libinput(Option<RawFd>),
    Threaded([Option<RawFd>; 2]),
    Raw(std::slice::Iter<'a, NativeInputDevice>),
}

fn poll_native_input_fds(poll_fds: &mut [libc::pollfd]) -> io::Result<bool> {
    poll_input_fds(poll_fds, false)
}

fn poll_raw_input_fds(poll_fds: &mut [libc::pollfd]) -> io::Result<bool> {
    poll_input_fds(poll_fds, true)
}

fn poll_input_fds(
    poll_fds: &mut [libc::pollfd],
    service_terminal_readiness: bool,
) -> io::Result<bool> {
    if poll_fds.is_empty() {
        return Ok(false);
    }

    let ready = loop {
        let result =
            unsafe { libc::poll(poll_fds.as_mut_ptr(), poll_fds.len() as libc::nfds_t, 0) };
        if result >= 0 {
            break result;
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(error);
    };
    if ready == 0 {
        return Ok(false);
    }

    let terminal_events =
        (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL | libc::POLLRDHUP) as libc::c_short;
    let readable = libc::POLLIN as libc::c_short;
    Ok(poll_fds.iter().any(|poll_fd| {
        if service_terminal_readiness {
            poll_fd.revents & (terminal_events | readable) != 0
        } else {
            poll_fd.revents & terminal_events == 0 && poll_fd.revents & readable != 0
        }
    }))
}

fn libinput_poll_fd(input: &::input::Libinput) -> libc::pollfd {
    libc::pollfd {
        fd: input.as_fd().as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    }
}

impl Iterator for NativeInputEventFds<'_> {
    type Item = RawFd;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Libinput(fd) => fd.take(),
            Self::Threaded(fds) => fds.iter_mut().find_map(Option::take),
            Self::Raw(devices) => devices.next().map(|device| device.file.as_raw_fd()),
        }
    }
}

impl NativeInputBackend {
    pub(crate) fn open(
        plan: NativeInputBackendPlan,
        output_width: u32,
        output_height: u32,
        seat_session: Option<NativeSeatSession>,
    ) -> io::Result<Self> {
        let mut last_error = None;
        for candidate in plan.candidates() {
            match Self::open_kind(candidate, output_width, output_height, seat_session.clone()) {
                Ok(backend) => return Ok(backend),
                Err(error) => {
                    eprintln!(
                        "native input: {} backend failed: {error}",
                        candidate.as_str()
                    );
                    last_error = Some(error);
                }
            }
        }
        Err(last_error.unwrap_or_else(|| {
            io::Error::other(
                "native input unavailable: no libseat/libinput backend or readable raw evdev fallback",
            )
        }))
    }

    pub(crate) fn open_kind(
        kind: NativeInputBackendKind,
        output_width: u32,
        output_height: u32,
        seat_session: Option<NativeSeatSession>,
    ) -> io::Result<Self> {
        match kind {
            NativeInputBackendKind::LibseatLibinputUdev => {
                let session = seat_session.ok_or_else(|| {
                    io::Error::other("libseat/libinput requested but no active seat session exists")
                })?;
                if std::env::var_os("TYPHON_THREADED_INPUT").is_none_or(|v| v == "1") {
                    match ThreadedDirectInput::open_seat(output_width, output_height, session.clone()) {
                        Ok(worker) => return Ok(Self::ThreadedDirect(worker)),
                        Err(error) => eprintln!("native input: threaded libseat fallback: {error}"),
                    }
                }
                let backend = LibinputInputBackend::open_with_libseat(
                    session,
                    "seat0",
                    output_width,
                    output_height,
                )?;
                backend.ensure_initial_devices()?;
                Ok(Self::LibseatLibinput(backend))
            }
            NativeInputBackendKind::DirectLibinputUdev => {
                if std::env::var_os("TYPHON_THREADED_INPUT").is_none_or(|v| v == "1") {
                    match ThreadedDirectInput::open(output_width, output_height) {
                        Ok(worker) => return Ok(Self::ThreadedDirect(worker)),
                        Err(error) => eprintln!("native input: threaded direct fallback: {error}"),
                    }
                }
                let backend =
                    LibinputInputBackend::open_direct("seat0", output_width, output_height)?;
                backend.ensure_initial_devices()?;
                Ok(Self::DirectLibinput(backend))
            }
            NativeInputBackendKind::RawEvdev => {
                Ok(Self::RawEvdev(NativeInputDevices::open_readable()))
            }
            NativeInputBackendKind::Unavailable => {
                Err(io::Error::other("native input backend is unavailable"))
            }
        }
    }

    pub(crate) const fn kind(&self) -> NativeInputBackendKind {
        match self {
            Self::LibseatLibinput(_) => NativeInputBackendKind::LibseatLibinputUdev,
            Self::ThreadedDirect(worker) if worker.uses_libseat() => NativeInputBackendKind::LibseatLibinputUdev,
            Self::DirectLibinput(_) | Self::ThreadedDirect(_) => NativeInputBackendKind::DirectLibinputUdev,
            Self::RawEvdev(_) => NativeInputBackendKind::RawEvdev,
        }
    }

    pub(crate) fn reconfigure_output_dimensions(&mut self, width: u32, height: u32) {
        match self {
            Self::LibseatLibinput(backend) | Self::DirectLibinput(backend) => {
                backend.output_width = width.max(1);
                backend.output_height = height.max(1);
            }
            Self::ThreadedDirect(backend) => backend.reconfigure(width, height),
            Self::RawEvdev(_) => {}
        }
    }

    pub(crate) fn event_fds(&self) -> NativeInputEventFds<'_> {
        match self {
            Self::LibseatLibinput(backend) | Self::DirectLibinput(backend) => {
                NativeInputEventFds::Libinput(Some(backend.input.as_fd().as_raw_fd()))
            }
            Self::ThreadedDirect(backend) => NativeInputEventFds::Threaded([Some(backend.event_fd()), backend.broker_fd()]),
            Self::RawEvdev(backend) => NativeInputEventFds::Raw(backend.devices.iter()),
        }
    }

    /// Query native input readiness without consulting or advancing the global
    /// reactor's ready list.  The backend owns the exact input registrations,
    /// so this is the semantic readiness authority for input gates.
    pub(crate) fn ready_nonblocking(&mut self) -> io::Result<bool> {
        match self {
            Self::LibseatLibinput(backend) | Self::DirectLibinput(backend) => {
                backend.ready_nonblocking()
            }
            Self::ThreadedDirect(backend) => backend.ready_nonblocking(),
            Self::RawEvdev(backend) => backend.ready_nonblocking(),
        }
    }

    /// Raw evdev has no acceleration or scroll configuration to set.
    pub(crate) fn set_pointer_configuration(&mut self, configuration: PointerConfiguration) {
        match self {
            Self::LibseatLibinput(backend) | Self::DirectLibinput(backend) => {
                backend.set_pointer_configuration(configuration);
            }
            Self::ThreadedDirect(worker) => {
                if let Err(error) = worker.set_pointer_configuration(configuration) {
                    eprintln!("native input worker pointer configuration: {error}");
                }
            }
            Self::RawEvdev(_) => {}
        }
    }

    /// Called after every input cycle: costs a comparison unless a lock
    /// changed. Raw evdev devices are opened read-only and keep their lights.
    pub(crate) fn set_keyboard_leds(&mut self, leds: KeyboardLeds) {
        match self {
            Self::LibseatLibinput(backend) | Self::DirectLibinput(backend) => {
                backend.set_keyboard_leds(leds);
            }
            Self::ThreadedDirect(worker) => worker.set_keyboard_leds(leds),
            Self::RawEvdev(_) => {}
        }
    }

    pub(crate) fn suspend_for_session(&mut self) {
        match self {
            Self::LibseatLibinput(backend) | Self::DirectLibinput(backend) => {
                backend.suspend_for_session();
            }
            Self::ThreadedDirect(backend) => backend.suspend(),
            Self::RawEvdev(backend) => backend.suspend_for_session(),
        }
    }

    pub(crate) fn resume_after_session(&mut self) -> io::Result<()> {
        match self {
            Self::LibseatLibinput(backend) | Self::DirectLibinput(backend) => {
                backend.resume_after_session()?;
            }
            Self::ThreadedDirect(backend) => backend.resume()?,
            Self::RawEvdev(backend) => backend.resume_after_session(),
        }
        Ok(())
    }

    pub(crate) fn discard_suspended_events(&mut self) {
        match self {
            Self::LibseatLibinput(backend) | Self::DirectLibinput(backend) => {
                backend.discard_events_unconditionally();
            }
            Self::ThreadedDirect(backend) => backend.discard(),
            Self::RawEvdev(backend) => backend.discard_events_unconditionally(),
        }
    }

    pub(crate) fn begin_semantic_epoch(&mut self) -> bool {
        match self {
            Self::LibseatLibinput(backend) | Self::DirectLibinput(backend) => {
                backend.begin_semantic_epoch()
            }
            Self::ThreadedDirect(backend) => backend.begin_epoch(),
            Self::RawEvdev(backend) => backend.begin_semantic_epoch(),
        }
    }

    pub(crate) fn drain_epoch_chunk_into(&mut self, batch: &mut NativeInputBatch) {
        batch.reset();
        if let Self::ThreadedDirect(backend) = self {
            backend.drain_chunk(batch);
            return;
        }
        batch.budget_exhausted = match self {
            Self::LibseatLibinput(backend) | Self::DirectLibinput(backend) => {
                backend.drain_epoch_chunk_into(&mut batch.raw)
            }
            Self::RawEvdev(backend) => backend.drain_epoch_chunk_into(&mut batch.raw),
            Self::ThreadedDirect(_) => unreachable!("threaded input drained above"),
        };
    }

    #[cfg(test)]
    pub(crate) fn drain_events(&mut self) -> Vec<NativeHardwareInputEvent> {
        let mut batch = NativeInputBatch::default();
        if self.begin_semantic_epoch() {
            self.drain_epoch_chunk_into(&mut batch);
        }
        batch.raw
    }
}

pub(crate) struct LibinputInputBackend {
    pub(crate) input: ::input::Libinput,
    input_poll_fd: libc::pollfd,
    pub(crate) seat_name: String,
    pub(crate) output_width: u32,
    pub(crate) output_height: u32,
    pub(crate) device_count: usize,
    pub(crate) suspended: bool,
    pub(crate) scroll_v120_remainders: HashMap<String, ScrollV120Remainder>,
    keyboard_devices: KeyboardDeviceRegistry<::input::Device>,
    keyboard_id_allocator: KeyboardDeviceIdAllocator,
    pointer_devices: PointerDevices,
}

/// Fractional wheel motion is kept per libinput device and per axis until it
/// reaches one logical Wayland wheel step.  A v120 value is not itself a
/// `wl_pointer.axis_discrete` value: 120 units represent one step.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub(crate) struct ScrollV120Remainder {
    pub(crate) horizontal: f64,
    pub(crate) vertical: f64,
}

impl ScrollV120Remainder {
    pub(crate) fn take_steps(&mut self, horizontal: bool, v120: f64) -> Option<i32> {
        if !v120.is_finite() {
            return None;
        }
        let remainder = if horizontal {
            &mut self.horizontal
        } else {
            &mut self.vertical
        };
        *remainder += v120;
        let steps = (*remainder / 120.0).trunc();
        if steps == 0.0 {
            return None;
        }
        *remainder -= steps * 120.0;
        if steps < f64::from(i32::MIN) || steps > f64::from(i32::MAX) {
            return None;
        }
        Some(steps as i32)
    }
}

impl LibinputInputBackend {
    pub(crate) fn open_with_libseat(
        seat_session: NativeSeatSession,
        seat_name: &str,
        output_width: u32,
        output_height: u32,
    ) -> io::Result<Self> {
        let assigned_seat = seat_session
            .seat_name()
            .unwrap_or_else(|| seat_name.to_string());
        let interface = SeatLibinputInterface::new(seat_session.clone());
        let mut input = ::input::Libinput::new_with_udev(interface);
        input.udev_assign_seat(&assigned_seat).map_err(|()| {
            io::Error::other(format!("failed to assign libinput seat {assigned_seat}"))
        })?;
        input.dispatch()?;
        let mut keyboard_devices = KeyboardDeviceRegistry::default();
        let mut keyboard_id_allocator = KeyboardDeviceIdAllocator::default();
        let mut pointer_devices = PointerDevices::default();
        let device_count = drain_initial_libinput_device_events(
            &mut input,
            &mut keyboard_devices,
            &mut keyboard_id_allocator,
            &mut pointer_devices,
        );
        println!(
            "native input: libseat/libinput assigned {assigned_seat}, {device_count} device(s)"
        );
        let input_poll_fd = libinput_poll_fd(&input);
        Ok(Self {
            input,
            input_poll_fd,
            seat_name: assigned_seat,
            output_width,
            output_height,
            device_count,
            suspended: false,
            scroll_v120_remainders: HashMap::new(),
            keyboard_devices,
            keyboard_id_allocator,
            pointer_devices,
        })
    }

    pub(crate) fn open_direct(
        seat_name: &str,
        output_width: u32,
        output_height: u32,
    ) -> io::Result<Self> {
        Self::open_with_interface(DirectLibinputInterface, seat_name, output_width, output_height)
    }

    pub(super) fn open_with_interface(
        interface: impl ::input::LibinputInterface + 'static,
        seat_name: &str,
        output_width: u32,
        output_height: u32,
    ) -> io::Result<Self> {
        let mut input = ::input::Libinput::new_with_udev(interface);
        input.udev_assign_seat(seat_name).map_err(|()| {
            io::Error::other(format!("failed to assign libinput seat {seat_name}"))
        })?;
        input.dispatch()?;
        let mut keyboard_devices = KeyboardDeviceRegistry::default();
        let mut keyboard_id_allocator = KeyboardDeviceIdAllocator::default();
        let mut pointer_devices = PointerDevices::default();
        let device_count = drain_initial_libinput_device_events(
            &mut input,
            &mut keyboard_devices,
            &mut keyboard_id_allocator,
            &mut pointer_devices,
        );
        println!("native input: libinput assigned {seat_name}, {device_count} device(s)");
        let input_poll_fd = libinput_poll_fd(&input);
        Ok(Self {
            input,
            input_poll_fd,
            seat_name: seat_name.to_string(),
            output_width,
            output_height,
            device_count,
            suspended: false,
            scroll_v120_remainders: HashMap::new(),
            keyboard_devices,
            keyboard_id_allocator,
            pointer_devices,
        })
    }

    pub(super) fn begin_semantic_epoch(&mut self) -> bool {
        if self.suspended {
            return false;
        }
        if let Err(error) = self.input.dispatch() {
            eprintln!("native input: libinput dispatch failed: {error}");
            return false;
        }
        true
    }

    pub(super) fn ready_nonblocking(&mut self) -> io::Result<bool> {
        if self.suspended {
            return Ok(false);
        }
        poll_native_input_fds(std::slice::from_mut(&mut self.input_poll_fd))
    }

    pub(super) fn drain_epoch_chunk_into(&mut self, events: &mut Vec<NativeHardwareInputEvent>) -> bool {
        events.clear();
        if self.suspended {
            return false;
        }
        self.drain_queue_unconditionally(events)
    }

    fn drain_queue_unconditionally(&mut self, events: &mut Vec<NativeHardwareInputEvent>) -> bool {
        for event in &mut self.input {
            if let Some(event) = hardware_input_event_from_libinput(
                event,
                self.output_width,
                self.output_height,
                &mut self.scroll_v120_remainders,
                &mut self.keyboard_devices,
                &mut self.keyboard_id_allocator,
                &mut self.pointer_devices,
            ) {
                events.push(event);
                if events.len() >= NATIVE_INPUT_DRAIN_BUDGET {
                    return libinput_queue_has_event(&self.input);
                }
            }
        }
        false
    }

    fn drain_events_unconditionally(&mut self, events: &mut Vec<NativeHardwareInputEvent>) -> bool {
        if let Err(error) = self.input.dispatch() {
            eprintln!("native input: libinput dispatch failed: {error}");
            return false;
        }
        self.drain_queue_unconditionally(events)
    }

    pub(super) fn discard_events_unconditionally(&mut self) {
        let mut events = Vec::with_capacity(NATIVE_INPUT_DRAIN_BUDGET);
        loop {
            if !self.drain_events_unconditionally(&mut events) {
                break;
            }
        }
    }

    /// Applies to every pointer now and to each one that connects later.
    pub(crate) fn set_pointer_configuration(&mut self, configuration: PointerConfiguration) {
        self.pointer_devices.set_configuration(configuration);
    }

    /// Applies to every keyboard now and to each one that connects later.
    pub(crate) fn set_keyboard_leds(&mut self, leds: KeyboardLeds) {
        if self.keyboard_devices.leds == leds {
            return;
        }
        self.keyboard_devices.leds = leds;
        for device in self.keyboard_devices.ids.keys() {
            device.clone().led_update(libinput_leds(leds));
        }
    }

    pub(super) fn suspend_for_session(&mut self) {
        self.suspended = true;
        self.keyboard_devices.clear();
        self.pointer_devices.clear();
        self.input.suspend();
        self.discard_events_unconditionally();
        self.keyboard_devices.clear();
    }

    pub(super) fn resume_after_session(&mut self) -> io::Result<()> {
        self.input
            .resume()
            .map_err(|()| io::Error::other("failed to resume libinput"))?;
        self.suspended = false;
        self.discard_events_unconditionally();
        Ok(())
    }

    pub(crate) fn ensure_initial_devices(&self) -> io::Result<()> {
        if self.device_count == 0 {
            Err(io::Error::other(format!(
                "libinput seat {} reported no keyboard or pointer devices",
                self.seat_name
            )))
        } else {
            Ok(())
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeSeatEvent {
    Enabled,
    Disabled,
}

#[derive(Clone, Default)]
pub(crate) struct NativeSeatPreDisableHook {
    authority: Rc<RefCell<Option<KmsWorkerQuiesceHandle>>>,
    sequence: Rc<Cell<u64>>,
}

impl NativeSeatPreDisableHook {
    pub(crate) fn install(&self, authority: Option<KmsWorkerQuiesceHandle>) {
        *self.authority.borrow_mut() = authority;
    }

    pub(crate) fn invoke(&self) -> bool {
        self.sequence.set(self.sequence.get().saturating_add(1));
        let authority = self.authority.borrow().clone();
        if let Some(authority) = authority {
            authority.request_quiesce();
            true
        } else {
            false
        }
    }

    fn worker_present(&self) -> bool {
        self.authority.borrow().is_some()
    }

    fn sequence(&self) -> u64 {
        self.sequence.get()
    }
}

fn handle_disable_callback(
    active: &Cell<bool>,
    disable_pending: &Cell<bool>,
    events: &RefCell<Vec<NativeSeatEvent>>,
    pre_disable_hook: &NativeSeatPreDisableHook,
) {
    active.set(false);
    pre_disable_hook.invoke();
    if !disable_pending.replace(true) {
        events.borrow_mut().push(NativeSeatEvent::Disabled);
    }
}

#[derive(Clone)]
pub(crate) struct NativeSeatSession {
    pub(crate) inner: Rc<RefCell<NativeSeatSessionInner>>,
    pub(crate) events: Rc<RefCell<Vec<NativeSeatEvent>>>,
    pub(crate) active: Rc<Cell<bool>>,
    pub(crate) disable_pending: Rc<Cell<bool>>,
    pre_disable_hook: NativeSeatPreDisableHook,
}

pub(crate) struct NativeSeatSessionInner {
    pub(crate) seat: libseat::Seat,
    pub(crate) devices: HashMap<RawFd, libseat::Device>,
}

pub(crate) struct NativeSeatDeviceFile {
    pub(crate) file: Option<fs::File>,
    pub(crate) key: RawFd,
    pub(crate) session: NativeSeatSession,
}

impl NativeSeatDeviceFile {
    pub(crate) fn file(&self) -> &fs::File {
        self.file
            .as_ref()
            .expect("seat-managed native device file should be open")
    }
}

impl Drop for NativeSeatDeviceFile {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            drop(file);
        }
        self.session.close_device_key(self.key);
    }
}

impl NativeSeatSession {
    pub(crate) fn open() -> io::Result<Self> {
        let session = Self::open_unactivated()?;
        session.wait_for_activation()?;
        Ok(session)
    }

    pub(crate) fn open_unactivated() -> io::Result<Self> {
        let active = Rc::new(Cell::new(false));
        let events = Rc::new(RefCell::new(Vec::new()));
        let disable_pending = Rc::new(Cell::new(false));
        let pre_disable_hook = NativeSeatPreDisableHook::default();
        let callback_active = Rc::clone(&active);
        let callback_events = Rc::clone(&events);
        let callback_disable_pending = Rc::clone(&disable_pending);
        let callback_pre_disable_hook = pre_disable_hook.clone();
        let seat = libseat::Seat::open(move |_seat, event| match event {
            libseat::SeatEvent::Enable => {
                callback_disable_pending.set(false);
                callback_active.set(true);
                callback_events.borrow_mut().push(NativeSeatEvent::Enabled);
            }
            libseat::SeatEvent::Disable => {
                handle_disable_callback(
                    &callback_active,
                    &callback_disable_pending,
                    &callback_events,
                    &callback_pre_disable_hook,
                );
            }
        })
        .map_err(io::Error::from)?;

        let session = Self {
            inner: Rc::new(RefCell::new(NativeSeatSessionInner {
                seat,
                devices: HashMap::new(),
            })),
            events,
            active,
            disable_pending,
            pre_disable_hook,
        };
        Ok(session)
    }

    pub(crate) fn seat_name(&self) -> Option<String> {
        let mut inner = self.inner.try_borrow_mut().ok()?;
        Some(inner.seat.name().to_string())
    }

    pub(crate) fn dispatch(&self) -> io::Result<()> {
        let mut inner = self.inner.borrow_mut();
        inner.seat.dispatch(0).map(|_| ()).map_err(io::Error::from)
    }

    pub(crate) fn event_fd(&self) -> io::Result<RawFd> {
        let mut inner = self.inner.borrow_mut();
        inner
            .seat
            .get_fd()
            .map(|fd| fd.as_raw_fd())
            .map_err(io::Error::from)
    }

    pub(crate) fn acknowledge_disable(&self) -> io::Result<bool> {
        if !self.disable_pending.replace(false) {
            return Ok(false);
        }
        let mut inner = self.inner.borrow_mut();
        inner.seat.disable().map(|()| true).map_err(io::Error::from)
    }

    pub(crate) fn switch_session(&self, session: i32) -> io::Result<()> {
        let mut inner = self.inner.borrow_mut();
        inner.seat.switch_session(session).map_err(io::Error::from)
    }

    pub(crate) fn install_pre_disable_quiesce_authority(
        &self,
        authority: Option<KmsWorkerQuiesceHandle>,
    ) {
        self.pre_disable_hook.install(authority);
    }

    pub(crate) fn pre_disable_observation(&self) -> (u64, bool) {
        (
            self.pre_disable_hook.sequence(),
            self.pre_disable_hook.worker_present(),
        )
    }

    pub(crate) fn wait_for_activation(&self) -> io::Result<()> {
        for _ in 0..10 {
            if self.active.get() {
                return Ok(());
            }
            let mut inner = self.inner.borrow_mut();
            inner.seat.dispatch(50).map_err(io::Error::from)?;
        }
        if self.active.get() {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "libseat did not activate this session",
            ))
        }
    }

    pub(crate) fn drain_events(&self) -> Vec<NativeSeatEvent> {
        std::mem::take(&mut *self.events.borrow_mut())
    }

    pub(crate) fn open_device_file(&self, path: &Path) -> io::Result<NativeSeatDeviceFile> {
        let fd = self
            .open_device_fd(path)
            .map_err(io::Error::from_raw_os_error)?;
        let key = fd.as_raw_fd();
        Ok(NativeSeatDeviceFile {
            file: Some(fs::File::from(fd)),
            key,
            session: self.clone(),
        })
    }

    fn open_restricted(&self, path: &Path, _flags: i32) -> Result<OwnedFd, i32> {
        self.open_device_fd(path)
    }

    pub(crate) fn open_device_fd(&self, path: &Path) -> Result<OwnedFd, i32> {
        if !self.active.get() {
            return Err(libc::EACCES);
        }
        let mut inner = self.inner.borrow_mut();
        let device = inner.seat.open_device(&path).map_err(i32::from)?;
        let duplicated_fd = duplicate_fd_cloexec(device.as_fd().as_raw_fd())?;
        let key = duplicated_fd.as_raw_fd();
        inner.devices.insert(key, device);
        Ok(duplicated_fd)
    }

    fn close_restricted(&self, fd: OwnedFd) {
        let key = fd.as_raw_fd();
        drop(fd);
        self.close_device_key(key);
    }

    pub(crate) fn close_device_key(&self, key: RawFd) {
        let mut inner = self.inner.borrow_mut();
        let Some(device) = inner.devices.remove(&key) else {
            return;
        };
        if let Err(error) = inner.seat.close_device(device) {
            eprintln!("native seat: failed to close libseat device: {error}");
        }
    }
}

impl crate::native_output::runtime::NativeSeatSwitch for NativeSeatSession {
    fn switch_session_request(&self, session: i32) -> io::Result<()> {
        Self::switch_session(self, session)
    }
}

#[cfg(test)]
mod seat_callback_tests {
    use super::*;

    #[test]
    fn disable_callback_deduplicates_runtime_events_without_reopening_state() {
        let active = Cell::new(true);
        let disable_pending = Cell::new(false);
        let events = RefCell::new(Vec::new());
        let hook = NativeSeatPreDisableHook::default();

        for _ in 0..3 {
            handle_disable_callback(&active, &disable_pending, &events, &hook);
        }

        assert!(!active.get());
        assert_eq!(events.borrow().as_slice(), &[NativeSeatEvent::Disabled]);
        assert_eq!(hook.sequence(), 3);
    }
}

pub(crate) fn duplicate_fd_cloexec(fd: RawFd) -> Result<OwnedFd, i32> {
    let duplicated = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
    if duplicated < 0 {
        Err(io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or(libc::EIO))
    } else {
        Ok(unsafe { OwnedFd::from_raw_fd(duplicated) })
    }
}

#[derive(Clone)]
pub(crate) struct SeatLibinputInterface {
    pub(crate) session: NativeSeatSession,
}

impl SeatLibinputInterface {
    pub(crate) fn new(session: NativeSeatSession) -> Self {
        Self { session }
    }
}

impl ::input::LibinputInterface for SeatLibinputInterface {
    fn open_restricted(&mut self, path: &Path, flags: i32) -> Result<OwnedFd, i32> {
        self.session.open_restricted(path, flags)
    }

    fn close_restricted(&mut self, fd: OwnedFd) {
        self.session.close_restricted(fd);
    }
}

pub(crate) struct DirectLibinputInterface;

impl ::input::LibinputInterface for DirectLibinputInterface {
    fn open_restricted(&mut self, path: &Path, flags: i32) -> Result<OwnedFd, i32> {
        let access_mode = flags & libc::O_ACCMODE;
        OpenOptions::new()
            .custom_flags(flags | libc::O_CLOEXEC)
            .read(matches!(access_mode, libc::O_RDONLY | libc::O_RDWR))
            .write(matches!(access_mode, libc::O_WRONLY | libc::O_RDWR))
            .open(path)
            .map(Into::into)
            .map_err(|error| error.raw_os_error().unwrap_or(libc::EIO))
    }

    fn close_restricted(&mut self, fd: OwnedFd) {
        drop(fd);
    }
}

#[derive(Debug)]
struct KeyboardDeviceRegistry<Device> {
    ids: HashMap<Device, KeyboardDeviceId>,
    /// Kept across a session suspend, when every device leaves and returns.
    leds: KeyboardLeds,
}

impl<Device> Default for KeyboardDeviceRegistry<Device> {
    fn default() -> Self {
        Self {
            ids: HashMap::new(),
            leds: KeyboardLeds::default(),
        }
    }
}

fn libinput_leds(leds: KeyboardLeds) -> ::input::Led {
    let mut flags = ::input::Led::empty();
    flags.set(::input::Led::NUMLOCK, leds.num_lock);
    flags.set(::input::Led::CAPSLOCK, leds.caps_lock);
    flags.set(::input::Led::SCROLLLOCK, leds.scroll_lock);
    flags
}

impl<Device: Eq + std::hash::Hash> KeyboardDeviceRegistry<Device> {
    fn get(&self, device: &Device) -> Option<KeyboardDeviceId> {
        self.ids.get(device).copied()
    }

    fn register(
        &mut self,
        device: Device,
        allocator: &mut KeyboardDeviceIdAllocator,
    ) -> Option<KeyboardDeviceId> {
        if let Some(id) = self.ids.get(&device) {
            return Some(*id);
        }
        let id = allocator.allocate()?;
        self.ids.insert(device, id);
        Some(id)
    }

    fn remove(&mut self, device: &Device) -> Option<KeyboardDeviceId> {
        self.ids.remove(device)
    }

    fn clear(&mut self) {
        self.ids.clear();
    }
}

/// Mice and other pointers that are not touchpads, with the configuration
/// they carry. Touchpads keep libinput's defaults until they get their own
/// settings.
#[derive(Default)]
pub(crate) struct PointerDevices {
    configuration: PointerConfiguration,
    devices: Vec<::input::Device>,
}

impl PointerDevices {
    fn add(&mut self, device: &::input::Device) {
        if !device.has_capability(::input::DeviceCapability::Pointer)
            || device.config_tap_finger_count() > 0
            || self.devices.contains(device)
        {
            return;
        }
        let mut device = device.clone();
        apply_pointer_configuration(&mut device, self.configuration);
        self.devices.push(device);
    }

    fn remove(&mut self, device: &::input::Device) {
        self.devices.retain(|known| known != device);
    }

    fn clear(&mut self) {
        self.devices.clear();
    }

    fn set_configuration(&mut self, configuration: PointerConfiguration) {
        self.configuration = configuration;
        for device in &mut self.devices {
            apply_pointer_configuration(device, configuration);
        }
    }
}

fn apply_pointer_configuration(device: &mut ::input::Device, c: PointerConfiguration) {
    use ::input::AccelProfile;
    if device.config_accel_is_available() {
        let _ = device.config_accel_set_speed(c.speed);
        let profile = if c.acceleration {
            AccelProfile::Adaptive
        } else {
            AccelProfile::Flat
        };
        if device.config_accel_profiles().contains(&profile) {
            let _ = device.config_accel_set_profile(profile);
        }
    }
    if device.config_scroll_has_natural_scroll() {
        let _ = device.config_scroll_set_natural_scroll_enabled(c.natural_scroll);
    }
    if device.config_left_handed_is_available() {
        let _ = device.config_left_handed_set(c.left_handed);
    }
}

fn drain_initial_libinput_device_events(
    input: &mut ::input::Libinput,
    keyboard_devices: &mut KeyboardDeviceRegistry<::input::Device>,
    keyboard_id_allocator: &mut KeyboardDeviceIdAllocator,
    pointer_devices: &mut PointerDevices,
) -> usize {
    let mut device_event_count = 0;
    for event in input {
        if matches!(&event, ::input::Event::Device(_)) {
            device_event_count += 1;
            let _ = update_libinput_device_registry(
                &event,
                keyboard_devices,
                keyboard_id_allocator,
                pointer_devices,
            );
        }
    }
    device_event_count
}

fn update_libinput_device_registry(
    event: &::input::Event,
    keyboard_devices: &mut KeyboardDeviceRegistry<::input::Device>,
    keyboard_id_allocator: &mut KeyboardDeviceIdAllocator,
    pointer_devices: &mut PointerDevices,
) -> Option<NativeHardwareInputEvent> {
    use ::input::event::EventTrait;

    match event {
        ::input::Event::Device(::input::event::DeviceEvent::Added(_)) => {
            let device = event.device();
            pointer_devices.add(&device);
            if device.has_capability(::input::DeviceCapability::Keyboard)
                && keyboard_devices.get(&device).is_none()
            {
                let metadata = libinput_device_trace_metadata(&device);
                device.clone().led_update(libinput_leds(keyboard_devices.leds));
                if let Some(device_id) = keyboard_devices.register(device, keyboard_id_allocator) {
                    trace_libinput_keyboard_source_registered(device_id, metadata);
                }
            }
            None
        }
        ::input::Event::Device(::input::event::DeviceEvent::Removed(_)) => {
            let device = event.device();
            pointer_devices.remove(&device);
            keyboard_devices.remove(&device).map(|device_id| {
                input_trace_log(|| {
                    format!(
                        "event=keyboard_source_removed backend=libinput device={} sysname={} name={}",
                        device_id.get(),
                        device.sysname(),
                        device.name(),
                    )
                });
                NativeHardwareInputEvent::Keyboard(NativeKeyboardInputEvent::SourceRemoved {
                    device: device_id,
                })
            })
        }
        _ => None,
    }
}

fn libinput_device_trace_metadata(device: &::input::Device) -> Option<(String, String)> {
    input_trace_enabled().then(|| (device.sysname().to_owned(), device.name().into_owned()))
}

fn trace_libinput_keyboard_source_registered(
    device_id: KeyboardDeviceId,
    metadata: Option<(String, String)>,
) {
    input_trace_log(|| {
        let (sysname, name) = metadata
            .as_ref()
            .map_or(("not_available", "not_available"), |(sysname, name)| {
                (sysname.as_str(), name.as_str())
            });
        format!(
            "event=keyboard_source_registered backend=libinput device={} sysname={sysname} name={name}",
            device_id.get(),
        )
    });
}

fn hardware_input_event_from_libinput(
    event: ::input::Event,
    output_width: u32,
    output_height: u32,
    scroll_v120_remainders: &mut HashMap<String, ScrollV120Remainder>,
    keyboard_devices: &mut KeyboardDeviceRegistry<::input::Device>,
    keyboard_id_allocator: &mut KeyboardDeviceIdAllocator,
    pointer_devices: &mut PointerDevices,
) -> Option<NativeHardwareInputEvent> {
    use ::input::event::EventTrait;
    use ::input::event::keyboard::{KeyState, KeyboardEvent, KeyboardEventTrait};
    #[allow(deprecated)]
    use ::input::event::pointer::{
        Axis, ButtonState, PointerEvent, PointerEventTrait, PointerScrollEvent,
    };

    if matches!(&event, ::input::Event::Device(_)) {
        return update_libinput_device_registry(
            &event,
            keyboard_devices,
            keyboard_id_allocator,
            pointer_devices,
        );
    }

    match event {
        ::input::Event::Keyboard(KeyboardEvent::Key(event)) => {
            let code = u16::try_from(event.key()).ok()?;
            let device = event.device();
            let device_id = keyboard_devices.get(&device).or_else(|| {
                if !device.has_capability(::input::DeviceCapability::Keyboard) {
                    return None;
                }
                let metadata = libinput_device_trace_metadata(&device);
                let device_id = keyboard_devices.register(device, keyboard_id_allocator)?;
                trace_libinput_keyboard_source_registered(device_id, metadata);
                Some(device_id)
            })?;
            let pressed = event.key_state() == KeyState::Pressed;
            input_trace_log(|| {
                format!(
                    "event=libinput_key device={} code={} key_name={} pressed={} hardware_time_us={} seat_key_count={}",
                    device_id.get(),
                    code,
                    linux_key_name(code),
                    pressed,
                    event.time_usec(),
                    event.seat_key_count(),
                )
            });
            Some(NativeHardwareInputEvent::Keyboard(
                NativeKeyboardInputEvent::Key {
                    device: device_id,
                    code,
                    pressed,
                },
            ))
        }
        ::input::Event::Pointer(PointerEvent::Motion(event)) => Some(
            NativeHardwareInputEvent::PointerMotion(PointerMotionSample::relative(
                event.time_usec(),
                RelativeMotion {
                    dx: event.dx(),
                    dy: event.dy(),
                    dx_unaccelerated: event.dx_unaccelerated(),
                    dy_unaccelerated: event.dy_unaccelerated(),
                },
            )),
        ),
        ::input::Event::Pointer(PointerEvent::MotionAbsolute(event)) => Some(
            NativeHardwareInputEvent::PointerMotion(PointerMotionSample::absolute(
                event.time_usec(),
                event.absolute_x_transformed(output_width),
                event.absolute_y_transformed(output_height),
            )),
        ),
        ::input::Event::Pointer(PointerEvent::Button(event)) => {
            let button = event.button();
            let pressed = event.button_state() == ButtonState::Pressed;
            input_trace_log(|| {
                format!(
                    "event=libinput_button button={button} button_name={} pressed={pressed} hardware_time_us={} seat_button_count={}",
                    linux_pointer_button_name(button),
                    event.time_usec(),
                    event.seat_button_count(),
                )
            });
            Some(NativeHardwareInputEvent::PointerButton { button, pressed })
        }
        #[allow(deprecated)]
        ::input::Event::Pointer(PointerEvent::Axis(event)) => {
            if !should_forward_libinput_scroll_event(LibinputScrollEventKind::LegacyAxis) {
                return None;
            }
            let horizontal = libinput_scroll_axis_value(event.has_axis(Axis::Horizontal), || {
                event.axis_value(Axis::Horizontal)
            });
            let vertical = libinput_scroll_axis_value(event.has_axis(Axis::Vertical), || {
                event.axis_value(Axis::Vertical)
            });
            Some(NativeHardwareInputEvent::PointerAxis(PointerAxisFrame {
                timestamp_usec: event.time_usec(),
                source: PointerAxisSource::Unknown,
                horizontal: PointerAxisComponent {
                    continuous: (event.has_axis(Axis::Horizontal)).then_some(horizontal),
                    value120: None,
                    discrete: None,
                    stopped: event.has_axis(Axis::Horizontal) && horizontal == 0.0,
                },
                vertical: PointerAxisComponent {
                    continuous: (event.has_axis(Axis::Vertical)).then_some(vertical),
                    value120: None,
                    discrete: None,
                    stopped: event.has_axis(Axis::Vertical) && vertical == 0.0,
                },
            }))
        }
        ::input::Event::Pointer(PointerEvent::ScrollWheel(event)) => {
            debug_assert!(should_forward_libinput_scroll_event(
                LibinputScrollEventKind::Wheel
            ));
            let horizontal = libinput_scroll_axis_value(event.has_axis(Axis::Horizontal), || {
                event.scroll_value(Axis::Horizontal)
            });
            let vertical = libinput_scroll_axis_value(event.has_axis(Axis::Vertical), || {
                event.scroll_value(Axis::Vertical)
            });
            let device = event.device();
            let device_key = device.sysname();
            Some(NativeHardwareInputEvent::PointerAxis(PointerAxisFrame {
                timestamp_usec: event.time_usec(),
                source: PointerAxisSource::Wheel,
                horizontal: wheel_axis_component(
                    event.has_axis(Axis::Horizontal),
                    horizontal,
                    || event.scroll_value_v120(Axis::Horizontal),
                    libinput_scroll_v120_remainder(scroll_v120_remainders, device_key),
                    true,
                ),
                vertical: wheel_axis_component(
                    event.has_axis(Axis::Vertical),
                    vertical,
                    || event.scroll_value_v120(Axis::Vertical),
                    libinput_scroll_v120_remainder(scroll_v120_remainders, device_key),
                    false,
                ),
            }))
        }
        ::input::Event::Pointer(PointerEvent::ScrollFinger(event)) => {
            debug_assert!(should_forward_libinput_scroll_event(
                LibinputScrollEventKind::Finger
            ));
            let horizontal = libinput_scroll_axis_value(event.has_axis(Axis::Horizontal), || {
                event.scroll_value(Axis::Horizontal)
            });
            let vertical = libinput_scroll_axis_value(event.has_axis(Axis::Vertical), || {
                event.scroll_value(Axis::Vertical)
            });
            Some(NativeHardwareInputEvent::PointerAxis(PointerAxisFrame {
                timestamp_usec: event.time_usec(),
                source: PointerAxisSource::Finger,
                horizontal: continuous_axis_component(event.has_axis(Axis::Horizontal), horizontal),
                vertical: continuous_axis_component(event.has_axis(Axis::Vertical), vertical),
            }))
        }
        ::input::Event::Gesture(event) => {
            libinput_gesture_event(event).map(NativeHardwareInputEvent::PointerGesture)
        }
        ::input::Event::Pointer(PointerEvent::ScrollContinuous(event)) => {
            debug_assert!(should_forward_libinput_scroll_event(
                LibinputScrollEventKind::Continuous
            ));
            let horizontal = libinput_scroll_axis_value(event.has_axis(Axis::Horizontal), || {
                event.scroll_value(Axis::Horizontal)
            });
            let vertical = libinput_scroll_axis_value(event.has_axis(Axis::Vertical), || {
                event.scroll_value(Axis::Vertical)
            });
            Some(NativeHardwareInputEvent::PointerAxis(PointerAxisFrame {
                timestamp_usec: event.time_usec(),
                source: PointerAxisSource::Continuous,
                horizontal: continuous_axis_component(event.has_axis(Axis::Horizontal), horizontal),
                vertical: continuous_axis_component(event.has_axis(Axis::Vertical), vertical),
            }))
        }
        _ => None,
    }
}

fn libinput_gesture_event(
    event: ::input::event::GestureEvent,
) -> Option<oblivion_one::compositor::PointerGestureEvent> {
    use ::input::event::gesture::{
        GestureEndEvent, GestureEvent, GestureEventCoordinates, GestureEventTrait,
        GestureHoldEvent, GesturePinchEvent, GesturePinchEventTrait, GestureSwipeEvent,
    };
    use oblivion_one::compositor::PointerGestureEvent;
    let fingers = |count: i32| u32::try_from(count).unwrap_or(0);
    Some(match event {
        GestureEvent::Swipe(GestureSwipeEvent::Begin(event)) => PointerGestureEvent::SwipeBegin {
            timestamp_usec: event.time_usec(),
            fingers: fingers(event.finger_count()),
        },
        GestureEvent::Swipe(GestureSwipeEvent::Update(event)) => PointerGestureEvent::SwipeUpdate {
            timestamp_usec: event.time_usec(),
            dx: event.dx(),
            dy: event.dy(),
        },
        GestureEvent::Swipe(GestureSwipeEvent::End(event)) => PointerGestureEvent::SwipeEnd {
            timestamp_usec: event.time_usec(),
            cancelled: event.cancelled(),
        },
        GestureEvent::Pinch(GesturePinchEvent::Begin(event)) => PointerGestureEvent::PinchBegin {
            timestamp_usec: event.time_usec(),
            fingers: fingers(event.finger_count()),
        },
        GestureEvent::Pinch(GesturePinchEvent::Update(event)) => PointerGestureEvent::PinchUpdate {
            timestamp_usec: event.time_usec(),
            dx: event.dx(),
            dy: event.dy(),
            scale: event.scale(),
            rotation: event.angle_delta(),
        },
        GestureEvent::Pinch(GesturePinchEvent::End(event)) => PointerGestureEvent::PinchEnd {
            timestamp_usec: event.time_usec(),
            cancelled: event.cancelled(),
        },
        GestureEvent::Hold(GestureHoldEvent::Begin(event)) => PointerGestureEvent::HoldBegin {
            timestamp_usec: event.time_usec(),
            fingers: fingers(event.finger_count()),
        },
        GestureEvent::Hold(GestureHoldEvent::End(event)) => PointerGestureEvent::HoldEnd {
            timestamp_usec: event.time_usec(),
            cancelled: event.cancelled(),
        },
        _ => return None,
    })
}

fn libinput_scroll_v120_remainder<'a>(
    remainders: &'a mut HashMap<String, ScrollV120Remainder>,
    device_key: &str,
) -> &'a mut ScrollV120Remainder {
    if !remainders.contains_key(device_key) {
        remainders.insert(device_key.to_owned(), ScrollV120Remainder::default());
    }
    remainders
        .get_mut(device_key)
        .expect("libinput wheel remainder inserted or already present")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LibinputScrollEventKind {
    LegacyAxis,
    Wheel,
    Finger,
    Continuous,
}

pub(crate) const fn should_forward_libinput_scroll_event(kind: LibinputScrollEventKind) -> bool {
    !matches!(kind, LibinputScrollEventKind::LegacyAxis)
}

pub(crate) fn libinput_scroll_axis_value<F>(has_axis: bool, read_value: F) -> f64
where
    F: FnOnce() -> f64,
{
    if has_axis { read_value() } else { 0.0 }
}

fn continuous_axis_component(has_axis: bool, value: f64) -> PointerAxisComponent {
    PointerAxisComponent {
        continuous: has_axis.then_some(value),
        value120: None,
        discrete: None,
        stopped: has_axis && value == 0.0,
    }
}

fn wheel_axis_component<F>(
    has_axis: bool,
    value: f64,
    read_v120: F,
    remainder: &mut ScrollV120Remainder,
    horizontal: bool,
) -> PointerAxisComponent
where
    F: FnOnce() -> f64,
{
    let raw_value120 = has_axis.then(read_v120);
    PointerAxisComponent {
        continuous: has_axis.then_some(value),
        value120: raw_value120.and_then(scroll_v120_i32),
        discrete: has_axis
            .then(|| remainder.take_steps(horizontal, raw_value120.unwrap_or_default()))
            .flatten(),
        stopped: has_axis && value == 0.0,
    }
}

fn scroll_v120_i32(value: f64) -> Option<i32> {
    if !value.is_finite() {
        return None;
    }
    let rounded = value.round();
    if rounded == 0.0 {
        return None;
    }
    i32::try_from(rounded as i64).ok()
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum PendingPointerMotion {
    Sample(PointerMotionSample),
}

#[cfg(test)]
pub(crate) fn coalesce_pointer_motion_events(
    events: Vec<NativeHardwareInputEvent>,
) -> Vec<NativeHardwareInputEvent> {
    let mut coalesced = Vec::with_capacity(events.len());
    let mut pending_motion = None;

    for event in events {
        match event {
            NativeHardwareInputEvent::PointerMotion(sample) => match pending_motion {
                Some(PendingPointerMotion::Sample(pending_sample)) => {
                    if let Some(coalesced_sample) = pending_sample.coalesce(sample) {
                        pending_motion = Some(PendingPointerMotion::Sample(coalesced_sample));
                    } else {
                        flush_pending_pointer_motion(
                            &mut coalesced,
                            PendingPointerMotion::Sample(pending_sample),
                        );
                        pending_motion = Some(PendingPointerMotion::Sample(sample));
                    }
                }
                None => pending_motion = Some(PendingPointerMotion::Sample(sample)),
            },
            event => {
                if let Some(pending) = pending_motion.take() {
                    flush_pending_pointer_motion(&mut coalesced, pending);
                }
                coalesced.push(event);
            }
        }
    }

    if let Some(pending) = pending_motion {
        flush_pending_pointer_motion(&mut coalesced, pending);
    }

    coalesced
}

pub(crate) fn flush_pending_pointer_motion(
    events: &mut Vec<NativeHardwareInputEvent>,
    pending: PendingPointerMotion,
) {
    match pending {
        PendingPointerMotion::Sample(sample) => {
            events.push(NativeHardwareInputEvent::PointerMotion(sample));
        }
    }
}

#[derive(Debug)]
pub(crate) struct NativeInputDevice {
    pub(crate) file: fs::File,
    pub(crate) path: PathBuf,
    pub(crate) keyboard_device_id: Option<KeyboardDeviceId>,
}

#[derive(Debug, Default)]
pub(crate) struct NativeInputDevices {
    pub(crate) devices: Vec<NativeInputDevice>,
    pub(crate) suspended: bool,
    input_poll_fds: Vec<libc::pollfd>,
    keyboard_id_allocator: KeyboardDeviceIdAllocator,
}

impl NativeInputDevices {
    pub(crate) fn from_devices(devices: Vec<NativeInputDevice>, suspended: bool) -> Self {
        let input_poll_fds = devices
            .iter()
            .map(|device| libc::pollfd {
                fd: device.file.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        Self {
            devices,
            suspended,
            input_poll_fds,
            keyboard_id_allocator: KeyboardDeviceIdAllocator::default(),
        }
    }

    pub(crate) fn open_readable() -> Self {
        let mut devices = Vec::new();
        let mut denied_paths = Vec::new();
        for path in input_event_paths(Path::new("/dev/input")) {
            match OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
                .open(&path)
            {
                Ok(file) => devices.push(NativeInputDevice {
                    file,
                    path,
                    keyboard_device_id: None,
                }),
                Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                    denied_paths.push(path);
                }
                Err(_) => {}
            }
        }

        if !denied_paths.is_empty() {
            eprintln!(
                "native input: permission denied for {} keyboard/mouse device(s): {}",
                denied_paths.len(),
                denied_paths
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            eprintln!(
                "native input: add the user to the input group or run through a seat manager to grant raw input access"
            );
        }
        if devices.is_empty() {
            eprintln!(
                "native input: no readable /dev/input/event* devices; keyboard/mouse disabled"
            );
        } else {
            println!("native input: opened {} device(s)", devices.len());
        }
        Self::from_devices(devices, false)
    }

    pub(crate) fn begin_semantic_epoch(&mut self) -> bool {
        true
    }

    pub(crate) fn ready_nonblocking(&mut self) -> io::Result<bool> {
        if self.suspended {
            return Ok(false);
        }
        poll_raw_input_fds(&mut self.input_poll_fds)
    }

    pub(crate) fn drain_epoch_chunk_into(
        &mut self,
        events: &mut Vec<NativeHardwareInputEvent>,
    ) -> bool {
        events.clear();
        if self.suspended {
            return false;
        }
        self.drain_events_unconditionally(events)
    }

    #[cfg(test)]
    pub(crate) fn drain_events(&mut self) -> Vec<NativeHardwareInputEvent> {
        let mut events = Vec::new();
        self.drain_epoch_chunk_into(&mut events);
        events
    }

    fn drain_events_unconditionally(&mut self, events: &mut Vec<NativeHardwareInputEvent>) -> bool {
        events.clear();
        let mut device_index = 0;
        while device_index < self.devices.len() {
            loop {
                match read_linux_input_event(&mut self.devices[device_index]) {
                    NativeInputRead::Event(event) => {
                        let (keyboard_device, newly_registered_keyboard) = if event.type_ == EV_KEY
                            && event.value != 2
                            && !is_pointer_button(event.code)
                        {
                            let device = &mut self.devices[device_index];
                            let newly_registered = if device.keyboard_device_id.is_none() {
                                let id = self.keyboard_id_allocator.allocate();
                                device.keyboard_device_id = id;
                                id
                            } else {
                                None
                            };
                            (device.keyboard_device_id, newly_registered)
                        } else {
                            (None, None)
                        };
                        if let Some(device_id) = newly_registered_keyboard {
                            let path = &self.devices[device_index].path;
                            input_trace_log(|| {
                                format!(
                                    "event=keyboard_source_registered backend=raw_evdev device={} path={}",
                                    device_id.get(),
                                    path.display(),
                                )
                            });
                        }
                        if let Some(event) =
                            NativeHardwareInputEvent::from_linux_event(event, keyboard_device)
                        {
                            events.push(event);
                        }
                    }
                    NativeInputRead::WouldBlock
                        if self.input_poll_fds[device_index].revents & terminal_poll_events()
                            != 0 =>
                    {
                        self.retire_device(device_index, events);
                        break;
                    }
                    NativeInputRead::WouldBlock => {
                        device_index += 1;
                        break;
                    }
                    NativeInputRead::DeviceGone => {
                        self.retire_device(device_index, events);
                        break;
                    }
                }
                if events.len() >= NATIVE_INPUT_DRAIN_BUDGET {
                    return true;
                }
            }
        }
        false
    }

    fn retire_device(&mut self, device_index: usize, events: &mut Vec<NativeHardwareInputEvent>) {
        let path =
            input_trace_enabled().then(|| self.devices[device_index].path.display().to_string());
        if let Some(device) = self.devices[device_index].keyboard_device_id.take() {
            input_trace_log(|| {
                format!(
                    "event=keyboard_source_removed backend=raw_evdev device={} path={}",
                    device.get(),
                    path.as_deref().unwrap_or("not_available"),
                )
            });
            events.push(NativeHardwareInputEvent::Keyboard(
                NativeKeyboardInputEvent::SourceRemoved { device },
            ));
        }
        self.devices.remove(device_index);
        self.input_poll_fds.remove(device_index);
    }

    fn discard_events_unconditionally(&mut self) {
        let mut events = Vec::with_capacity(NATIVE_INPUT_DRAIN_BUDGET);
        loop {
            if !self.drain_events_unconditionally(&mut events) {
                break;
            }
        }
    }

    pub(crate) fn suspend_for_session(&mut self) {
        self.suspended = true;
        self.discard_events_unconditionally();
        for device in &mut self.devices {
            device.keyboard_device_id = None;
        }
    }

    pub(crate) fn resume_after_session(&mut self) {
        self.discard_events_unconditionally();
        for device in &mut self.devices {
            device.keyboard_device_id = None;
        }
        self.suspended = false;
        self.discard_events_unconditionally();
    }
}

pub(crate) fn input_event_paths(root: &Path) -> Vec<PathBuf> {
    input_event_paths_with_udev(root, Path::new("/run/udev/data"))
}

pub(crate) fn input_event_paths_with_udev(root: &Path, udev_data_root: &Path) -> Vec<PathBuf> {
    let mut paths = fs::read_dir(root)
        .ok()
        .into_iter()
        .flat_map(|entries| entries.filter_map(Result::ok))
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("event"))
        })
        .filter(|path| input_event_is_keyboard_or_pointer(path, udev_data_root))
        .collect::<Vec<_>>();
    paths.sort_by_key(|path| input_event_number(path).unwrap_or(u32::MAX));
    paths
}

pub(crate) fn input_event_is_keyboard_or_pointer(path: &Path, udev_data_root: &Path) -> bool {
    let Some(event_number) = input_event_number(path) else {
        return false;
    };
    let Some(minor) = event_number.checked_add(64) else {
        return false;
    };
    let Ok(udev_data) = fs::read_to_string(udev_data_root.join(format!("c13:{minor}"))) else {
        return false;
    };
    if udev_data
        .lines()
        .any(|line| line == "E:LIBINPUT_IGNORE_DEVICE=1")
    {
        return false;
    }
    udev_data.lines().any(|line| {
        matches!(
            line,
            "E:ID_INPUT_KEYBOARD=1" | "E:ID_INPUT_MOUSE=1" | "E:ID_INPUT_TOUCHPAD=1"
        )
    })
}

pub(crate) fn input_event_number(path: &Path) -> Option<u32> {
    path.file_name()?
        .to_str()?
        .strip_prefix("event")?
        .parse()
        .ok()
}

const fn terminal_poll_events() -> libc::c_short {
    (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL | libc::POLLRDHUP) as libc::c_short
}

#[derive(Clone, Copy)]
pub(crate) enum NativeInputRead {
    Event(LinuxInputEvent),
    WouldBlock,
    DeviceGone,
}

pub(crate) fn read_linux_input_event(device: &mut NativeInputDevice) -> NativeInputRead {
    let mut event = mem::MaybeUninit::<LinuxInputEvent>::uninit();
    let read = unsafe {
        libc::read(
            device.file.as_raw_fd(),
            event.as_mut_ptr().cast::<c_void>(),
            mem::size_of::<LinuxInputEvent>(),
        )
    };
    if read == mem::size_of::<LinuxInputEvent>() as isize {
        return NativeInputRead::Event(unsafe { event.assume_init() });
    }
    if read == 0 {
        return NativeInputRead::DeviceGone;
    }
    if read < 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::WouldBlock || error.kind() == io::ErrorKind::Interrupted {
            return NativeInputRead::WouldBlock;
        }
        if matches!(
            error.raw_os_error(),
            Some(libc::ENODEV) | Some(libc::ENXIO) | Some(libc::EBADF)
        ) {
            return NativeInputRead::DeviceGone;
        }
        eprintln!(
            "native input: failed reading {}: {error}",
            device.path.display()
        );
        return NativeInputRead::WouldBlock;
    }
    eprintln!(
        "native input: short read from {}: {read} byte(s)",
        device.path.display()
    );
    NativeInputRead::DeviceGone
}

#[cfg(test)]
pub(crate) fn apply_active_window_interaction_motion(
    x: f64,
    y: f64,
    update_pointer_position: impl FnOnce(f64, f64) -> bool,
    update_interaction: impl FnOnce(f64, f64) -> bool,
) -> bool {
    update_pointer_position(x, y) | update_interaction(x, y)
}

pub(crate) const fn interaction_primary_redraw_requested(
    cursor_mode: NativeCursorRenderMode,
    pointer_changed: bool,
    interaction_outcome: InteractionUpdateOutcome,
) -> bool {
    (cursor_mode.is_software() && pointer_changed) || interaction_outcome.queued_new_visual_work()
}

pub(crate) fn hot_corner_effect(
    action: HotCornerAction,
    server: &mut OwnCompositorServer,
) -> NativeInputEffect {
    let mut effect = NativeInputEffect::default();
    match action {
        HotCornerAction::WorkspaceOverview | HotCornerAction::AppExpose => {
            effect
                .window_actions
                .push(NativeWindowAction::ToggleWorkspaceOverview {
                    application: action == HotCornerAction::AppExpose,
                });
        }
        HotCornerAction::ShowDesktop => {
            effect
                .window_actions
                .push(NativeWindowAction::ToggleDesktopReveal);
        }
        HotCornerAction::Application { app_id, command } => {
            if server.activate_application_window(&app_id) {
                effect.request_visual_redraw();
            } else {
                effect.launch_command = Some(command);
                effect.launch_source = Some(NativeLaunchSource::BindingApplication);
            }
        }
    }
    effect
}

#[cfg(feature = "wallpaper-runtime")]
fn forward_wallpaper_desktop_event(
    server: &oblivion_one::compositor::OwnCompositorServer,
    kind: crate::egl_renderer::wallpaper::PointerEventKind,
) {
    use crate::egl_renderer::wallpaper::{self, PointerEvent, PointerSample};
    if !wallpaper::has_active_pointer_sessions() {
        return;
    }
    let Some(output) = server.wallpaper_pointer_target() else {
        return;
    };
    let Some(rect) = server.logical_output_rect(output) else {
        return;
    };
    let sample =
        PointerSample::from_logical(server.last_pointer_position(), rect, 0).with_focus(true);
    wallpaper::enqueue_pointer_event(output.get(), PointerEvent { sample, kind });
}

pub(crate) fn apply_native_input_effect(
    mut effect: NativeInputEffect,
    context: NativeInputApplyContext<'_>,
) -> NativeResult<NativeInputApplication> {
    let mut application = NativeInputApplication {
        redraw_requested: effect.requires_frame_repaint(context.cursor_mode),
        exit_requested: effect.exit_requested,
        launch: None,
        fallback_attempts: 0,
        fallback_spawn_failed: None,
        vt_switch_requested: effect.vt_switch,
        system_actions: AstreaSystemActionBatch::default(),
        system_action_overflow: false,
    };
    application.redraw_requested |= apply_compositor_only_pointer_position(&effect, |x, y| {
        if context.server.window_interaction_active() {
            context
                .server
                .update_interaction_pointer_position_without_client_dispatch(x, y)
        } else {
            context
                .server
                .update_pointer_position_without_client_dispatch(x, y)
        }
    });
    if effect.keyboard_actions.is_empty() {
        for event in effect.keyboard_events {
            context
                .server
                .send_keyboard_key_without_publication(event.key, event.pressed);
        }
    } else {
        for action in effect.keyboard_actions {
            match action {
                NativeKeyboardAction::PhysicalOnly(event) => {
                    if context
                        .server
                        .update_keyboard_state_without_publication(event.key, event.pressed)
                    {
                        context.server.send_keyboard_modifiers_without_key();
                    }
                }
                NativeKeyboardAction::PhysicalAndClient(event) => {
                    let physical_changed = context
                        .server
                        .update_keyboard_state_without_publication(event.key, event.pressed);
                    context
                        .server
                        .send_keyboard_key_after_state_update_without_publication(
                            event.key,
                            event.pressed,
                            physical_changed,
                        );
                }
                NativeKeyboardAction::ClientOnly(event) => {
                    context
                        .server
                        .send_keyboard_key_without_state_update(event.key, event.pressed);
                }
            }
        }
    }
    if context.server.window_interaction_active() {
        if let Some((x, y)) = effect.pointer_motion {
            let pointer_changed = context
                .server
                .update_interaction_pointer_position_without_client_dispatch(x, y);
            let interaction_outcome = context
                .server
                .update_window_interaction_for_input_without_flush(x, y);
            context.resize_perf.observe_action(
                NativeWindowAction::UpdateInteraction { x, y },
                interaction_outcome.changed(),
                context.perf,
            );
            let _ = context
                .server
                .send_window_interaction_pointer_motion_without_publication(
                    effect.pointer_motion_usec.unwrap_or(0),
                    x,
                    y,
                );
            application.redraw_requested |= interaction_primary_redraw_requested(
                context.cursor_mode,
                pointer_changed,
                interaction_outcome,
            );
        }
    } else if effect.pointer_motion.is_some() || effect.relative_motion.is_some() {
        context
            .server
            .send_pointer_motion_sample_without_publication(CompositorPointerMotionSample {
                timestamp_usec: effect.pointer_motion_usec.unwrap_or(0),
                absolute: effect
                    .pointer_motion
                    .map(|(x, y)| CompositorOutputPosition { x, y }),
                relative: effect.relative_motion.map(Into::into),
            });
        // An SSD drag can cross its threshold during this ordinary motion sample.
        application.redraw_requested |= context.server.window_interaction_active();
    }
    for event in effect.pointer_buttons {
        if context.server.workspace_overview_owns_input() {
            context
                .server
                .send_pointer_button_without_publication(event.button, event.pressed);
            application.redraw_requested = true;
            continue;
        }
        let active = context.server.window_interaction_debug_snapshot();
        let end_attempt = !event.pressed;
        let release_outcome = if end_attempt {
            context
                .server
                .end_window_interaction_for_button(event.button)
        } else {
            oblivion_one::compositor::WindowInteractionButtonRelease::NotInteractionTrigger
        };
        let interaction_release_delivery = match &release_outcome {
            oblivion_one::compositor::WindowInteractionButtonRelease::Ended {
                delivery, ..
            } => Some(*delivery),
            oblivion_one::compositor::WindowInteractionButtonRelease::NotInteractionTrigger => None,
        };
        let compositor_release_consumed = interaction_release_delivery
            == Some(oblivion_one::compositor::TriggerReleaseDelivery::CompositorOwned);
        let client_dispatch = match interaction_release_delivery {
            Some(oblivion_one::compositor::TriggerReleaseDelivery::ClientOwned) => true,
            Some(oblivion_one::compositor::TriggerReleaseDelivery::CompositorOwned) => false,
            None => event.delivery == NativePointerButtonDelivery::Client,
        };
        if let Some(delivery) = interaction_release_delivery {
            let expected_event_delivery = match delivery {
                oblivion_one::compositor::TriggerReleaseDelivery::ClientOwned => {
                    NativePointerButtonDelivery::Client
                }
                oblivion_one::compositor::TriggerReleaseDelivery::CompositorOwned => {
                    NativePointerButtonDelivery::Compositor
                }
            };
            // SSD presses arrive through the client-bound input route, but
            // the decoration consumes the entire sequence before client delivery.
            if !active.is_some_and(|snapshot| snapshot.decoration_owned) {
                debug_assert_eq!(
                    event.delivery, expected_event_delivery,
                    "pointer sequence delivery disagrees with its active window interaction"
                );
            }
        }
        input_trace_log(|| {
            format!(
                "event=pointer_route button={} pressed={} event_delivery={} release_outcome={release_outcome:?} client_dispatch={client_dispatch}",
                event.button,
                event.pressed,
                event.delivery.as_str(),
            )
        });
        resize_debug_log(|| {
            format!(
                "event=apply_button button={} pressed={} active_interaction_id={} active_trigger_button={} end_attempt={} event_delivery={} release_outcome={release_outcome:?} client_dispatch={client_dispatch}",
                event.button,
                event.pressed,
                active.map_or_else(
                    || "none".to_string(),
                    |snapshot| snapshot.interaction_id.to_string()
                ),
                active
                    .and_then(|snapshot| snapshot.trigger_button)
                    .map_or_else(|| "none".to_string(), |button| button.to_string()),
                end_attempt,
                event.delivery.as_str(),
            )
        });
        if let oblivion_one::compositor::WindowInteractionButtonRelease::Ended {
            delivery: oblivion_one::compositor::TriggerReleaseDelivery::ClientOwned,
            context: release_context,
        } = release_outcome
        {
            debug_assert_eq!(event.delivery, NativePointerButtonDelivery::Client);
            let _ = context
                .server
                .send_client_owned_trigger_release(release_context);
            context.resize_perf.observe_action(
                NativeWindowAction::EndInteraction,
                true,
                context.perf,
            );
            application.redraw_requested = true;
            continue;
        }
        if compositor_release_consumed {
            debug_assert!(
                event.delivery == NativePointerButtonDelivery::Compositor
                    || active.is_some_and(|snapshot| snapshot.decoration_owned)
            );
            context.resize_perf.observe_action(
                NativeWindowAction::EndInteraction,
                true,
                context.perf,
            );
            application.redraw_requested = true;
            continue;
        }
        if client_dispatch {
            #[cfg(feature = "wallpaper-runtime")]
            forward_wallpaper_desktop_event(
                context.server,
                crate::egl_renderer::wallpaper::PointerEventKind::Button {
                    button: event.button,
                    pressed: event.pressed,
                },
            );
            context
                .server
                .send_pointer_button_without_publication(event.button, event.pressed);
        }
    }
    if let Some(frame) = effect.pointer_axis {
        #[cfg(feature = "wallpaper-runtime")]
        if crate::egl_renderer::wallpaper::has_active_pointer_sessions() {
            use oblivion_one::compositor::{PointerAxisComponent, PointerAxisSource};
            let notch = |axis: PointerAxisComponent| {
                axis.value120
                    .map(|v| v as f32 / 120.0)
                    .or_else(|| axis.discrete.map(|v| v as f32))
                    .unwrap_or_else(|| (axis.continuous.unwrap_or(0.0) / 10.0) as f32)
            };
            let (dx, dy) = (notch(frame.horizontal), notch(frame.vertical));
            let source = match frame.source {
                PointerAxisSource::Finger => 1,
                PointerAxisSource::Continuous | PointerAxisSource::Unknown => 2,
                _ => 0,
            };
            if dx.is_finite() && dy.is_finite() && (dx != 0.0 || dy != 0.0) {
                forward_wallpaper_desktop_event(
                    context.server,
                    crate::egl_renderer::wallpaper::PointerEventKind::Axis { dx, dy, source },
                );
            }
        }
        context.server.send_pointer_axis_frame(frame);
    }
    for gesture in effect.pointer_gestures {
        context.server.send_pointer_gesture(gesture);
    }
    for action in effect.window_actions {
        let Some(action) = resolve_special_workspace_action(action, context.server) else {
            continue;
        };
        application.redraw_requested |=
            apply_native_window_action(action, context.server, context.perf, context.resize_perf);
    }
    let mut fallback_attempt = None;
    for invocation in effect.binding_action_invocations.iter().copied() {
        let Some(action) = context.binding_action_catalog.action(invocation.action) else {
            continue;
        };
        match action {
            BindingActionDefinition::AgentConfirm => {
                if invocation.phase == AstreaShortcutPhase::Pressed
                    && let Ok(now_ns) = oblivion_one::native::event_loop::monotonic_now_ns()
                    && let Some(app_id) = context.server.agent_confirm_grant(now_ns)
                {
                    eprintln!("oblivion-one agent: access granted to {app_id}");
                }
            }
            BindingActionDefinition::AgentStop => {
                if invocation.phase == AstreaShortcutPhase::Pressed {
                    context.server.agent_stop();
                    eprintln!("oblivion-one agent: all access revoked");
                }
            }
            BindingActionDefinition::LockSession => {
                if invocation.phase == AstreaShortcutPhase::Pressed {
                    application.redraw_requested |= crate::native_output::launch::request_session_lock(
                        context.server, context.process_supervisor);
                }
            }
            BindingActionDefinition::LaunchCommand(command) => {
                effect.launch_command = Some(command.clone());
                effect.launch_source = Some(NativeLaunchSource::BindingApplication);
            }
            BindingActionDefinition::LaunchDefaultApp { app, factory } => {
                effect.launch_command = Some(app.command().unwrap_or_else(|| factory.clone()));
                effect.launch_source = Some(NativeLaunchSource::BindingApplication);
            }
            BindingActionDefinition::LaunchSessionCommand {
                command: Some(command),
                ..
            } => {
                effect.launch_command = Some(command.clone());
                effect.launch_source = Some(NativeLaunchSource::BindingSessionCommand);
            }
            BindingActionDefinition::LaunchSessionCommand { command: None, .. } => {}
            BindingActionDefinition::EmitShortcut { namespace, name } => {
                let dispatched = context.server.emit_astrea_shortcut(
                    namespace,
                    name,
                    invocation.phase,
                    effect
                        .pointer_motion_usec
                        .and_then(|timestamp| u32::try_from(timestamp / 1_000).ok())
                        .unwrap_or(0),
                );
                context.perf.log("shortcut_emit", || {
                    vec![
                        NativePerfField::str("namespace", namespace),
                        NativePerfField::str("name", name),
                        NativePerfField::str("phase", invocation.phase.as_str()),
                    ]
                });
                context.perf.log("shortcut_client_dispatch", || {
                    vec![
                        NativePerfField::str("namespace", namespace),
                        NativePerfField::str("name", name),
                        NativePerfField::usize("clients", dispatched),
                    ]
                });
                if dispatched > 0 {
                    context.perf.log("shortcut.protocol_dispatched", || {
                        vec![
                            NativePerfField::str("namespace", namespace),
                            NativePerfField::str("name", name),
                            NativePerfField::str("phase", invocation.phase.as_str()),
                            NativePerfField::usize("protocol_clients", dispatched),
                        ]
                    });
                    continue;
                }

                let Some(kind) = astrea_shortcut_fallback_kind_parts(
                    namespace,
                    name,
                    invocation.phase,
                    dispatched,
                ) else {
                    context.perf.log("shortcut.fallback_unavailable", || {
                        vec![
                            NativePerfField::str("namespace", namespace),
                            NativePerfField::str("name", name),
                            NativePerfField::str("phase", invocation.phase.as_str()),
                            NativePerfField::usize("protocol_clients", dispatched),
                            NativePerfField::str("fallback_kind", "none"),
                            NativePerfField::bool("fallback_available", false),
                            NativePerfField::u64("fallback_pid", 0),
                        ]
                    });
                    continue;
                };
                let Some(command) = kind.command() else {
                    context.perf.log("shortcut.fallback_unavailable", || {
                        vec![
                            NativePerfField::str("namespace", namespace),
                            NativePerfField::str("name", name),
                            NativePerfField::str("phase", invocation.phase.as_str()),
                            NativePerfField::usize("protocol_clients", dispatched),
                            NativePerfField::str("fallback_kind", kind.as_str()),
                            NativePerfField::bool("fallback_available", false),
                            NativePerfField::u64("fallback_pid", 0),
                        ]
                    });
                    continue;
                };
                if effect.launch_command.is_none() {
                    effect.launch_command = Some(command);
                    effect.launch_source = Some(kind.source());
                    application.fallback_attempts += 1;
                    fallback_attempt = Some((invocation, kind));
                }
            }
            BindingActionDefinition::SystemAction(action) => {
                if !application.system_actions.push(*action) {
                    application.system_action_overflow = true;
                }
            }
            BindingActionDefinition::ExitCompositor
            | BindingActionDefinition::CloseActiveWindow
            | BindingActionDefinition::ToggleFullscreen
            | BindingActionDefinition::ToggleFocusedWindowLayout
            | BindingActionDefinition::ToggleDesktopReveal
            | BindingActionDefinition::ToggleWorkspaceOverview { .. }
            | BindingActionDefinition::SwitchWorkspace(_)
            | BindingActionDefinition::MoveFocusedWindowToWorkspace(_)
            | BindingActionDefinition::ToggleSpecialWorkspace(_)
            | BindingActionDefinition::MoveFocusedWindowToOrFromSpecialWorkspace(_)
            | BindingActionDefinition::BeginMove
            | BindingActionDefinition::BeginResize => {}
        }
    }
    if let Some(command) = effect.launch_command {
        let source = effect
            .launch_source
            .unwrap_or(NativeLaunchSource::Spotlight);
        let launch_result = launch_native_shell_command_with_xwayland_environment(
            context.server,
            context.process_supervisor,
            command,
            context.app_gpu_policy,
            source,
            context.xwayland,
            context.cursor_configuration,
        );
        match launch_result {
            Ok(launch) => {
                if let Some((invocation, kind)) = &fallback_attempt
                    && let Some(launch) = &launch
                    && let Some(BindingActionDefinition::EmitShortcut { namespace, name }) =
                        context.binding_action_catalog.action(invocation.action)
                {
                    context.perf.log("shortcut.fallback_launched", || {
                        vec![
                            NativePerfField::str("namespace", namespace),
                            NativePerfField::str("name", name),
                            NativePerfField::str("phase", invocation.phase.as_str()),
                            NativePerfField::usize("protocol_clients", 0),
                            NativePerfField::str("fallback_kind", kind.as_str()),
                            NativePerfField::bool("fallback_available", true),
                            NativePerfField::u64("fallback_pid", u64::from(launch.pid)),
                        ]
                    });
                }
                application.launch = launch;
            }
            Err(error) => {
                if let Some((invocation, kind)) = &fallback_attempt
                    && let Some(BindingActionDefinition::EmitShortcut { namespace, name }) =
                        context.binding_action_catalog.action(invocation.action)
                {
                    eprintln!(
                        "native input: fallback_spawn_failed namespace={} name={} kind={}: {error}",
                        namespace,
                        name,
                        kind.as_str(),
                    );
                    context.perf.log("shortcut.fallback_spawn_failed", || {
                        vec![
                            NativePerfField::str("namespace", namespace),
                            NativePerfField::str("name", name),
                            NativePerfField::str("phase", invocation.phase.as_str()),
                            NativePerfField::usize("protocol_clients", 0),
                            NativePerfField::str("fallback_kind", kind.as_str()),
                            NativePerfField::bool("fallback_available", true),
                            NativePerfField::u64("fallback_pid", 0),
                        ]
                    });
                    application.fallback_spawn_failed = Some(*kind);
                } else {
                    // A binding that cannot start its program must not end
                    // the session.
                    eprintln!("native input: binding launch failed: {error}");
                }
            }
        }
    }
    Ok(application)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SpecialDigitTarget {
    /// No special is shown, or the digit has no special: normal workspace switch.
    NotApplicable,
    /// The digit names the special that is already shown.
    AlreadyShown,
    /// Switch to this special (it differs from the shown one).
    Select(SpecialWorkspaceId),
}

/// Maps a Super+<digit> workspace shortcut to a special workspace while one is
/// shown. Digits beyond `SPECIAL_WORKSPACE_COUNT` keep their regular meaning.
pub(crate) fn special_for_workspace_digit(
    visible: Option<SpecialWorkspaceId>,
    workspace: WorkspaceId,
) -> SpecialDigitTarget {
    let Some(visible) = visible else {
        return SpecialDigitTarget::NotApplicable;
    };
    let Some(target) = SpecialWorkspaceId::new(workspace.get())
        .filter(|target| target.get() <= oblivion_one::wm::SPECIAL_WORKSPACE_COUNT)
    else {
        return SpecialDigitTarget::NotApplicable;
    };
    if target == visible {
        SpecialDigitTarget::AlreadyShown
    } else {
        SpecialDigitTarget::Select(target)
    }
}

/// Special workspaces behave as a second set of workspaces: while one is
/// shown, the workspace shortcuts address the numbered specials, and the
/// special toggle closes whichever is shown or reopens the last one. `None`
/// means the shortcut has nothing to do.
fn resolve_special_workspace_action(
    action: NativeWindowAction,
    server: &OwnCompositorServer,
) -> Option<NativeWindowAction> {
    let multiple = server.multiple_special_workspaces();
    let visible = server.visible_special_workspace();
    let (workspace, moving) = match action {
        NativeWindowAction::ToggleSpecialWorkspace(SpecialWorkspaceId::DEFAULT) => {
            return Some(NativeWindowAction::ToggleSpecialWorkspace(
                server.special_workspace_toggle_target(),
            ));
        }
        NativeWindowAction::SwitchWorkspace(workspace) if multiple => (workspace, false),
        NativeWindowAction::MoveFocusedWindowToWorkspace(workspace) if multiple => {
            (workspace, true)
        }
        other => return Some(other),
    };
    match special_for_workspace_digit(visible, workspace) {
        SpecialDigitTarget::NotApplicable => Some(action),
        SpecialDigitTarget::AlreadyShown => None,
        SpecialDigitTarget::Select(special) if moving => {
            Some(NativeWindowAction::MoveFocusedWindowBetweenSpecialWorkspaces(special))
        }
        SpecialDigitTarget::Select(special) => {
            Some(NativeWindowAction::ToggleSpecialWorkspace(special))
        }
    }
}

pub(crate) struct NativeInputApplyContext<'a> {
    pub(crate) server: &'a mut OwnCompositorServer,
    pub(crate) binding_action_catalog: &'a BindingActionCatalog,
    pub(crate) perf: NativePerfLogger,
    pub(crate) resize_perf: &'a mut NativeResizePerfState,
    pub(crate) cursor_mode: NativeCursorRenderMode,
    pub(crate) app_gpu_policy: EffectiveCompositorAppGpuPolicy,
    pub(crate) process_supervisor: &'a mut ChildSupervisor,
    pub(crate) xwayland: Option<&'a oblivion_one::xwayland::XwaylandAppEnvironment>,
    pub(crate) cursor_configuration: Option<&'a oblivion_one::cursor_theme::CursorConfiguration>,
}

pub(crate) fn apply_compositor_only_pointer_position(
    effect: &NativeInputEffect,
    update: impl FnOnce(f64, f64) -> bool,
) -> bool {
    if effect.pointer_motion.is_some() {
        return false;
    }
    let Some((x, y)) = effect.cursor_position else {
        return false;
    };
    update(f64::from(x), f64::from(y))
}

pub(crate) fn process_native_pointer_constraint_backend_requests(
    server: &mut OwnCompositorServer,
    backend: &mut NativePointerConstraintBackend,
    input_state: &mut NativeInputState,
    cursor_mode: NativeCursorRenderMode,
    settlement_point: NativeInputConstraintSettlementPoint,
    timing_enabled: bool,
) -> NativeResult<NativePointerConstraintSettlementOutcome> {
    let mut redraw_requested = false;
    let mut selected_transition = None;
    let mut settlement_timing = NativePointerConstraintSettlementTiming::default();
    loop {
        let requests = server.take_pointer_constraint_backend_requests();
        if requests.is_empty() {
            break;
        }
        for request in requests {
            let request_id = request.id();
            let logical_pointer_before = timing_enabled.then(|| server.last_pointer_position());
            let native_cursor_before = timing_enabled.then(|| {
                let position = input_state.cursor_position_f64();
                (position.x, position.y)
            });
            let focus_surface_before = timing_enabled
                .then(|| server.pointer_focus_surface_id())
                .flatten();
            let cursor_visible_before = timing_enabled.then(|| input_state.cursor_visible());
            let active_id_before = timing_enabled
                .then(|| backend.active_backend_id())
                .flatten();
            let activation_anchor_before = timing_enabled
                .then(|| match backend.active_constraint_state() {
                    NativePointerConstraintState::Locked { anchor } => Some(anchor),
                    _ => None,
                })
                .flatten();
            let transition_snapshot = timing_enabled
                .then(|| {
                    request_id.and_then(|id| {
                        server.pointer_constraint_transition_snapshot(id.constraint_id)
                    })
                })
                .flatten();
            let (requested_restore_position, requested_restore_origin, requested_warp_origin) =
                match &request {
                    PointerConstraintBackendRequest::Deactivate {
                        restore_position,
                        restore_origin,
                        ..
                    } => (*restore_position, *restore_origin, *restore_origin),
                    PointerConstraintBackendRequest::WarpPointer { origin, .. } => {
                        (None, None, Some(*origin))
                    }
                    _ => (None, None, None),
                };
            let cursor_position = input_state.cursor_position_f64();
            native_pointer_debug_log_lazy(|| {
                format!(
                    "pointer.constraint native_request epoch={:?} {:?} cursor=({},{})",
                    settlement_point, request, cursor_position.x, cursor_position.y
                )
            });
            if let Some(id) = pointer_constraint_activation_request_id(&request)
                && !server.pointer_constraint_backend_activation_current(id)
            {
                native_pointer_debug_log_lazy(|| {
                    format!(
                        "pointer.constraint native_request dropped stale epoch={:?} id={} generation={} rollback=not_needed",
                        settlement_point, id.constraint_id, id.generation
                    )
                });
                continue;
            }
            let Some(resolved_request) =
                server.resolve_pointer_constraint_backend_request(request, cursor_position)
            else {
                continue;
            };
            let ResolvedPointerConstraintBackendRequest {
                request,
                locked_anchor,
                region_resolution_timing,
            } = resolved_request;
            native_pointer_debug_log_lazy(|| {
                format!(
                    "pointer.constraint activation_resolved epoch={:?} anchor={:?} cursor=({},{})",
                    settlement_point, locked_anchor, cursor_position.x, cursor_position.y
                )
            });
            let action = backend.handle_resolved_request(request, cursor_position, locked_anchor);
            let action_transition = native_pointer_routing_transition(&action);
            let activation_anchor = action
                .activated
                .as_ref()
                .map(|constraint| (constraint.anchor.x, constraint.anchor.y));
            let action_restore_position = action.restore_position;
            let action_restore_origin = action.restore_origin;
            let action_cursor_position = action.cursor_position;
            let action_cursor_position_origin = action.cursor_position_origin;
            let action_deactivated = action.deactivated;
            let action_deactivated_mode = action.deactivated_mode;
            let mut action_timing = NativePointerConstraintActionTiming::default();
            if let Some((id, reason)) = action.failed {
                native_pointer_debug_log_lazy(|| {
                    format!(
                        "pointer.constraint native_failed epoch={:?} id={} generation={} reason={}",
                        settlement_point, id.constraint_id, id.generation, reason
                    )
                });
                server.pointer_constraint_backend_failed(id, reason);
            }
            if let Some(constraint) = action.activated {
                native_pointer_debug_log_lazy(|| {
                    format!(
                        "pointer.constraint native_activated epoch={:?} id={} generation={} mode={:?} anchor=({},{})",
                        settlement_point,
                        constraint.id.constraint_id,
                        constraint.id.generation,
                        constraint.mode,
                        constraint.anchor.x,
                        constraint.anchor.y
                    )
                });
                match constraint.mode {
                    PointerConstraintMode::Locked => {
                        input_state.set_pointer_locked_at(constraint.anchor)
                    }
                    PointerConstraintMode::Confined => {
                        if let Some(region) = constraint.region {
                            input_state.set_pointer_confined(region);
                        }
                    }
                    PointerConstraintMode::None => input_state.clear_pointer_constraint(),
                }
                let activation_start = timing_enabled.then(capture_timing_point).transpose()?;
                server.pointer_constraint_backend_activated_state_at(
                    constraint.id,
                    constraint.anchor,
                );
                let activation_end = timing_enabled.then(capture_timing_point).transpose()?;
                let flush_start = timing_enabled.then(capture_timing_point).transpose()?;
                let _ = server.flush_wayland_clients();
                let flush_end = timing_enabled.then(capture_timing_point).transpose()?;
                action_timing = NativePointerConstraintActionTiming {
                    activation_start,
                    activation_end,
                    wayland_flush_start: flush_start,
                    wayland_flush_end: flush_end,
                };
                if settlement_timing.activation_start.is_none() {
                    settlement_timing = action_timing;
                }
            }
            if let Some(restore_position) = action.restore_position {
                native_pointer_debug_log_lazy(|| {
                    format!(
                        "pointer.unlock native_restore epoch={:?} output=({},{})",
                        settlement_point, restore_position.x, restore_position.y
                    )
                });
                input_state.clear_pointer_constraint();
                let effect = input_state.restore_cursor_position(restore_position);
                redraw_requested |= effect.requires_frame_repaint(cursor_mode);
            }
            if let Some(cursor_position) = action.cursor_position {
                let effect = input_state.restore_cursor_position(cursor_position);
                redraw_requested |= effect.requires_frame_repaint(cursor_mode);
            }
            if let Some(id) = action.deactivated {
                native_pointer_debug_log_lazy(|| {
                    format!(
                        "pointer.constraint native_deactivated epoch={:?} id={} generation={}",
                        settlement_point, id.constraint_id, id.generation
                    )
                });
                server.pointer_constraint_backend_deactivated(id);
            }
            if let Some(visible) = action.cursor_visibility_changed {
                native_pointer_debug_log_lazy(|| {
                    format!("cursor visibility native visible={}", visible)
                });
                let changed = input_state.set_cursor_visible(visible);
                if cursor_mode.is_software() && changed {
                    redraw_requested = true;
                }
            }
            if let Some(transition) = action_transition {
                let transition_id = transition.id();
                let restore_decision = match action_deactivated_mode {
                    Some(PointerConstraintMode::Locked) => Some(
                        if requested_restore_origin
                            == Some(PointerWarpOrigin::LockedPointerCursorHint)
                        {
                            PointerRestoreDecision::ApplyCommittedCursorPositionHint
                        } else {
                            PointerRestoreDecision::PreserveCurrentLogicalPosition
                        },
                    ),
                    _ => None,
                };
                let warp_requested = match request_id {
                    Some(_) if requested_restore_position.is_some() => Some(true),
                    Some(_) if action_deactivated.is_some() => Some(false),
                    None if requested_warp_origin.is_some() => Some(true),
                    _ => None,
                };
                let warp_origin = requested_restore_origin
                    .or(requested_warp_origin)
                    .or(action_restore_origin)
                    .or(action_cursor_position_origin);
                let warp_target = requested_restore_position
                    .map(|position| (position.x, position.y))
                    .or_else(|| action_restore_position.map(|position| (position.x, position.y)))
                    .or_else(|| action_cursor_position.map(|position| (position.x, position.y)));
                let warp_accepted = match request_id {
                    Some(_) if requested_restore_position.is_some() => {
                        Some(action_restore_position.is_some())
                    }
                    None if requested_warp_origin.is_some() => {
                        Some(action_cursor_position.is_some())
                    }
                    _ => None,
                };
                let warp_applied = match request_id {
                    Some(_) => Some(action_restore_position.is_some()),
                    None if requested_warp_origin.is_some() => {
                        Some(action_cursor_position.is_some())
                    }
                    _ => action_cursor_position.map(|_| true),
                };
                let context = NativePointerTransitionContext {
                    constraint_id: Some(transition_id.constraint_id),
                    generation: Some(transition_id.generation),
                    active_id_before: active_id_before.map(|id| id.constraint_id),
                    active_generation_before: active_id_before.map(|id| id.generation),
                    active_id_after: backend.active_backend_id().map(|id| id.constraint_id),
                    active_generation_after: backend.active_backend_id().map(|id| id.generation),
                    logical_pointer_before,
                    logical_pointer_after: timing_enabled.then(|| server.last_pointer_position()),
                    native_cursor_before,
                    native_cursor_after: timing_enabled.then(|| {
                        let position = input_state.cursor_position_f64();
                        (position.x, position.y)
                    }),
                    activation_anchor: activation_anchor.or_else(|| {
                        activation_anchor_before.map(|position| (position.x, position.y))
                    }),
                    committed_cursor_hint_present: transition_snapshot
                        .map(|snapshot| snapshot.committed_cursor_position_hint.is_some()),
                    committed_cursor_hint: transition_snapshot
                        .and_then(|snapshot| snapshot.committed_cursor_position_hint),
                    pending_cursor_hint_present: transition_snapshot
                        .map(|snapshot| snapshot.pending_cursor_position_hint.is_some()),
                    pending_cursor_hint: transition_snapshot
                        .and_then(|snapshot| snapshot.pending_cursor_position_hint),
                    restore_decision,
                    warp_requested,
                    warp_origin,
                    warp_target,
                    warp_accepted,
                    warp_applied,
                    warp_applied_target: action_restore_position
                        .map(|position| (position.x, position.y))
                        .or_else(|| {
                            action_cursor_position.map(|position| (position.x, position.y))
                        }),
                    cursor_visible_before,
                    cursor_visible_after: timing_enabled.then(|| input_state.cursor_visible()),
                    focus_surface_before,
                    focus_surface_after: timing_enabled
                        .then(|| server.pointer_focus_surface_id())
                        .flatten(),
                };
                select_pointer_transition_evidence(
                    &mut selected_transition,
                    transition,
                    action_timing,
                    region_resolution_timing.or(action.region_resolution_timing),
                    Some(context),
                );
            }
        }
    }
    input_state.pointer_constraint = backend.active_constraint_state();
    Ok(NativePointerConstraintSettlementOutcome {
        redraw_requested,
        selected_transition,
        settlement_timing,
    })
}

fn select_pointer_transition_evidence(
    selected: &mut Option<NativePointerTransitionEvidence>,
    transition: NativeInputRoutingTransition,
    action_timing: NativePointerConstraintActionTiming,
    region_resolution_timing: Option<PointerConstraintRegionResolutionTiming>,
    transition_context: Option<NativePointerTransitionContext>,
) {
    if selected.is_none() {
        *selected = Some(NativePointerTransitionEvidence {
            transition,
            action_timing,
            constraint_region_resolution_duration_ns: region_resolution_timing
                .map(|timing| timing.duration_ns),
            constraint_region_resolution_thread_cpu_ns: region_resolution_timing
                .and_then(|timing| timing.thread_cpu_ns),
            transition_context,
        });
    }
}

fn native_pointer_routing_transition(
    action: &NativePointerConstraintBackendAction,
) -> Option<NativeInputRoutingTransition> {
    if let Some(constraint) = action.activated.as_ref() {
        return match constraint.mode {
            PointerConstraintMode::Locked => {
                Some(NativeInputRoutingTransition::LockedActivated(constraint.id))
            }
            PointerConstraintMode::Confined => Some(
                NativeInputRoutingTransition::ConfinedActivated(constraint.id),
            ),
            PointerConstraintMode::None => None,
        };
    }

    match (action.deactivated, action.deactivated_mode) {
        (Some(id), Some(PointerConstraintMode::Locked)) => {
            Some(NativeInputRoutingTransition::LockedDeactivated(id))
        }
        (Some(id), Some(PointerConstraintMode::Confined)) => {
            Some(NativeInputRoutingTransition::ConfinedDeactivated(id))
        }
        (Some(_), Some(PointerConstraintMode::None)) | (_, None) | (None, _) => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NativeInputRoutingTransition {
    LockedActivated(PointerConstraintBackendId),
    LockedDeactivated(PointerConstraintBackendId),
    ConfinedActivated(PointerConstraintBackendId),
    ConfinedDeactivated(PointerConstraintBackendId),
}

impl NativeInputRoutingTransition {
    fn id(self) -> PointerConstraintBackendId {
        match self {
            Self::LockedActivated(id)
            | Self::LockedDeactivated(id)
            | Self::ConfinedActivated(id)
            | Self::ConfinedDeactivated(id) => id,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct NativePointerTransitionEvidence {
    pub(crate) transition: NativeInputRoutingTransition,
    pub(crate) action_timing: NativePointerConstraintActionTiming,
    pub(crate) constraint_region_resolution_duration_ns: Option<u64>,
    pub(crate) constraint_region_resolution_thread_cpu_ns: Option<u64>,
    pub(crate) transition_context: Option<NativePointerTransitionContext>,
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct NativePointerConstraintSettlementOutcome {
    pub(crate) redraw_requested: bool,
    pub(crate) selected_transition: Option<NativePointerTransitionEvidence>,
    pub(crate) settlement_timing: NativePointerConstraintSettlementTiming,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct NativePointerConstraintActionTiming {
    pub(crate) activation_start: Option<NativePointerTimingPoint>,
    pub(crate) activation_end: Option<NativePointerTimingPoint>,
    pub(crate) wayland_flush_start: Option<NativePointerTimingPoint>,
    pub(crate) wayland_flush_end: Option<NativePointerTimingPoint>,
}

pub(crate) type NativePointerConstraintSettlementTiming = NativePointerConstraintActionTiming;

pub(crate) fn pointer_constraint_activation_request_id(
    request: &PointerConstraintBackendRequest,
) -> Option<PointerConstraintBackendId> {
    match request {
        PointerConstraintBackendRequest::ActivateLocked { id, .. }
        | PointerConstraintBackendRequest::ActivateConfined { id, .. } => Some(*id),
        _ => None,
    }
}

#[derive(Debug)]
pub(crate) struct NativeInputApplication {
    pub(crate) redraw_requested: bool,
    pub(crate) exit_requested: bool,
    pub(crate) launch: Option<NativeAppLaunchPerf>,
    pub(crate) fallback_attempts: usize,
    pub(crate) fallback_spawn_failed: Option<AstreaShortcutFallbackKind>,
    pub(crate) vt_switch_requested: Option<u8>,
    pub(crate) system_actions: AstreaSystemActionBatch,
    pub(crate) system_action_overflow: bool,
}

pub(crate) fn apply_native_window_action(
    action: NativeWindowAction,
    server: &mut OwnCompositorServer,
    perf: NativePerfLogger,
    resize_perf: &mut NativeResizePerfState,
) -> bool {
    if server.workspace_overview_active()
        && !matches!(
            action,
            NativeWindowAction::ToggleWorkspaceOverview { .. }
                | NativeWindowAction::SwitchWorkspace(_)
                | NativeWindowAction::EndModifierInteraction { .. }
        )
    {
        return false;
    }
    let input_trace_action = native_window_action_trace_name(&action);
    let changed = match action {
        NativeWindowAction::BeginMove {
            x,
            y,
            trigger_button,
        } => {
            if let Some(button) = trigger_button {
                server.begin_window_move_at_with_trigger(x, y, button)
            } else {
                server.begin_window_move_at(x, y)
            }
        }
        NativeWindowAction::BeginResize {
            x,
            y,
            trigger_button,
        } => {
            if let Some(button) = trigger_button {
                server.begin_window_resize_at_with_trigger(x, y, button)
            } else {
                server.begin_window_resize_at(x, y)
            }
        }
        NativeWindowAction::UpdateInteraction { x, y } => server.update_window_interaction(x, y),
        NativeWindowAction::EndModifierInteraction { trigger_button } =>
            server.end_modifier_owned_window_interaction(trigger_button),
        NativeWindowAction::EndInteraction => {
            let was_active = server.window_interaction_active();
            server.end_window_interaction();
            was_active
        }
        NativeWindowAction::CloseActiveWindow => server.close_focused_window(),
        NativeWindowAction::ToggleFullscreen => server.toggle_fullscreen_focused_window(),
        NativeWindowAction::ToggleFocusedWindowLayout => server.toggle_focused_window_layout(),
        NativeWindowAction::ToggleDesktopReveal => server.toggle_desktop_reveal(),
        NativeWindowAction::ToggleWorkspaceOverview { application } => {
            server.toggle_workspace_overview(application)
        }
        NativeWindowAction::SwitchWorkspace(workspace) => {
            server.switch_workspace_leaving_special(workspace)
        }
        NativeWindowAction::MoveFocusedWindowToWorkspace(workspace) => {
            server.move_focused_window_to_workspace(workspace)
        }
        NativeWindowAction::ToggleSpecialWorkspace(special) => {
            server.toggle_special_workspace(special);
            true
        }
        NativeWindowAction::MoveFocusedWindowToOrFromSpecialWorkspace(special) => {
            server.move_focused_window_to_or_from_special_workspace(special)
        }
        NativeWindowAction::MoveFocusedWindowBetweenSpecialWorkspaces(special) => {
            server.move_focused_window_to_special_workspace(special)
        }
    };
    if let Some(action_name) = input_trace_action {
        input_trace_log(|| {
            format!(
                "event=window_interaction action={action_name} accepted={changed} interaction_active={}",
                server.window_interaction_active(),
            )
        });
    }
    resize_perf.observe_action(action, changed, perf);
    changed
}

#[cfg(test)]
mod special_digit_tests {
    use super::*;

    fn special(value: u32) -> SpecialWorkspaceId {
        SpecialWorkspaceId::new(value).expect("non-zero special")
    }

    fn workspace(value: u32) -> WorkspaceId {
        WorkspaceId::new(value).expect("non-zero workspace")
    }

    #[test]
    fn digits_address_the_numbered_specials_only_while_one_is_shown() {
        use SpecialDigitTarget::{AlreadyShown, NotApplicable, Select};
        assert_eq!(special_for_workspace_digit(None, workspace(2)), NotApplicable);
        let shown = Some(special(1));
        assert_eq!(special_for_workspace_digit(shown, workspace(1)), AlreadyShown);
        assert_eq!(
            special_for_workspace_digit(shown, workspace(2)),
            Select(special(2))
        );
        assert_eq!(special_for_workspace_digit(shown, workspace(5)), NotApplicable);
    }
}

#[cfg(test)]
mod libinput_epoch_tests {
    use super::libinput_event_type_is_pending;

    #[test]
    fn exact_budget_exhaustion_is_not_a_continuation_without_a_queued_event() {
        assert!(!libinput_event_type_is_pending(
            ::input::ffi::libinput_event_type_LIBINPUT_EVENT_NONE
        ));
        assert!(libinput_event_type_is_pending(
            ::input::ffi::libinput_event_type_LIBINPUT_EVENT_POINTER_MOTION
        ));
    }
}

#[cfg(test)]
mod scroll_event_tests {
    use super::*;

    #[test]
    fn modern_libinput_scroll_suppresses_duplicated_legacy_axis_events() {
        assert!(!should_forward_libinput_scroll_event(
            LibinputScrollEventKind::LegacyAxis,
        ));
        assert!(should_forward_libinput_scroll_event(
            LibinputScrollEventKind::Wheel,
        ));
        assert!(should_forward_libinput_scroll_event(
            LibinputScrollEventKind::Finger,
        ));
        assert!(should_forward_libinput_scroll_event(
            LibinputScrollEventKind::Continuous,
        ));
    }

    #[test]
    fn wheel_axis_preserves_raw_v120_and_accumulates_legacy_steps() {
        let mut remainder = ScrollV120Remainder::default();
        let component = wheel_axis_component(true, 2.5, || 30.0, &mut remainder, false);

        assert_eq!(component.continuous, Some(2.5));
        assert_eq!(component.value120, Some(30));
        assert_eq!(component.discrete, None);

        let component = wheel_axis_component(true, 2.5, || 90.0, &mut remainder, false);
        assert_eq!(component.value120, Some(90));
        assert_eq!(component.discrete, Some(1));
    }

    #[test]
    fn zero_raw_v120_is_not_a_protocol_step() {
        let mut remainder = ScrollV120Remainder::default();
        let component = wheel_axis_component(true, 0.0, || 0.0, &mut remainder, false);

        assert_eq!(component.value120, None);
        assert_eq!(component.discrete, None);
    }

    #[test]
    fn wheel_remainders_are_independent_per_axis_and_zero_continuous_motion_stops() {
        let mut remainder = ScrollV120Remainder::default();
        assert_eq!(
            wheel_axis_component(true, 1.0, || 60.0, &mut remainder, true).discrete,
            None
        );
        assert_eq!(
            wheel_axis_component(true, 1.0, || 60.0, &mut remainder, true).discrete,
            Some(1)
        );
        assert_eq!(
            wheel_axis_component(true, 1.0, || 120.0, &mut remainder, false).discrete,
            Some(1)
        );

        let finger_stop = continuous_axis_component(true, 0.0);
        assert_eq!(finger_stop.continuous, Some(0.0));
        assert!(finger_stop.stopped);
        assert_eq!(finger_stop.value120, None);
        assert_eq!(finger_stop.discrete, None);

        let absent_axis = continuous_axis_component(false, 0.0);
        assert_eq!(absent_axis.continuous, None);
        assert!(!absent_axis.stopped);
    }
}

#[cfg(test)]
mod routing_transition_tests {
    use super::*;

    fn id(constraint_id: u64, generation: u64) -> PointerConstraintBackendId {
        PointerConstraintBackendId {
            constraint_id,
            generation,
        }
    }

    fn timing(wall_ns: u64, thread_cpu_ns: u64) -> NativePointerConstraintActionTiming {
        NativePointerConstraintActionTiming {
            activation_start: Some(NativePointerTimingPoint {
                wall_ns,
                thread_cpu_ns: Some(thread_cpu_ns),
            }),
            activation_end: Some(NativePointerTimingPoint {
                wall_ns: wall_ns + 1,
                thread_cpu_ns: Some(thread_cpu_ns + 1),
            }),
            wayland_flush_start: Some(NativePointerTimingPoint {
                wall_ns: wall_ns + 2,
                thread_cpu_ns: Some(thread_cpu_ns + 2),
            }),
            wayland_flush_end: Some(NativePointerTimingPoint {
                wall_ns: wall_ns + 3,
                thread_cpu_ns: Some(thread_cpu_ns + 3),
            }),
        }
    }

    #[test]
    fn deactivation_a_does_not_receive_activation_b_timing() {
        let transition_a = NativeInputRoutingTransition::LockedDeactivated(id(22, 4));
        let transition_b = NativeInputRoutingTransition::LockedActivated(id(23, 5));
        let timing_a = NativePointerConstraintActionTiming::default();
        let timing_b = timing(200, 20);
        let mut selected = None;

        select_pointer_transition_evidence(&mut selected, transition_a, timing_a, None, None);
        select_pointer_transition_evidence(&mut selected, transition_b, timing_b, None, None);

        assert_eq!(
            selected,
            Some(NativePointerTransitionEvidence {
                transition: transition_a,
                action_timing: timing_a,
                constraint_region_resolution_duration_ns: None,
                constraint_region_resolution_thread_cpu_ns: None,
                transition_context: None,
            })
        );
    }

    #[test]
    fn selected_activation_keeps_wall_and_thread_cpu_timing_from_same_action() {
        let transition = NativeInputRoutingTransition::LockedActivated(id(22, 4));
        let action_timing = timing(200, 20);
        let mut selected = None;

        select_pointer_transition_evidence(&mut selected, transition, action_timing, None, None);

        assert_eq!(selected.unwrap().action_timing, action_timing);
    }

    #[test]
    fn selected_confined_activation_keeps_region_resolution_timing_with_transition() {
        let transition = NativeInputRoutingTransition::ConfinedActivated(id(22, 4));
        let mut selected = None;
        select_pointer_transition_evidence(
            &mut selected,
            transition,
            NativePointerConstraintActionTiming::default(),
            Some(PointerConstraintRegionResolutionTiming {
                duration_ns: 37,
                thread_cpu_ns: Some(19),
            }),
            None,
        );

        let selected = selected.expect("transition evidence");
        assert_eq!(selected.constraint_region_resolution_duration_ns, Some(37));
        assert_eq!(
            selected.constraint_region_resolution_thread_cpu_ns,
            Some(19)
        );
    }

    #[test]
    fn selected_locked_activation_keeps_region_resolution_timing() {
        let transition = NativeInputRoutingTransition::LockedActivated(id(26, 1));
        let resolved = ResolvedPointerConstraintBackendRequest {
            request: PointerConstraintBackendRequest::ActivateLocked { id: id(26, 1) },
            locked_anchor: Some(CompositorOutputPosition { x: 4.0, y: 5.0 }),
            region_resolution_timing: Some(PointerConstraintRegionResolutionTiming {
                duration_ns: 37,
                thread_cpu_ns: Some(19),
            }),
        };
        let mut selected = None;

        select_pointer_transition_evidence(
            &mut selected,
            transition,
            NativePointerConstraintActionTiming::default(),
            resolved.region_resolution_timing,
            None,
        );

        let selected = selected.expect("locked activation evidence");
        assert_eq!(
            selected.transition,
            NativeInputRoutingTransition::LockedActivated(id(26, 1))
        );
        assert_eq!(selected.constraint_region_resolution_duration_ns, Some(37));
        assert_eq!(
            selected.constraint_region_resolution_thread_cpu_ns,
            Some(19)
        );

        let mut selected = None;
        select_pointer_transition_evidence(
            &mut selected,
            NativeInputRoutingTransition::LockedDeactivated(id(26, 1)),
            NativePointerConstraintActionTiming::default(),
            None,
            None,
        );
        select_pointer_transition_evidence(
            &mut selected,
            NativeInputRoutingTransition::LockedActivated(id(27, 1)),
            NativePointerConstraintActionTiming::default(),
            resolved.region_resolution_timing,
            None,
        );
        let selected = selected.expect("deactivation evidence");
        assert_eq!(selected.constraint_region_resolution_duration_ns, None);
        assert_eq!(selected.constraint_region_resolution_thread_cpu_ns, None);
    }

    #[test]
    fn successful_backend_activation_produces_one_scheduler_transition() {
        let mut backend = NativePointerConstraintBackend::new();
        let constraint_id = id(22, 4);
        let action = backend.handle_resolved_request(
            PointerConstraintBackendRequest::ActivateLocked { id: constraint_id },
            CompositorOutputPosition { x: 12.5, y: 18.25 },
            Some(CompositorOutputPosition { x: 20.0, y: 30.0 }),
        );

        assert_eq!(
            native_pointer_routing_transition(&action),
            Some(NativeInputRoutingTransition::LockedActivated(constraint_id))
        );
    }

    #[test]
    fn stale_or_rejected_actions_do_not_produce_scheduler_transitions() {
        let mut backend = NativePointerConstraintBackend::new();
        let active_id = id(23, 1);
        let rejected_id = id(24, 1);
        backend.handle_request(
            PointerConstraintBackendRequest::ActivateLocked { id: active_id },
            CompositorOutputPosition { x: 1.0, y: 2.0 },
        );
        let rejected = backend.handle_request(
            PointerConstraintBackendRequest::ActivateConfined {
                id: rejected_id,
                region: OutputRegion::from_rect(OutputRect::new(0.0, 0.0, 10.0, 10.0).unwrap()),
                region_resolution_timing: None,
            },
            CompositorOutputPosition { x: 1.0, y: 2.0 },
        );
        let stale_deactivation = backend.handle_request(
            PointerConstraintBackendRequest::Deactivate {
                id: rejected_id,
                restore_position: None,
                restore_origin: None,
            },
            CompositorOutputPosition { x: 1.0, y: 2.0 },
        );
        let visibility = backend.handle_request(
            PointerConstraintBackendRequest::ApplyCursorVisibility { visible: false },
            CompositorOutputPosition { x: 1.0, y: 2.0 },
        );

        assert!(native_pointer_routing_transition(&rejected).is_none());
        assert!(native_pointer_routing_transition(&stale_deactivation).is_none());
        assert!(native_pointer_routing_transition(&visibility).is_none());
    }

    #[test]
    fn successful_deactivation_preserves_the_mode_in_the_transition() {
        let mut backend = NativePointerConstraintBackend::new();
        let constraint_id = id(25, 1);
        backend.handle_request(
            PointerConstraintBackendRequest::ActivateConfined {
                id: constraint_id,
                region: OutputRegion::from_rect(OutputRect::new(0.0, 0.0, 10.0, 10.0).unwrap()),
                region_resolution_timing: None,
            },
            CompositorOutputPosition { x: 1.0, y: 2.0 },
        );
        let action = backend.handle_request(
            PointerConstraintBackendRequest::Deactivate {
                id: constraint_id,
                restore_position: None,
                restore_origin: None,
            },
            CompositorOutputPosition { x: 1.0, y: 2.0 },
        );

        assert_eq!(
            native_pointer_routing_transition(&action),
            Some(NativeInputRoutingTransition::ConfinedDeactivated(
                constraint_id
            ))
        );
    }
}
