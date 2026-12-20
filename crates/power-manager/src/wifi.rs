//! Wi-Fi state from NetworkManager, read-only, over the D-Bus system bus
//! (Flatpak: `--system-talk-name=org.freedesktop.NetworkManager`). Only
//! properties are read: the Wi-Fi devices, the access point each is
//! connected to, and the access points NetworkManager's own scans found.
//! Nothing is changed and no scan is requested.
//!
//! Interfaces as NetworkManager documents them:
//! <https://networkmanager.dev/docs/api/latest/spec.html>.

use crate::airplane::WifiScan;
use dbus::blocking::stdintf::org_freedesktop_dbus::Properties;
use dbus::blocking::Connection;
use dbus::Path;
use std::time::Duration;

const NM: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const DEVICE: &str = "org.freedesktop.NetworkManager.Device";
const WIRELESS: &str = "org.freedesktop.NetworkManager.Device.Wireless";
const ACCESS_POINT: &str = "org.freedesktop.NetworkManager.AccessPoint";
/// `NM_DEVICE_TYPE_WIFI`.
const DEVICE_TYPE_WIFI: u32 = 2;
const TIMEOUT: Duration = Duration::from_secs(5);
/// How often the Wi-Fi is checked.
pub const INTERVAL: Duration = Duration::from_secs(20);

fn ssid(c: &Connection, ap: &Path<'_>) -> Option<String> {
    let bytes: Vec<u8> = c
        .with_proxy(NM, ap, TIMEOUT)
        .get(ACCESS_POINT, "Ssid")
        .ok()?;
    (!bytes.is_empty()).then(|| String::from_utf8_lossy(&bytes).into_owned())
}

/// One reading: the connected network and the networks in range.
pub fn read(c: &Connection) -> Result<WifiScan, dbus::Error> {
    let devices: Vec<Path<'static>> = c.with_proxy(NM, NM_PATH, TIMEOUT).get(NM, "Devices")?;
    let mut scan = WifiScan::default();
    for d in devices {
        let p = c.with_proxy(NM, &d, TIMEOUT);
        if p.get::<u32>(DEVICE, "DeviceType").ok() != Some(DEVICE_TYPE_WIFI) {
            continue;
        }
        if let Ok(active) = p.get::<Path<'static>>(WIRELESS, "ActiveAccessPoint") {
            if &*active != "/" && scan.connected.is_none() {
                scan.connected = ssid(c, &active);
            }
        }
        let aps: Vec<Path<'static>> = p.get(WIRELESS, "AccessPoints").unwrap_or_default();
        for ap in aps {
            if let Some(s) = ssid(c, &ap) {
                if !scan.visible.contains(&s) {
                    scan.visible.push(s);
                }
            }
        }
    }
    Ok(scan)
}

/// Check the Wi-Fi every [`INTERVAL`] on a thread of its own and hand each
/// reading to `report`, until it returns false. Without NetworkManager (or
/// without permission to talk to it) travel mode simply stays manual.
pub fn spawn(report: impl Fn(WifiScan) -> bool + Send + 'static) {
    let _ = std::thread::Builder::new()
        .name("wifi".into())
        .spawn(move || {
            let mut conn: Option<Connection> = None;
            let mut warned = false;
            loop {
                if conn.is_none() {
                    conn = Connection::new_system().ok();
                }
                let r = match &conn {
                    Some(c) => read(c).map_err(|e| e.to_string()),
                    None => Err("no system bus".into()),
                };
                match r {
                    Ok(scan) => {
                        warned = false;
                        if !report(scan) {
                            return;
                        }
                    }
                    Err(e) => {
                        if !warned {
                            eprintln!("power-manager: cannot read Wi-Fi from NetworkManager: {e}");
                            warned = true;
                        }
                        conn = None;
                    }
                }
                std::thread::sleep(INTERVAL);
            }
        });
}
