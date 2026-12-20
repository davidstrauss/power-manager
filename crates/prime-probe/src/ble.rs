//! BlueZ helpers (via bluer).

use bluer::gatt::CharacteristicFlags;
use bluer::{
    Adapter, AdapterEvent, Address, DiscoveryFilter, DiscoveryTransport, Session, Uuid, UuidExt,
};
use futures::StreamExt;
use std::error::Error;
use std::time::Duration;

pub type BoxError = Box<dyn Error + Send + Sync>;

pub const ADV_FF09: u16 = 0xFF09;
pub const ADV_2215: u16 = 0x2215;

pub fn uuid_8c85(n: u8) -> Uuid {
    Uuid::parse_str(&format!("8c85000{n}-0302-41c5-b46e-cf057c562025")).expect("static uuid")
}

pub fn uuid_2215(n: u8) -> Uuid {
    Uuid::parse_str(&format!("2215000{n}-4002-81c5-b46e-cf057c562025")).expect("static uuid")
}

/// Human name for UUIDs this tool cares about.
pub fn uuid_label(u: &Uuid) -> String {
    match u.as_u16() {
        Some(ADV_FF09) => format!("{u} (0xFF09, Anker 8c85 family)"),
        Some(ADV_2215) => format!("{u} (0x2215, A1340)"),
        Some(s) => format!("{u} (0x{s:04X})"),
        None if *u == uuid_8c85(1) => format!("{u} (Anker ZX service)"),
        None if *u == uuid_8c85(2) || *u == uuid_2215(2) => format!("{u} (ZX write)"),
        None if *u == uuid_8c85(3) || *u == uuid_2215(3) => format!("{u} (ZX notify)"),
        None if *u == uuid_2215(1) => format!("{u} (A1340 ZX service)"),
        None => u.to_string(),
    }
}

pub fn flags_string(f: &CharacteristicFlags) -> String {
    let all = [
        (f.broadcast, "broadcast"),
        (f.read, "read"),
        (f.write_without_response, "write-without-response"),
        (f.write, "write"),
        (f.notify, "notify"),
        (f.indicate, "indicate"),
        (f.authenticated_signed_writes, "authenticated-signed-writes"),
        (f.extended_properties, "extended-properties"),
        (f.reliable_write, "reliable-write"),
        (f.writable_auxiliaries, "writable-auxiliaries"),
        (f.encrypt_read, "encrypt-read"),
        (f.encrypt_write, "encrypt-write"),
        (f.encrypt_authenticated_read, "encrypt-authenticated-read"),
        (f.encrypt_authenticated_write, "encrypt-authenticated-write"),
        (f.secure_read, "secure-read"),
        (f.secure_write, "secure-write"),
        (f.authorize, "authorize"),
    ];
    let v: Vec<&str> = all.iter().filter(|(b, _)| *b).map(|(_, n)| *n).collect();
    if v.is_empty() {
        "-".into()
    } else {
        v.join(",")
    }
}

/// Print a hint for common container / BlueZ problems.
pub fn hint(e: &dyn std::fmt::Display) {
    let s = e.to_string();
    let lower = s.to_lowercase();
    if lower.contains("auth") || lower.contains("rejected") || lower.contains("access denied") {
        eprintln!(
            "hint: the system D-Bus refused us. In rootless Podman run with --userns=keep-id \
             (D-Bus checks that the uid we claim matches the socket peer) and \
             --security-opt label=disable, and mount /run/dbus/system_bus_socket."
        );
    }
    if lower.contains("no such file")
        || lower.contains("system_bus_socket")
        || lower.contains("connect") && lower.contains("dbus")
    {
        eprintln!("hint: is /run/dbus/system_bus_socket mounted into the container?");
    }
    if lower.contains("serviceunknown") || lower.contains("org.bluez") {
        eprintln!("hint: is bluetoothd running on the host (systemctl status bluetooth)?");
    }
    if lower.contains("notready") || lower.contains("not powered") {
        eprintln!("hint: switch Bluetooth on in GNOME Settings (this tool does not power the adapter itself).");
    }
}

pub async fn adapter() -> Result<(Session, Adapter), BoxError> {
    let session = Session::new().await?;
    let adapter = session.default_adapter().await?;
    if !adapter.is_powered().await? {
        return Err(format!(
            "adapter {} is not powered (turn Bluetooth on; this tool does not change adapter state)",
            adapter.name()
        )
        .into());
    }
    Ok((session, adapter))
}

pub async fn le_filter(adapter: &Adapter) -> Result<(), BoxError> {
    adapter
        .set_discovery_filter(DiscoveryFilter {
            transport: DiscoveryTransport::Le,
            duplicate_data: true,
            ..Default::default()
        })
        .await?;
    Ok(())
}

/// Run LE discovery until `addr` is seen (or is already known), up to `limit`.
pub async fn discover_until_found(
    adapter: &Adapter,
    addr: Address,
    limit: Duration,
) -> Result<(), BoxError> {
    if adapter.device_addresses().await?.contains(&addr) {
        // Known to BlueZ already; a short discovery still refreshes it.
        if let Ok(d) = adapter.device(addr) {
            if d.rssi().await.ok().flatten().is_some() || d.is_connected().await.unwrap_or(false) {
                return Ok(());
            }
        }
    }
    le_filter(adapter).await?;
    let events = adapter.discover_devices().await?;
    futures::pin_mut!(events);
    let found = tokio::time::timeout(limit, async {
        while let Some(ev) = events.next().await {
            if let AdapterEvent::DeviceAdded(a) = ev {
                if a == addr {
                    return true;
                }
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    if found {
        Ok(())
    } else {
        Err(format!(
            "{addr} not seen within {} s: is the charger powered, in range, and NOT connected to the phone app?",
            limit.as_secs()
        )
        .into())
    }
}
