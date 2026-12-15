//! Game controllers as a sign that somebody is using the computer.
//!
//! The compositor's idle clock follows keyboards and pointers. Controllers are
//! read here instead, and only every now and then: the caller polls them with
//! pauses, so a game being played does not wake the daemon for each report.

use std::collections::HashMap;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::path::{Path, PathBuf};

use evdev::{AbsoluteAxisCode, Device, EventSummary, KeyCode};

const INPUT_DIRECTORY: &str = "/dev/input";
/// Part of its range a stick or trigger has to move; worn sticks drift.
const AXIS_TRAVEL: f32 = 0.15;

/// The last position of an axis that counted as a movement.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Axis {
    reference: i32,
    travel: f32,
}

impl Axis {
    fn new(value: i32, minimum: i32, maximum: i32) -> Self {
        Self {
            reference: value,
            travel: (maximum as f32 - minimum as f32).max(1.0) * AXIS_TRAVEL,
        }
    }

    fn moved(&mut self, value: i32) -> bool {
        let moved = (value as f32 - self.reference as f32).abs() >= self.travel;
        if moved {
            self.reference = value;
        }
        moved
    }
}

struct Controller {
    device: Device,
    axes: HashMap<u16, Axis>,
}

impl Controller {
    /// `None` when the device is not a controller or may not be read.
    fn open(path: &Path) -> Option<Self> {
        let device = Device::open(path).ok()?;
        if !is_controller(&device) {
            return None;
        }
        device.set_nonblocking(true).ok()?;
        let axes = device
            .get_absinfo()
            .ok()?
            .map(|(axis, info)| {
                (
                    axis.0,
                    Axis::new(info.value(), info.minimum(), info.maximum()),
                )
            })
            .collect();
        Some(Self { device, axes })
    }

    /// Reads everything waiting; whether any of it was somebody playing.
    fn drain(&mut self) -> io::Result<bool> {
        let mut used = false;
        loop {
            match self.device.fetch_events() {
                Ok(events) => {
                    for event in events {
                        used |= match event.destructure() {
                            EventSummary::Key(_, _, value) => value == 1,
                            EventSummary::AbsoluteAxis(_, axis, value) => self
                                .axes
                                .get_mut(&axis.0)
                                .is_some_and(|axis| axis.moved(value)),
                            _ => false,
                        };
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(used),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }
}

fn is_controller(device: &Device) -> bool {
    let buttons = device.supported_keys().is_some_and(|keys| {
        // Keyboards with made-up joystick axes are not controllers.
        !keys.contains(KeyCode::KEY_A)
            && keys.iter().any(|key| (0x120..=0x13f).contains(&key.code()))
    });
    buttons
        && device.supported_absolute_axes().is_some_and(|axes| {
            (axes.contains(AbsoluteAxisCode::ABS_X) && axes.contains(AbsoluteAxisCode::ABS_Y))
                || (axes.contains(AbsoluteAxisCode::ABS_HAT0X)
                    && axes.contains(AbsoluteAxisCode::ABS_HAT0Y))
        })
}

/// Every controller this session may read, following hotplug.
pub struct Controllers {
    watch: std::fs::File,
    open: HashMap<PathBuf, Controller>,
}

impl Controllers {
    pub fn new() -> io::Result<Self> {
        // SAFETY: plain syscalls; the descriptor is checked and then owned by
        // the file, and the path literal is NUL-terminated.
        let watch = unsafe {
            let fd = libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let file = std::fs::File::from_raw_fd(fd);
            // udev grants access to the session after creating the node.
            let mask = libc::IN_CREATE | libc::IN_ATTRIB;
            if libc::inotify_add_watch(fd, c"/dev/input".as_ptr(), mask) < 0 {
                return Err(io::Error::last_os_error());
            }
            file
        };
        let mut controllers = Self {
            watch,
            open: HashMap::new(),
        };
        controllers.scan();
        Ok(controllers)
    }

    pub fn watch_fd(&self) -> RawFd {
        self.watch.as_raw_fd()
    }

    pub fn device_fds(&self) -> impl Iterator<Item = RawFd> + '_ {
        self.open.values().map(|one| one.device.as_raw_fd())
    }

    pub fn is_empty(&self) -> bool {
        self.open.is_empty()
    }

    /// Devices came or changed.
    pub fn rescan(&mut self) {
        let mut buffer = [0u8; 4096];
        while io::Read::read(&mut &self.watch, &mut buffer).is_ok_and(|read| read > 0) {}
        self.scan();
    }

    fn scan(&mut self) {
        let Ok(entries) = std::fs::read_dir(INPUT_DIRECTORY) else {
            return;
        };
        for path in entries.flatten().map(|entry| entry.path()) {
            let is_event = path
                .file_name()
                .is_some_and(|name| name.as_encoded_bytes().starts_with(b"event"));
            if is_event
                && !self.open.contains_key(&path)
                && let Some(controller) = Controller::open(&path)
            {
                self.open.insert(path, controller);
            }
        }
    }

    /// Reads every controller, dropping the ones that were unplugged; whether
    /// somebody used one since the last call.
    pub fn used(&mut self) -> bool {
        let mut used = false;
        self.open.retain(|_, controller| match controller.drain() {
            Ok(now) => {
                used |= now;
                true
            }
            Err(_) => false,
        });
        used
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drift_is_not_a_movement() {
        let mut stick = Axis::new(300, -32768, 32767);
        assert!(!stick.moved(-900));
        assert!(!stick.moved(1500));
        assert!(stick.moved(20000));
        assert!(!stick.moved(20400));
        assert!(stick.moved(0));
    }

    #[test]
    fn a_direction_pad_moves_by_one_step() {
        let mut hat = Axis::new(0, -1, 1);
        assert!(!hat.moved(0));
        assert!(hat.moved(1));
        assert!(hat.moved(0));
    }
}
