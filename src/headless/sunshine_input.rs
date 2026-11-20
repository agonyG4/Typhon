use std::{
    collections::BTreeSet,
    fs, io,
    os::{
        fd::{AsRawFd, RawFd},
        unix::fs::MetadataExt,
    },
    path::Path,
};

use evdev::{
    AbsInfo, AbsoluteAxisCode, BusType, Device, EventSummary, InputEvent, RelativeAxisCode,
    SynchronizationCode,
};
use oblivion_one::compositor::{
    OwnCompositorServer, PointerAxisComponent, PointerAxisFrame, PointerAxisSource,
};

use crate::native_output::{PointerMotionSample, RelativeMotion};

use super::gpu::GpuSession;

const SCAN_INTERVAL_NS: u64 = 250_000_000;

#[derive(Default)]
pub(super) struct SunshineInput {
    devices: Vec<RemoteDevice>,
    next_scan_ns: u64,
}

impl SunshineInput {
    pub(super) fn refresh(&mut self, now: u64) {
        if now < self.next_scan_ns {
            return;
        }
        self.next_scan_ns = now + SCAN_INTERVAL_NS;
        let Ok(entries) = fs::read_dir("/dev/input") else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !entry.file_name().as_encoded_bytes().starts_with(b"event") {
                continue;
            }
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            let number = metadata.rdev();
            if self.devices.iter().any(|device| device.number == number) {
                continue;
            }
            let udev_path = format!(
                "/run/udev/data/c{}:{}",
                libc::major(number),
                libc::minor(number)
            );
            if !fs::read_to_string(udev_path).is_ok_and(|data| {
                data.lines().any(|line| line == "E:TYPHON_SUNSHINE_INPUT=1")
                    && data
                        .lines()
                        .any(|line| line == "E:LIBINPUT_IGNORE_DEVICE=1")
            }) {
                continue;
            }
            match RemoteDevice::open(&path, number) {
                Ok(device) => {
                    eprintln!("headless: registered Sunshine input {}", path.display());
                    self.devices.push(device);
                }
                Err(error) => eprintln!("headless: cannot attach {}: {error}", path.display()),
            }
        }
    }

    pub(super) fn scan_timeout_ms(&self, now: u64) -> i32 {
        self.next_scan_ns.saturating_sub(now).div_ceil(1_000_000) as i32
    }

    pub(super) fn fds(&self) -> impl Iterator<Item = RawFd> + '_ {
        self.devices.iter().map(|device| device.device.as_raw_fd())
    }

    pub(super) fn dispatch(
        &mut self,
        ready: &[RawFd],
        server: &mut OwnCompositorServer,
        gpu: &mut GpuSession,
        pointer: &mut (f64, f64),
        size: (u32, u32),
    ) {
        self.devices.retain_mut(|device| {
            if !ready.contains(&device.device.as_raw_fd()) {
                return true;
            }
            match device
                .device
                .fetch_events()
                .map(|events| events.collect::<Vec<_>>())
            {
                Ok(events) => {
                    for event in events {
                        device.dispatch(event, server, gpu, pointer, size);
                    }
                    true
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    true
                }
                Err(_) => {
                    for code in std::mem::take(&mut device.held) {
                        device.send_key(server, code, false);
                    }
                    false
                }
            }
        });
    }
}

struct RemoteDevice {
    device: Device,
    number: u64,
    keyboard: bool,
    held: BTreeSet<u16>,
    motion: (f64, f64),
    axes: Option<[AbsInfo; 2]>,
    absolute_changed: bool,
    wheel: (f64, f64),
    high_resolution_wheel: (bool, bool),
}

impl RemoteDevice {
    fn open(path: &Path, number: u64) -> io::Result<Self> {
        let mut device = Device::open(path)?;
        let id = device.input_id();
        let keyboard = match (id.bus_type(), id.vendor(), id.product(), device.name()) {
            (BusType::BUS_USB, 0x1209, 2, Some("libvirtualhid Keyboard")) => true,
            (
                BusType::BUS_USB,
                0x1209,
                3,
                Some("libvirtualhid Mouse" | "libvirtualhid Mouse (Absolute)"),
            ) => false,
            _ => return Err(io::Error::other("unexpected Sunshine device")),
        };
        let mut axes = [None; 2];
        for (code, info) in device.get_absinfo()? {
            if code == AbsoluteAxisCode::ABS_X {
                axes[0] = Some(info);
            } else if code == AbsoluteAxisCode::ABS_Y {
                axes[1] = Some(info);
            }
        }
        let [x, y] = axes;
        let high_resolution_wheel =
            device
                .supported_relative_axes()
                .map_or((false, false), |axes| {
                    (
                        axes.contains(RelativeAxisCode::REL_HWHEEL_HI_RES),
                        axes.contains(RelativeAxisCode::REL_WHEEL_HI_RES),
                    )
                });
        device.set_nonblocking(true)?;
        device.grab()?;
        Ok(Self {
            device,
            number,
            keyboard,
            held: BTreeSet::new(),
            motion: (0.0, 0.0),
            axes: x.zip(y).map(|(x, y)| [x, y]),
            absolute_changed: false,
            wheel: (0.0, 0.0),
            high_resolution_wheel,
        })
    }

    fn send_key(&self, server: &mut OwnCompositorServer, code: u16, pressed: bool) {
        if self.keyboard {
            server.send_keyboard_key(u32::from(code), pressed);
        } else {
            server.send_pointer_button(u32::from(code), pressed);
        }
    }

    fn dispatch(
        &mut self,
        event: InputEvent,
        server: &mut OwnCompositorServer,
        gpu: &mut GpuSession,
        pointer: &mut (f64, f64),
        size: (u32, u32),
    ) {
        match event.destructure() {
            EventSummary::Key(_, key, value @ (0 | 1)) => {
                let pressed = value == 1;
                let changed = if pressed {
                    self.held.insert(key.0)
                } else {
                    self.held.remove(&key.0)
                };
                if changed {
                    if !self.keyboard {
                        self.flush_motion(server, gpu, pointer, size);
                    }
                    self.send_key(server, key.0, pressed);
                }
            }
            EventSummary::RelativeAxis(_, RelativeAxisCode::REL_X, value) => {
                self.motion.0 += f64::from(value)
            }
            EventSummary::RelativeAxis(_, RelativeAxisCode::REL_Y, value) => {
                self.motion.1 += f64::from(value)
            }
            EventSummary::RelativeAxis(_, RelativeAxisCode::REL_HWHEEL, value)
                if !self.high_resolution_wheel.0 =>
            {
                self.wheel.0 += f64::from(value)
            }
            EventSummary::RelativeAxis(_, RelativeAxisCode::REL_WHEEL, value)
                if !self.high_resolution_wheel.1 =>
            {
                self.wheel.1 -= f64::from(value)
            }
            EventSummary::RelativeAxis(_, RelativeAxisCode::REL_HWHEEL_HI_RES, value) => {
                self.wheel.0 += f64::from(value) / 120.0
            }
            EventSummary::RelativeAxis(_, RelativeAxisCode::REL_WHEEL_HI_RES, value) => {
                self.wheel.1 -= f64::from(value) / 120.0
            }
            EventSummary::AbsoluteAxis(_, axis, value) => {
                let Some(axes) = &mut self.axes else {
                    return;
                };
                let entry = match axis {
                    AbsoluteAxisCode::ABS_X => &mut axes[0],
                    AbsoluteAxisCode::ABS_Y => &mut axes[1],
                    _ => return,
                };
                *entry = AbsInfo::new(
                    value,
                    entry.minimum(),
                    entry.maximum(),
                    entry.fuzz(),
                    entry.flat(),
                    entry.resolution(),
                );
                self.absolute_changed = true;
            }
            EventSummary::Synchronization(_, SynchronizationCode::SYN_REPORT, _) => {
                self.flush_motion(server, gpu, pointer, size);
                let (horizontal, vertical) = std::mem::take(&mut self.wheel);
                if (horizontal, vertical) != (0.0, 0.0) {
                    let axis = |value: f64| PointerAxisComponent {
                        continuous: (value != 0.0).then_some(value * 15.0),
                        value120: (value != 0.0).then_some((value * 120.0).round() as i32),
                        discrete: (value.abs() >= 1.0).then_some(value as i32),
                        stopped: false,
                    };
                    server.send_pointer_axis_frame(PointerAxisFrame {
                        timestamp_usec: super::monotonic_ns() / 1000,
                        source: PointerAxisSource::Wheel,
                        horizontal: axis(horizontal),
                        vertical: axis(vertical),
                    });
                }
            }
            _ => {}
        }
    }

    fn flush_motion(
        &mut self,
        server: &mut OwnCompositorServer,
        gpu: &mut GpuSession,
        pointer: &mut (f64, f64),
        size: (u32, u32),
    ) {
        let (dx, dy) = std::mem::take(&mut self.motion);
        let ts = super::monotonic_ns() / 1000;
        if (dx, dy) != (0.0, 0.0) {
            let motion = RelativeMotion {
                dx,
                dy,
                dx_unaccelerated: dx,
                dy_unaccelerated: dy,
            };
            gpu.move_pointer(server, pointer, PointerMotionSample::relative(ts, motion));
        }
        if std::mem::take(&mut self.absolute_changed)
            && let Some([x, y]) = self.axes
        {
            let sample =
                PointerMotionSample::absolute(ts, scaled_axis(x, size.0), scaled_axis(y, size.1));
            gpu.move_pointer(server, pointer, sample);
        }
    }
}

fn scaled_axis(axis: AbsInfo, size: u32) -> f64 {
    let min = f64::from(axis.minimum());
    let range = (f64::from(axis.maximum()) - min).max(1.0);
    ((f64::from(axis.value()) - min) / range).clamp(0.0, 1.0) * f64::from(size.saturating_sub(1))
}
