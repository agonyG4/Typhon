//! Requests over D-Bus to keep the computer awake, and GameMode.
//!
//! Games and browsers that do not use the Wayland idle inhibitor ask through
//! `org.freedesktop.ScreenSaver` or `org.freedesktop.PowerManagement.Inhibit`.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures_lite::future::{block_on, or};
use zbus::fdo::{DBusProxy, RequestNameFlags};
use zbus::message::Header;
use zbus::{Connection, interface};

use super::Stage;

/// An answer that takes longer is not waited for.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(2);
/// More than any session needs; keeps a broken client from piling them up.
const MAX_REQUESTS: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    /// Display, suspend and shutdown.
    Session,
    /// Suspend and shutdown.
    Power,
}

#[derive(Debug)]
struct Request {
    cookie: u32,
    sender: String,
    scope: Scope,
}

#[derive(Debug, Default)]
struct Requests {
    active: Vec<Request>,
    last_cookie: u32,
    /// Somebody stopped needing the computer, which counts as using it.
    activity: bool,
}

impl Requests {
    fn add(&mut self, sender: &str, scope: Scope) -> Option<u32> {
        if self.active.len() >= MAX_REQUESTS {
            return None;
        }
        self.last_cookie = self.last_cookie.checked_add(1).unwrap_or(1);
        self.active.push(Request {
            cookie: self.last_cookie,
            sender: sender.to_owned(),
            scope,
        });
        Some(self.last_cookie)
    }

    fn remove(&mut self, matches: impl Fn(&Request) -> bool) -> bool {
        let before = self.active.len();
        self.active.retain(|request| !matches(request));
        let removed = self.active.len() != before;
        self.activity |= removed;
        removed
    }

    fn hold(&self, stage: Stage) -> bool {
        self.active
            .iter()
            .any(|request| request.scope == Scope::Session || stage != Stage::DisplayOff)
    }
}

#[derive(Clone)]
struct Shared {
    requests: Arc<Mutex<Requests>>,
    wake: Arc<OwnedFd>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Requests> {
        self.requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn notify(&self) {
        let one = 1u64.to_ne_bytes();
        // SAFETY: an eventfd takes exactly the eight bytes passed here.
        unsafe { libc::write(self.wake.as_raw_fd(), one.as_ptr().cast(), one.len()) };
    }

    fn inhibit(&self, header: &Header<'_>, scope: Scope) -> zbus::fdo::Result<u32> {
        let sender = header
            .sender()
            .ok_or_else(|| zbus::fdo::Error::Failed("no sender".into()))?;
        self.lock()
            .add(sender.as_str(), scope)
            .ok_or_else(|| zbus::fdo::Error::LimitsExceeded("too many requests".into()))
    }

    fn uninhibit(&self, header: &Header<'_>, cookie: u32) {
        let sender = header.sender().map(|name| name.as_str());
        let removed = self
            .lock()
            .remove(|request| request.cookie == cookie && Some(request.sender.as_str()) == sender);
        if removed {
            self.notify();
        }
    }
}

struct ScreenSaver(Shared);

#[interface(name = "org.freedesktop.ScreenSaver")]
impl ScreenSaver {
    fn inhibit(
        &self,
        #[zbus(header)] header: Header<'_>,
        _application_name: &str,
        _reason_for_inhibit: &str,
    ) -> zbus::fdo::Result<u32> {
        self.0.inhibit(&header, Scope::Session)
    }

    fn un_inhibit(&self, #[zbus(header)] header: Header<'_>, cookie: u32) {
        self.0.uninhibit(&header, cookie);
    }

    fn simulate_user_activity(&self) {
        self.0.lock().activity = true;
        self.0.notify();
    }
}

struct PowerManagement(Shared);

#[interface(name = "org.freedesktop.PowerManagement.Inhibit")]
impl PowerManagement {
    fn inhibit(
        &self,
        #[zbus(header)] header: Header<'_>,
        _application: &str,
        _reason: &str,
    ) -> zbus::fdo::Result<u32> {
        self.0.inhibit(&header, Scope::Power)
    }

    fn un_inhibit(&self, #[zbus(header)] header: Header<'_>, cookie: u32) {
        self.0.uninhibit(&header, cookie);
    }

    fn has_inhibit(&self) -> bool {
        !self.0.lock().active.is_empty()
    }
}

/// The requests of this session. Dropping it gives the names back.
pub struct Inhibitors {
    shared: Shared,
    connection: Connection,
}

impl Inhibitors {
    pub fn serve() -> Result<Self, Box<dyn std::error::Error>> {
        // SAFETY: plain syscall; the descriptor is checked before it is owned.
        let wake = unsafe {
            let fd = libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK);
            if fd < 0 {
                return Err(io::Error::last_os_error().into());
            }
            OwnedFd::from_raw_fd(fd)
        };
        let shared = Shared {
            requests: Arc::default(),
            wake: Arc::new(wake),
        };
        let connection = block_on(async {
            let connection = zbus::connection::Builder::session()?
                // Both paths are in use by applications.
                .serve_at("/ScreenSaver", ScreenSaver(shared.clone()))?
                .serve_at("/org/freedesktop/ScreenSaver", ScreenSaver(shared.clone()))?
                .serve_at(
                    "/org/freedesktop/PowerManagement/Inhibit",
                    PowerManagement(shared.clone()),
                )?
                .build()
                .await?;
            for name in [
                "org.freedesktop.ScreenSaver",
                "org.freedesktop.PowerManagement",
            ] {
                // Another service may have it, as when nested in a desktop.
                if let Err(error) = connection
                    .request_name_with_flags(name, RequestNameFlags::DoNotQueue.into())
                    .await
                {
                    eprintln!("astrea-powerd: {name}: {error}");
                }
            }
            zbus::Result::Ok(connection)
        })?;
        Ok(Self { shared, connection })
    }

    pub fn wake_fd(&self) -> RawFd {
        self.shared.wake.as_raw_fd()
    }

    /// Whether the idle times should start over.
    pub fn take_activity(&self) -> bool {
        let mut count = [0u8; 8];
        // SAFETY: an eventfd fills exactly the eight bytes passed here.
        unsafe { libc::read(self.wake_fd(), count.as_mut_ptr().cast(), count.len()) };
        std::mem::take(&mut self.shared.lock().activity)
    }

    /// Whether an application or a running game stops this stage.
    pub fn hold(&self, stage: Stage) -> bool {
        // A client that went away starts the idle times over; see `take_activity`.
        self.drop_gone_clients()
            || self.shared.lock().hold(stage)
            // No answer is a reason to look again later, not to turn things off.
            || ask(async { Ok(self.games_running().await.unwrap_or(false)) }).unwrap_or(true)
    }

    /// Forgets clients that quit without taking their requests back; whether
    /// there were any.
    fn drop_gone_clients(&self) -> bool {
        let mut senders: Vec<String> = self
            .shared
            .lock()
            .active
            .iter()
            .map(|request| request.sender.clone())
            .collect();
        senders.sort_unstable();
        senders.dedup();
        let mut dropped = false;
        for sender in senders {
            if ask(self.has_owner(&sender)) == Some(false) {
                self.shared
                    .lock()
                    .remove(|request| request.sender == sender);
                self.shared.notify();
                dropped = true;
            }
        }
        dropped
    }

    async fn has_owner(&self, name: &str) -> zbus::Result<bool> {
        let bus = DBusProxy::new(&self.connection).await?;
        Ok(bus.name_has_owner(name.try_into()?).await?)
    }

    /// Games registered with GameMode, without starting it to ask.
    async fn games_running(&self) -> zbus::Result<bool> {
        const GAME_MODE: &str = "com.feralinteractive.GameMode";
        if !self.has_owner(GAME_MODE).await? {
            return Ok(false);
        }
        let proxy = zbus::proxy::Builder::<zbus::Proxy<'_>>::new(&self.connection)
            .destination(GAME_MODE)?
            .path("/com/feralinteractive/GameMode")?
            .interface(GAME_MODE)?
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await?;
        Ok(proxy.get_property::<i32>("ClientCount").await? > 0)
    }
}

/// The answer from the bus, if it comes.
fn ask(question: impl Future<Output = zbus::Result<bool>>) -> Option<bool> {
    block_on(or(async { question.await.ok() }, async {
        async_io::Timer::after(ANSWER_TIMEOUT).await;
        None
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_hold_their_scope_until_taken_back() {
        let mut requests = Requests::default();
        assert!(!requests.hold(Stage::Suspend));
        let download = requests.add(":1.1", Scope::Power).unwrap();
        assert!(requests.hold(Stage::Suspend));
        assert!(requests.hold(Stage::Shutdown));
        assert!(!requests.hold(Stage::DisplayOff));
        let game = requests.add(":1.2", Scope::Session).unwrap();
        assert_ne!(download, game);
        assert!(requests.hold(Stage::DisplayOff));
        assert!(!requests.activity);
        assert!(requests.remove(|request| request.cookie == game));
        assert!(requests.activity);
        assert!(!requests.hold(Stage::DisplayOff));
        assert!(!requests.remove(|request| request.cookie == game));
    }

    #[test]
    fn requests_are_bounded() {
        let mut requests = Requests::default();
        for _ in 0..MAX_REQUESTS {
            assert!(requests.add(":1.1", Scope::Session).is_some());
        }
        assert!(requests.add(":1.1", Scope::Session).is_none());
    }
}
