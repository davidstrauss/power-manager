//! The GATT link: find the charger, connect, subscribe to notifications and
//! turn them into frames.

use crate::session::Error;
use bluer::gatt::remote::{Characteristic, CharacteristicWriteRequest};
use bluer::gatt::WriteOp;
use bluer::{Adapter, AdapterEvent, Address, Device, DiscoveryFilter, DiscoveryTransport, Uuid};
use futures::StreamExt;
use prime_proto::frag::{FragmentLayout, Reassembler};
use prime_proto::{Frame, FrameAssembler};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

/// ZX service and characteristics, 8c85 family (A2345, A91B2, A2687, A25X7).
pub fn uuid_8c85(n: u8) -> Uuid {
    Uuid::parse_str(&format!("8c85000{n}-0302-41c5-b46e-cf057c562025")).expect("static uuid")
}

/// Parse `AA:BB:CC:DD:EE:FF`, `aa-bb-...` or the cloud's bare `AABBCCDDEEFF`.
pub fn parse_address(s: &str) -> Option<Address> {
    let hex: String = s
        .chars()
        .filter(|c| !matches!(c, ':' | '-' | ' '))
        .collect();
    if hex.len() != 12 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let mut b = [0u8; 6];
    for (i, byte) in b.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(Address::new(b))
}

/// Receives one line per frame written or received (for diagnostics).
pub type Trace = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Clone)]
pub struct ConnectOptions {
    /// How long to scan for the charger before giving up.
    pub discover_timeout: Duration,
    /// Per-attempt connection timeout.
    pub connect_timeout: Duration,
    /// How long to wait for each handshake reply.
    pub reply_timeout: Duration,
    /// Return a session even if the charger refuses the account ID at
    /// `00 27`; [`crate::Session::identity_status`] then says so. Only the
    /// bind flow wants this.
    pub tolerate_identity_refusal: bool,
    pub trace: Option<Trace>,
}

impl std::fmt::Debug for ConnectOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectOptions")
            .field("discover_timeout", &self.discover_timeout)
            .field("connect_timeout", &self.connect_timeout)
            .field("reply_timeout", &self.reply_timeout)
            .field("tolerate_identity_refusal", &self.tolerate_identity_refusal)
            .field("trace", &self.trace.is_some())
            .finish()
    }
}

impl Default for ConnectOptions {
    fn default() -> Self {
        ConnectOptions {
            discover_timeout: Duration::from_secs(20),
            connect_timeout: Duration::from_secs(20),
            reply_timeout: Duration::from_secs(6),
            tolerate_identity_refusal: false,
            trace: None,
        }
    }
}

pub(crate) fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub(crate) enum LinkEvent {
    Frame(Frame),
    Ended,
}

pub(crate) struct Link {
    _session: bluer::Session,
    device: Device,
    write: Characteristic,
    write_op: WriteOp,
    mtu: usize,
    /// The name the device advertised, as BlueZ last saw it.
    advert_name: Option<String>,
    pub(crate) rx: mpsc::UnboundedReceiver<LinkEvent>,
}

pub(crate) async fn powered_adapter() -> Result<(bluer::Session, Adapter), Error> {
    let session = bluer::Session::new().await.map_err(Error::bluetooth)?;
    let adapter = session.default_adapter().await.map_err(Error::bluetooth)?;
    if !adapter.is_powered().await.map_err(Error::bluetooth)? {
        return Err(Error::AdapterOff);
    }
    Ok((session, adapter))
}

pub(crate) async fn le_filter(adapter: &Adapter) -> Result<(), Error> {
    adapter
        .set_discovery_filter(DiscoveryFilter {
            transport: DiscoveryTransport::Le,
            duplicate_data: true,
            ..Default::default()
        })
        .await
        .map_err(Error::bluetooth)
}

async fn discover(adapter: &Adapter, addr: Address, limit: Duration) -> Result<(), Error> {
    if let Ok(d) = adapter.device(addr) {
        if d.is_connected().await.unwrap_or(false) || d.rssi().await.ok().flatten().is_some() {
            return Ok(());
        }
    }
    le_filter(adapter).await?;
    let events = adapter.discover_devices().await.map_err(Error::bluetooth)?;
    futures::pin_mut!(events);
    let found = tokio::time::timeout(limit, async {
        while let Some(ev) = events.next().await {
            match ev {
                AdapterEvent::DeviceAdded(a) if a == addr => return true,
                _ => {}
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    if found {
        Ok(())
    } else {
        Err(Error::NotFound(addr))
    }
}

impl Link {
    pub(crate) async fn open(addr: Address, opts: &ConnectOptions) -> Result<Link, Error> {
        let (session, adapter) = powered_adapter().await?;
        discover(&adapter, addr, opts.discover_timeout).await?;
        let device = adapter.device(addr).map_err(Error::bluetooth)?;
        let advert_name = device.name().await.ok().flatten();
        let mut last_err = String::new();
        for _ in 0..3 {
            if device.is_connected().await.unwrap_or(false) {
                break;
            }
            match tokio::time::timeout(opts.connect_timeout, device.connect()).await {
                Ok(Ok(())) => break,
                Ok(Err(e)) => last_err = e.to_string(),
                Err(_) => last_err = "timed out".into(),
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        if !device.is_connected().await.unwrap_or(false) {
            return Err(Error::ConnectFailed(last_err));
        }
        let (write, write_op, notify) = match find_chars(&device).await {
            Ok(x) => x,
            Err(e) => {
                let _ = device.disconnect().await;
                return Err(e);
            }
        };
        let mtu = write.mtu().await.unwrap_or(23);
        let stream = notify.notify().await.map_err(Error::bluetooth)?;
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            futures::pin_mut!(stream);
            let mut asm = FrameAssembler::new();
            let mut re = Reassembler::new(FragmentLayout::IndexTotal);
            while let Some(chunk) = stream.next().await {
                for raw in asm.feed(&chunk) {
                    let Ok((f, _checksum_ok)) = Frame::parse_ignoring_checksum(&raw) else {
                        continue;
                    };
                    if let Ok(Some(full)) = re.feed(f) {
                        if tx.send(LinkEvent::Frame(full)).is_err() {
                            return;
                        }
                    }
                }
            }
            let _ = tx.send(LinkEvent::Ended);
        });
        Ok(Link {
            _session: session,
            device,
            write,
            write_op,
            mtu,
            advert_name,
            rx,
        })
    }

    pub(crate) async fn write(&self, raw: &[u8]) -> Result<(), Error> {
        let mut op = self.write_op;
        if op == WriteOp::Command && raw.len() > self.mtu.saturating_sub(3) {
            op = WriteOp::Request;
        }
        let req = CharacteristicWriteRequest {
            op_type: op,
            ..Default::default()
        };
        self.write
            .write_ext(raw, &req)
            .await
            .map_err(|e| Error::Bluetooth(format!("GATT write failed: {e}")))
    }

    /// The name the device advertised, if BlueZ saw one.
    pub(crate) fn advert_name(&self) -> Option<&str> {
        self.advert_name.as_deref()
    }

    /// The negotiated ATT MTU (23 if BlueZ did not report one).
    pub(crate) fn mtu(&self) -> usize {
        self.mtu
    }

    pub(crate) async fn close(&self) {
        let _ = self.device.disconnect().await;
    }
}

async fn find_chars(device: &Device) -> Result<(Characteristic, WriteOp, Characteristic), Error> {
    let services = tokio::time::timeout(Duration::from_secs(20), device.services())
        .await
        .map_err(|_| Error::Bluetooth("GATT service discovery timed out".into()))?
        .map_err(Error::bluetooth)?;
    let mut write = None;
    let mut notify = None;
    for s in services {
        if s.uuid().await.map_err(Error::bluetooth)? != uuid_8c85(1) {
            continue;
        }
        for c in s.characteristics().await.map_err(Error::bluetooth)? {
            let u = c.uuid().await.map_err(Error::bluetooth)?;
            if u == uuid_8c85(2) {
                let flags = c.flags().await.map_err(Error::bluetooth)?;
                // Writes without response, as public A2687 work and our probe use.
                let op = if flags.write_without_response {
                    WriteOp::Command
                } else {
                    WriteOp::Request
                };
                write = Some((c, op));
            } else if u == uuid_8c85(3) {
                notify = Some(c);
            }
        }
    }
    let (w, op) = write.ok_or_else(|| {
        Error::Protocol("this device has no Anker 8c85 write characteristic".into())
    })?;
    let n = notify.ok_or_else(|| {
        Error::Protocol("this device has no Anker 8c85 notify characteristic".into())
    })?;
    Ok((w, op, n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        let want = Address::new([0x7C, 0xE9, 0x13, 0x77, 0xC3, 0x64]);
        assert_eq!(parse_address("7C:E9:13:77:C3:64"), Some(want));
        assert_eq!(parse_address("7ce91377c364"), Some(want));
        assert_eq!(parse_address("7c-e9-13-77-c3-64"), Some(want));
        assert_eq!(parse_address("7C:E9:13:77:C3"), None);
        assert_eq!(parse_address("zz:E9:13:77:C3:64"), None);
    }
}
