//! Reading status around a transfer: the facts the firmware checks need,
//! and the picture on screen (`E1`) after an upload.

use crate::firmware::ChargerFacts;
use prime_ble::{Incoming, Session};
use prime_proto::a2687::Status;
use prime_proto::frame::FUNCTION_TELEMETRY;
use prime_proto::opcodes::GET_ALL_INFO;
use prime_proto::requests::{self, StatusBody};
use prime_proto::screensaver::Current;
use prime_proto::tlv::Tlv;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::Instant;

/// How long a status reply is waited for.
pub const REPLY_TIMEOUT: Duration = Duration::from_secs(6);

/// Seconds since 1970, for request bodies.
pub fn now() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as u32)
        .unwrap_or(0)
}

/// One decoded status and the TLVs it came from.
pub struct Snapshot {
    pub status: Status,
    pub tlvs: Vec<Tlv>,
}

/// A frame worth a snapshot: one that carries status fields.
fn snapshot_of(i: Incoming) -> Option<Snapshot> {
    let status = i.a2687_status()?;
    Some(Snapshot {
        status,
        tlvs: i.tlvs,
    })
}

/// Read one snapshot with `02 00`; fall back to the next push with status
/// fields if the reply does not come. Frames queued earlier are dropped
/// first so that a stale push is never taken for the answer. `None`: no
/// status arrived.
pub async fn read_snapshot(s: &mut Session) -> Result<Option<Snapshot>, prime_ble::Error> {
    while s.recv(Duration::ZERO).await?.is_some() {}
    let body = requests::get_all_info(StatusBody::Public, now());
    if let Some(r) = s
        .request(FUNCTION_TELEMETRY, GET_ALL_INFO, &body, REPLY_TIMEOUT)
        .await?
    {
        if let Some(snap) = snapshot_of(r) {
            return Ok(Some(snap));
        }
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match s.recv(left).await? {
            Some(i) => {
                if let Some(snap) = snapshot_of(i) {
                    return Ok(Some(snap));
                }
            }
            None => break,
        }
    }
    Ok(None)
}

/// The serial, firmware and module versions the firmware checks compare,
/// from the handshake and one status read.
pub fn facts_of(s: &Session, st: &Status) -> ChargerFacts {
    let i = s.info();
    ChargerFacts {
        serial: i.serial.clone(),
        firmware: st.firmware.map(|f| f.to_string()),
        module: i.module_version.clone(),
    }
}

/// Read status about once a second until `E1` shows `id` or `within` ends;
/// returns the last `E1` seen. `on_error` hears each failed read.
pub async fn watch_picture(
    s: &mut Session,
    id: u16,
    within: Duration,
    mut on_error: impl FnMut(&str),
) -> Result<Option<Current>, prime_ble::Error> {
    let deadline = Instant::now() + within;
    let mut last = None;
    loop {
        match read_snapshot(s).await {
            Ok(Some(snap)) => {
                let c = Current::from_tlvs(&snap.tlvs);
                if c.as_ref().is_some_and(|c| c.id == id) {
                    return Ok(c);
                }
                last = c;
            }
            Ok(None) => on_error("no status reply or push arrived"),
            Err(e) => on_error(&e.to_string()),
        }
        if Instant::now() >= deadline {
            return Ok(last);
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}
