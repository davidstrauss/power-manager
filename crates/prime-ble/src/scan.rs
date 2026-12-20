//! Finding chargers nearby.

use crate::link::{le_filter, powered_adapter};
use crate::session::Error;
use bluer::{AdapterEvent, Address, DiscoveryFilter, DiscoveryTransport, Uuid, UuidExt};
use futures::StreamExt;
use prime_proto::models::{identify_advert, Advert, ADV_2215, ADV_FF09};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::time::Duration;

/// The 16-bit service UUID the 8c85 family advertises (§3).
pub fn uuid_ff09() -> Uuid {
    Uuid::from_u16(ADV_FF09)
}

/// The 16-bit service UUID the A1340 power bank advertises (§3).
pub fn uuid_2215() -> Uuid {
    Uuid::from_u16(ADV_2215)
}

/// A device seen advertising service 0xFF09 or 0x2215.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub address: Address,
    /// The advertised name; on the A2687 this is the serial number (§12).
    pub name: Option<String>,
    pub rssi: Option<i16>,
    /// The 16-bit service UUIDs it advertises.
    pub services: Vec<u16>,
}

impl Found {
    /// Which model this is, as far as the advert tells
    /// ([`prime_proto::models::identify_advert`]).
    pub fn advert(&self) -> Advert {
        identify_advert(&self.services, self.name.as_deref()).unwrap_or(Advert::UnknownAnker)
    }
}

/// Scan for up to `duration` and return the members of `wanted` that were
/// seen advertising (or are already connected). Stops early once all are seen.
pub async fn nearby(wanted: &[Address], duration: Duration) -> Result<BTreeSet<Address>, Error> {
    let mut seen = BTreeSet::new();
    if wanted.is_empty() {
        return Ok(seen);
    }
    let (_session, adapter) = powered_adapter().await?;
    le_filter(&adapter).await?;
    let events = adapter.discover_devices().await.map_err(Error::bluetooth)?;
    futures::pin_mut!(events);
    let _ = tokio::time::timeout(duration, async {
        while let Some(ev) = events.next().await {
            if let AdapterEvent::DeviceAdded(a) = ev {
                if wanted.contains(&a) {
                    seen.insert(a);
                    if seen.len() == wanted.len() {
                        break;
                    }
                }
            }
        }
    })
    .await;
    // BlueZ reports devices it already knew as "added" when discovery starts,
    // even if they are long gone; only keep those with a fresh RSSI.
    let mut confirmed = BTreeSet::new();
    for a in seen {
        if let Ok(d) = adapter.device(a) {
            let rssi = d.rssi().await.ok().flatten();
            if rssi.is_some() || d.is_connected().await.unwrap_or(false) {
                confirmed.insert(a);
            }
        }
    }
    Ok(confirmed)
}

/// Scan for `duration` and list every device advertising service 0xFF09 or
/// 0x2215. [`Found::advert`] tells which model each one is; most are not
/// A2687s.
pub async fn chargers(duration: Duration) -> Result<Vec<Found>, Error> {
    let (_session, adapter) = powered_adapter().await?;
    adapter
        .set_discovery_filter(DiscoveryFilter {
            transport: DiscoveryTransport::Le,
            uuids: HashSet::from([uuid_ff09(), uuid_2215()]),
            duplicate_data: true,
            ..Default::default()
        })
        .await
        .map_err(Error::bluetooth)?;
    let events = adapter.discover_devices().await.map_err(Error::bluetooth)?;
    futures::pin_mut!(events);
    let mut found = BTreeMap::new();
    let _ = tokio::time::timeout(duration, async {
        while let Some(ev) = events.next().await {
            if let AdapterEvent::DeviceAdded(a) = ev {
                found.insert(a, ());
            }
        }
    })
    .await;
    let mut out = Vec::new();
    for a in found.into_keys() {
        let Ok(d) = adapter.device(a) else { continue };
        let uuids = d.uuids().await.ok().flatten().unwrap_or_default();
        let rssi = d.rssi().await.ok().flatten();
        let services: Vec<u16> = uuids.iter().filter_map(|u| u.as_u16()).collect();
        if rssi.is_none() || !services.iter().any(|s| [ADV_FF09, ADV_2215].contains(s)) {
            continue;
        }
        out.push(Found {
            address: a,
            name: d.name().await.ok().flatten(),
            rssi,
            services,
        });
    }
    Ok(out)
}
