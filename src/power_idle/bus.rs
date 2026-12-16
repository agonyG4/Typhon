//! What the idle power services share to talk over D-Bus from a `poll` loop.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::Duration;

use futures_lite::future::{block_on, or};
use zbus::Connection;
use zbus::fdo::DBusProxy;

pub(super) const GAME_MODE: &str = "com.feralinteractive.GameMode";
/// An answer that takes longer is not waited for.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(2);

/// The result of an exchange over the bus, if it ends in time.
pub(super) fn within<T>(exchange: impl Future<Output = T>) -> Option<T> {
    block_on(or(async { Some(exchange.await) }, async {
        async_io::Timer::after(ANSWER_TIMEOUT).await;
        None
    }))
}

pub(super) async fn has_owner(connection: &Connection, name: &str) -> zbus::Result<bool> {
    let bus = DBusProxy::new(connection).await?;
    Ok(bus.name_has_owner(name.try_into()?).await?)
}

/// GameMode, unless it is not running.
async fn game_mode(connection: &Connection) -> zbus::Result<Option<zbus::Proxy<'static>>> {
    if !has_owner(connection, GAME_MODE).await? {
        return Ok(None);
    }
    zbus::proxy::Builder::<zbus::Proxy<'_>>::new(connection)
        .destination(GAME_MODE)?
        .path("/com/feralinteractive/GameMode")?
        .interface(GAME_MODE)?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .map(Some)
}

/// Whether any game is registered with GameMode, without starting it to ask.
pub(super) async fn games_registered(connection: &Connection) -> zbus::Result<bool> {
    let Some(proxy) = game_mode(connection).await? else {
        return Ok(false);
    };
    Ok(proxy.get_property::<i32>("ClientCount").await? > 0)
}

/// The processes of those games; nothing if GameMode does not say.
pub(super) fn registered_pids() -> Option<Vec<u32>> {
    within(async {
        let connection = Connection::session().await?;
        let Some(proxy) = game_mode(&connection).await? else {
            return zbus::Result::Ok(Vec::new());
        };
        let games: Vec<(i32, zbus::zvariant::OwnedObjectPath)> =
            proxy.call("ListGames", &()).await?;
        Ok(games
            .into_iter()
            .filter_map(|(pid, _)| u32::try_from(pid).ok())
            .collect())
    })?
    .ok()
}

/// Wakes a `poll` loop from the bus thread.
pub(super) fn event_fd() -> io::Result<OwnedFd> {
    // SAFETY: plain syscall; the descriptor is checked before it is owned.
    unsafe {
        let fd = libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedFd::from_raw_fd(fd))
    }
}

pub(super) fn notify(wake: &OwnedFd) {
    let one = 1u64.to_ne_bytes();
    // SAFETY: an eventfd takes exactly the eight bytes passed here.
    unsafe { libc::write(wake.as_raw_fd(), one.as_ptr().cast(), one.len()) };
}

pub(super) fn drain(wake: &OwnedFd) {
    let mut count = [0u8; 8];
    // SAFETY: an eventfd fills exactly the eight bytes passed here.
    unsafe { libc::read(wake.as_raw_fd(), count.as_mut_ptr().cast(), count.len()) };
}
