//! `scan`: list FF09/2215 advertisers with raw advertising data.

use crate::ble::{self, uuid_label, BoxError, ADV_2215, ADV_FF09};
use crate::decode::spaced_hex;
use crate::ScanArgs;
use bluer::{Adapter, AdapterEvent, Address, UuidExt};
use futures::StreamExt;
use prime_proto::models::{identify_advert, MODELS};
use std::collections::BTreeSet;
use std::time::Duration;

async fn is_candidate(adapter: &Adapter, addr: Address) -> bool {
    let Ok(d) = adapter.device(addr) else {
        return false;
    };
    let wanted = |u: &bluer::Uuid| matches!(u.as_u16(), Some(ADV_FF09) | Some(ADV_2215));
    if let Ok(Some(uuids)) = d.uuids().await {
        if uuids.iter().any(wanted) {
            return true;
        }
    }
    if let Ok(Some(sd)) = d.service_data().await {
        if sd.keys().any(wanted) {
            return true;
        }
    }
    // Name fallback: a known serial prefix (A2687: "AQLD…", "ASHD…").
    if let Ok(Some(name)) = d.name().await {
        if MODELS.iter().any(|m| m.matches_name(&name)) || name.to_lowercase().contains("anker") {
            return true;
        }
    }
    false
}

async fn print_device(adapter: &Adapter, addr: Address) -> Result<(), BoxError> {
    let d = adapter.device(addr)?;
    println!(
        "== {addr} ({})",
        d.address_type()
            .await
            .map(|t| t.to_string())
            .unwrap_or_default()
    );
    println!("   name:   {:?}", d.name().await?.unwrap_or_default());
    println!("   alias:  {:?}", d.alias().await.unwrap_or_default());
    match d.rssi().await? {
        Some(r) => println!("   rssi:   {r} dBm"),
        None => println!("   rssi:   (not seen in this scan)"),
    }
    if let Ok(Some(tx)) = d.tx_power().await {
        println!("   tx power: {tx} dBm");
    }
    println!(
        "   paired: {}  connected: {}",
        d.is_paired().await?,
        d.is_connected().await?
    );
    let uuids = d.uuids().await?.unwrap_or_default();
    if uuids.is_empty() {
        println!("   service uuids: (none)");
    }
    for x in &uuids {
        println!("   service uuid: {}", uuid_label(x));
    }
    let services: Vec<u16> = uuids.iter().filter_map(|u| u.as_u16()).collect();
    let name = d.name().await?;
    println!(
        "   model:  {}",
        identify_advert(&services, name.as_deref()).map_or_else(
            || "(no Anker service advertised)".to_string(),
            |a| match a.model() {
                Some(m) => format!("{} {} ({})", m.code, m.name, m.support),
                None => "not recognised from the advert (please report it)".to_string(),
            }
        )
    );
    match d.manufacturer_data().await? {
        Some(m) if !m.is_empty() => {
            for (company, data) in m {
                println!(
                    "   manufacturer data: company 0x{company:04X}, {} bytes: {}",
                    data.len(),
                    spaced_hex(&data)
                );
            }
        }
        _ => println!("   manufacturer data: (none)"),
    }
    match d.service_data().await? {
        Some(m) if !m.is_empty() => {
            for (u, data) in m {
                println!(
                    "   service data: {} , {} bytes: {}",
                    uuid_label(&u),
                    data.len(),
                    spaced_hex(&data)
                );
            }
        }
        _ => println!("   service data: (none)"),
    }
    if let Ok(Some(ad)) = d.advertising_data().await {
        for (t, data) in ad {
            println!("   advertising data type 0x{t:02X}: {}", spaced_hex(&data));
        }
    }
    Ok(())
}

pub async fn run(args: ScanArgs) -> Result<(), BoxError> {
    let (_session, adapter) = ble::adapter().await?;
    println!(
        "Scanning on {} ({}) for {} s{} ...",
        adapter.name(),
        adapter.address().await?,
        args.duration,
        if args.all {
            ", all devices"
        } else {
            " for 0xFF09 / 0x2215 advertisers"
        }
    );
    ble::le_filter(&adapter).await?;
    let mut events = Box::pin(adapter.discover_devices_with_changes().await?);
    let mut seen: BTreeSet<Address> = BTreeSet::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(args.duration);
    loop {
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => break,
            ev = events.next() => match ev {
                Some(AdapterEvent::DeviceAdded(addr)) => {
                    if !seen.contains(&addr) && (args.all || is_candidate(&adapter, addr).await) {
                        let name = adapter.device(addr)?.name().await.ok().flatten().unwrap_or_default();
                        println!("  found {addr} {name:?}");
                        seen.insert(addr);
                    }
                }
                Some(_) => {}
                None => break,
            }
        }
    }
    drop(events); // stops discovery
    println!();
    if seen.is_empty() {
        println!("No matching devices. Is the charger powered and the Anker phone app closed?");
        println!("(Try `scan --all` to see everything; `--duration 30` for a longer scan.)");
        return Ok(());
    }
    for addr in &seen {
        if let Err(e) = print_device(&adapter, *addr).await {
            println!("   (error reading properties: {e})");
        }
    }
    println!();
    println!("Next: prime-probe probe <MAC>   (paste this whole output back; the raw advert bytes are useful)");
    Ok(())
}
