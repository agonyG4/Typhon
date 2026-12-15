//! Optional system conditions, sampled off the reactor and render threads.
//! No D-Bus or sysfs work when both policies are disabled.
use std::{path::Path, sync::{OnceLock, atomic::{AtomicU8, Ordering}}, time::Duration};

const GAME: u8 = 1;
const BATTERY: u8 = 2;
static REQUESTED: AtomicU8 = AtomicU8::new(0);
static OBSERVED: AtomicU8 = AtomicU8::new(0);
static WORKER: OnceLock<Option<std::thread::Thread>> = OnceLock::new();

pub(super) fn configure(game: bool, battery: bool) {
    let mask = u8::from(game) * GAME | u8::from(battery) * BATTERY;
    if REQUESTED.load(Ordering::Acquire) == mask { return; }
    REQUESTED.store(mask, Ordering::Release);
    OBSERVED.fetch_and(mask, Ordering::AcqRel);
    if mask != 0 {
        if let Some(worker) = WORKER.get_or_init(|| {
            match oblivion_one::native::scheduling_qos::spawn_background("wallpaper-policy", run) {
                Ok(handle) => Some(handle.thread().clone()),
                Err(error) => { eprintln!("wallpaper policy observer unavailable: {error}"); None }
            }
        }) {
            worker.unpark();
        } else {
            REQUESTED.store(0, Ordering::Release);
        }
    } else if let Some(Some(worker)) = WORKER.get() {
        worker.unpark();
    }
}
pub(super) fn current() -> (bool, bool) {
    let bits = OBSERVED.load(Ordering::Acquire) & REQUESTED.load(Ordering::Acquire);
    (bits & GAME != 0, bits & BATTERY != 0)
}
pub(super) fn enabled() -> bool { REQUESTED.load(Ordering::Acquire) != 0 }

fn run() {
    let mut connection = None;
    loop {
        let mask = REQUESTED.load(Ordering::Acquire);
        if mask == 0 {
            connection = None;
            OBSERVED.store(0, Ordering::Release);
            std::thread::park();
            continue;
        }
        let battery = mask & BATTERY != 0 && on_battery(Path::new("/sys/class/power_supply"));
        let game = if mask & GAME != 0 {
            oblivion_one::power_idle::games::session_marked() || async_io::block_on(futures_lite::future::race(
                async { game_mode(&mut connection).await },
                async { async_io::Timer::after(Duration::from_millis(750)).await; false },
            ))
        } else { connection = None; false };
        let bits = u8::from(game) * GAME | u8::from(battery) * BATTERY;
        OBSERVED.store(bits & REQUESTED.load(Ordering::Acquire), Ordering::Release);
        std::thread::park_timeout(Duration::from_secs(1));
    }
}

async fn game_mode(connection: &mut Option<zbus::Connection>) -> bool {
    use zbus::{Proxy, proxy::MethodFlags, zvariant::OwnedValue};
    if connection.is_none() {
        *connection = match zbus::connection::Builder::session() {
            Ok(builder) => builder.method_timeout(Duration::from_millis(500)).build().await.ok(),
            Err(_) => None,
        };
    }
    let Some(conn) = connection.as_ref() else { return false; };
    let result = async {
        let proxy = Proxy::new(conn, "com.feralinteractive.GameMode", "/com/feralinteractive/GameMode", "org.freedesktop.DBus.Properties").await?;
        let value: Option<OwnedValue> = proxy.call_with_flags(
            "Get", MethodFlags::NoAutoStart.into(),
            &("com.feralinteractive.GameMode", "ClientCount"),
        ).await?;
        Ok::<_, zbus::Error>(value.and_then(|v| i32::try_from(v).ok()).is_some_and(|count| count > 0))
    }.await;
    match result {
        Ok(active) => active,
        Err(_) => { *connection = None; false }
    }
}

fn on_battery(root: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(root) else { return false; };
    let mut battery_present = false;
    let mut discharging = false;
    let mut ac_known = false;
    let mut ac_online = false;
    for entry in entries.flatten().take(64) {
        let path = entry.path();
        let read = |key: &str| std::fs::read_to_string(path.join(key)).ok().map(|v| v.trim().to_owned());
        if read("scope").as_deref() == Some("Device") { continue; }
        match read("type").as_deref() {
            Some("Battery") if read("present").as_deref() != Some("0") => {
                battery_present = true;
                discharging |= read("status").as_deref() == Some("Discharging");
            }
            Some("Mains" | "USB" | "USB_C" | "USB_PD" | "Wireless") => {
                if let Some(v) = read("online") { ac_known = true; ac_online |= v == "1"; }
            }
            _ => {}
        }
    }
    battery_present && !ac_online && (discharging || ac_known)
}

#[cfg(test)]
#[test]
fn battery_detection_requires_system_battery_and_no_online_adapter() {
    let root = std::env::temp_dir().join(format!("typhon-wallpaper-power-{}-{}",std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir_all(root.join("BAT0")).unwrap();
    std::fs::create_dir_all(root.join("AC")).unwrap();
    let write = |file: &str, value: &str| std::fs::write(root.join(file),value).unwrap();
    write("BAT0/type","Battery");
    write("BAT0/status","Discharging");
    write("AC/type","Mains");
    write("AC/online","0");
    assert!(on_battery(&root));
    write("AC/online","1");
    assert!(!on_battery(&root));
    write("AC/online","0");
    write("BAT0/scope","Device");
    assert!(!on_battery(&root));
    std::fs::remove_dir_all(root).unwrap();
}
