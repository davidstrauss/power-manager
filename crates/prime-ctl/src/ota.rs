//! `prime-ctl ota`: firmware update for the A2687 over BLE (protocol doc
//! §7.4). **Untested on hardware.**
//!
//! Locks, in order:
//!
//! 1. The firmware directory comes from `anker-fw download`; every image is
//!    hashed again (size and MD5 against the cloud's metadata) before
//!    anything else happens.
//! 2. The manifest's serial must be the connected charger's, the image must
//!    name the A2687, and its version must be newer than the charger's
//!    (unless `--allow-same-or-older`).
//! 3. The default is a dry run, on a read-only allowlist ([`safety::OTA_DRY_RUN`]):
//!    handshake and one status read, then the plan. No OTA frame can leave.
//! 4. Flashing needs `--flash` **and** the charger's serial number typed at a
//!    prompt on a terminal. Only then is a second session opened with
//!    [`safety::OTA_FLASH`], the one list that admits the OTA requests, and
//!    the serial and version are checked again on it.

use crate::safety::Kind;
use crate::{connect, now, options, print_status, read_status, resolve_id, Fail, Target};
use prime_ble::Session;
use prime_proto::a2687;
use prime_proto::ota::{
    self, Event, ImageKind, ImagePlan, OtaConfig, OtaError, Outcome, Transfer, VerifiedImage,
};
use prime_update::drive;
use prime_update::firmware::Policy;
use std::io::{BufRead, IsTerminal, Write as _};
use std::path::PathBuf;
use std::time::Duration;

/// What the reboot wait defaults to when the charger names none.
const DEFAULT_REBOOT: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------------------
// The firmware directory and the checks: shared with the app (prime-update)

pub use prime_update::firmware::{load, ChargerFacts, Checked, FirmwareDir, ModuleChoice};

/// The checks with prime-ctl's options: `--allow-same-or-older` and the
/// module choice, named in the messages.
pub fn check(
    fw: &FirmwareDir,
    facts: &ChargerFacts,
    allow_old: bool,
    module: ModuleChoice,
) -> Checked {
    prime_update::firmware::check(
        fw,
        facts,
        Policy {
            allow_old,
            module,
            cli_hints: true,
        },
    )
}

// ---------------------------------------------------------------------------
// Output

fn human(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 60 {
        format!("{} min {:02} s", s / 60, s % 60)
    } else {
        format!("{s} s")
    }
}

fn print_dir(fw: &FirmwareDir) {
    println!(
        "firmware directory {} (for {}{}):",
        fw.dir.display(),
        fw.device_sn,
        fw.downloaded_at
            .as_deref()
            .map(|t| format!(", downloaded {t}"))
            .unwrap_or_default()
    );
    for c in &fw.images {
        println!(
            "  OK    {}  {}  {}  {} bytes  MD5 {} (verified again)  CRC-32/XZ {:08X}",
            c.component,
            c.version.as_deref().unwrap_or("?"),
            c.file.display(),
            c.image.len(),
            c.image.md5_hex(),
            c.image.crc32()
        );
    }
    for (n, why) in &fw.skipped {
        println!("  skip  {n}: {why}");
    }
}

fn print_plan(plans: &[ImagePlan], cfg: &OtaConfig) {
    println!("plan, in transfer order (protocol doc §7.4, all Unverified):");
    println!("  0. 00 89 condition check; stop unless the charger answers A2 = 1");
    let mut total = Duration::ZERO;
    for (i, p) in plans.iter().enumerate() {
        total += p.min_time;
        match p.kind {
            ImageKind::Mcu => println!(
                "  {}. {}: 00 63 start (size {}, chunk {}, {} packets), then {} x 00 64 data, \
                 one every {} ms, acks expected per {} packets; at least {}",
                i + 1,
                p.kind,
                p.size,
                p.chunk,
                p.packets,
                p.packets,
                p.interval.as_millis(),
                cfg.mcu_window,
                human(p.min_time)
            ),
            ImageKind::Module { .. } => println!(
                "  {}. {}: 00 2E start (size {}, CRC-32/XZ {:08X}); the charger picks the chunk \
                 size; at {} bytes that is {} x 00 2F data, {} ms apart in windows of {}; at least {}",
                i + 1,
                p.kind,
                p.size,
                p.crc32,
                p.chunk,
                p.packets,
                p.interval.as_millis(),
                cfg.module_window,
                human(p.min_time)
            ),
        }
    }
    println!(
        "  then wait for the 04 06 result push, wait for the reboot, reconnect and read the version"
    );
    println!(
        "  estimated time: {} of pacing alone, plus acknowledgements and about a minute for the reboot",
        human(total)
    );
}

fn print_checks(c: &Checked) {
    println!("checks:");
    for s in &c.ok {
        println!("  OK       {s}");
    }
    for s in &c.notes {
        println!("  NOTE     {s}");
    }
    for s in &c.problems {
        println!("  REFUSED  {s}");
    }
}

async fn facts(s: &mut Session) -> Result<(ChargerFacts, a2687::Status), Fail> {
    let st = read_status(s).await?;
    let i = s.info();
    Ok((
        ChargerFacts {
            serial: i.serial.clone(),
            firmware: st.firmware.map(|f| f.to_string()),
            module: i.module_version.clone(),
        },
        st,
    ))
}

// ---------------------------------------------------------------------------
// The flow

#[derive(Debug)]
pub struct OtaArgs {
    pub target: Target,
    pub firmware: PathBuf,
    pub flash: bool,
    pub allow_old: bool,
    pub module: ModuleChoice,
}

/// Proof that the user typed the serial number. Only [`confirm`] makes one.
pub struct Confirmed {
    serial: String,
}

const WARNING: &str = "\
WARNING: you are about to replace this charger's firmware.

  * This has never been tested on a real charger. The transfer follows the
    protocol doc's §7.4, which is unverified. If the charger accepts a bad or
    incomplete image it may stop working for good (a bricked charger), and
    Anker's warranty may not cover that.
  * Unplug every device from the charger, but keep the charger itself plugged
    into the wall the whole time.
  * Do not close this program, suspend the computer, or move out of
    Bluetooth range until it says it is done. Keep the Anker app closed.
  * Ctrl-C stops sending at once. No abort command is known, so the charger
    is simply left waiting; it should keep its current firmware, but that is
    unverified too.";

fn confirm(serial: &str) -> Result<Confirmed, Fail> {
    if !std::io::stdin().is_terminal() {
        return Err(Fail(
            "--flash needs an interactive terminal for the confirmation (podman run -it); \
             nothing was sent"
                .into(),
            2,
        ));
    }
    println!();
    println!("{WARNING}");
    println!();
    print!("To flash charger {serial}, type its serial number and press Enter (anything else cancels): ");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| Fail(format!("cannot read the confirmation: {e}"), 2))?;
    if line.trim() == serial {
        Ok(Confirmed {
            serial: serial.to_string(),
        })
    } else {
        Err(Fail(
            "cancelled: the serial number did not match; nothing was sent".into(),
            1,
        ))
    }
}

pub async fn cmd_ota(a: OtaArgs) -> Result<(), Fail> {
    println!(
        "prime-ctl ota ({}); untested on hardware",
        if a.flash { "FLASH" } else { "dry run" }
    );
    // 1. The files, before any Bluetooth.
    let fw = load(&a.firmware).map_err(|e| Fail(e, 2))?;
    print_dir(&fw);

    // 2. Read-only session: serial, versions, MTU.
    let (id, what) = resolve_id(&a.target)?;
    let mut s = connect(
        &a.target,
        &id,
        what,
        Kind::OtaDryRun,
        &options(a.target.verbose),
    )
    .await?;
    let r = facts(&mut s).await;
    let att_mtu = s.att_mtu();
    s.close().await;
    let (facts, st) = r?;
    println!("charger status:");
    print_status(&st);
    println!(
        "  module          {}\n  ATT MTU         {att_mtu}",
        facts.module.as_deref().unwrap_or("-")
    );

    let checked = check(&fw, &facts, a.allow_old, a.module);
    let cfg = OtaConfig::a2687(att_mtu);
    let images: Vec<VerifiedImage> = checked.images.iter().map(|c| c.image.clone()).collect();
    let mut problems = checked.problems.clone();
    match ota::plan(&images, &cfg) {
        Ok(plans) if !images.is_empty() => print_plan(&plans, &cfg),
        Ok(_) => {}
        Err(e) => problems.push(e.to_string()),
    }
    print_checks(&Checked {
        problems: problems.clone(),
        ..checked
    });

    if !a.flash {
        println!(
            "  SKIPPED  00 89 condition check: the protocol doc does not establish that it is a \
             read-only query, so the dry run does not send it"
        );
        println!();
        println!("DRY RUN: only the handshake and one status read were sent.");
        if problems.is_empty() {
            println!(
                "RESULT: the plan passes every check. To flash, run the same command with --flash."
            );
            return Ok(());
        }
        return Err(Fail(
            format!(
                "RESULT: {} check(s) refused; --flash would refuse too.",
                problems.len()
            ),
            1,
        ));
    }
    if !problems.is_empty() {
        return Err(Fail(
            format!(
                "RESULT: {} check(s) refused; nothing was flashed.",
                problems.len()
            ),
            1,
        ));
    }
    let serial = facts.serial.clone().unwrap_or_default();
    let ok = confirm(&serial)?;
    flash(&a, &id, what, ok, &facts, images, cfg).await
}

async fn flash(
    a: &OtaArgs,
    id: &str,
    what: &str,
    ok: Confirmed,
    before: &ChargerFacts,
    images: Vec<VerifiedImage>,
    cfg: OtaConfig,
) -> Result<(), Fail> {
    println!("connecting again for the transfer ...");
    let mut s = connect(
        &a.target,
        id,
        what,
        Kind::OtaFlash,
        &options(a.target.verbose),
    )
    .await?;
    let result = async {
        // The same charger, the same firmware as when the user confirmed.
        let (now_facts, _) = facts(&mut s).await?;
        if now_facts.serial.as_deref() != Some(ok.serial.as_str())
            || now_facts.firmware != before.firmware
        {
            return Err(Fail(
                format!(
                    "the charger changed since the checks (serial {:?}, firmware {:?}); nothing was flashed",
                    now_facts.serial, now_facts.firmware
                ),
                1,
            ));
        }
        let cfg = OtaConfig {
            att_mtu: s.att_mtu(),
            ..cfg
        };
        let mut t = Transfer::new(images, id, now(), cfg)
            .map_err(|e| Fail(format!("{e}; nothing was flashed"), 1))?;
        while s.recv(Duration::ZERO).await?.is_some() {}
        println!("starting the transfer; Ctrl-C stops it");
        let outcome = run_transfer(&mut s, &mut t).await?;
        Ok((outcome, t))
    }
    .await;
    s.close().await;
    let (outcome, t) = result?;
    report(a, id, what, outcome, &t, before).await
}

/// Percent steps at which progress is printed.
const PROGRESS_STEP: u32 = 5;

fn print_event(e: &Event, t: &Transfer, shown: &mut u32) {
    let kind = |i: usize| t.images()[i].kind().to_string();
    match e {
        Event::Conditions(c) => println!(
            "  00 89: status {}, state {}, condition {}, reboot time {}",
            c.status.map(|s| format!("0x{s:02X}")).unwrap_or("-".into()),
            c.state.map(|v| v.to_string()).unwrap_or("-".into()),
            c.condition.map(|v| v.to_string()).unwrap_or("-".into()),
            c.reboot_secs
                .map(|v| format!("{v} s"))
                .unwrap_or("-".into()),
        ),
        Event::StartAccepted {
            image,
            chunk,
            packets,
        } => {
            *shown = 0;
            println!(
                "  {}: start accepted, {packets} packets of {chunk} bytes",
                kind(*image)
            )
        }
        Event::Acked { image, next, total } => {
            let pct = u32::from(*next) * 100 / u32::from((*total).max(1));
            if pct >= *shown + PROGRESS_STEP || next == total {
                *shown = pct - pct % PROGRESS_STEP;
                println!("  {}: {next}/{total} packets ({pct} %)", kind(*image));
            }
        }
        Event::StaleAck { .. } => {}
        Event::Rewind {
            image,
            from,
            reason,
        } => println!(
            "  {}: sending again from packet {from} ({reason})",
            kind(*image)
        ),
        Event::ImageDone { image } => println!("  {}: every packet acknowledged", kind(*image)),
        Event::DevicePush(p) => println!(
            "  charger: progress {}, result {}",
            p.progress.map(|v| format!("{v} %")).unwrap_or("-".into()),
            p.result.map(|v| v.to_string()).unwrap_or("-".into())
        ),
    }
}

/// Ctrl-C, as the transfer's cancel signal.
pub(crate) async fn ctrl_c_stops() {
    let _ = tokio::signal::ctrl_c().await;
    println!("\nCtrl-C: stopping");
}

async fn run_transfer(s: &mut Session, t: &mut Transfer) -> Result<Outcome, Fail> {
    let mut shown = 0u32;
    drive::drive(s, t, ctrl_c_stops(), |e, t| print_event(e, t, &mut shown))
        .await
        .map_err(|b| {
            Fail(
                format!(
                    "{}\nthe {} at packet {} of {}. {}",
                    Fail::from(b.error).0,
                    if b.during_send {
                        "transfer broke off"
                    } else {
                        "link dropped"
                    },
                    b.acked,
                    b.total,
                    AFTER_STOP
                ),
                1,
            )
        })
}

const AFTER_STOP: &str = "No abort command is known for this charger, so nothing more was \
sent. It should time out and keep running its current firmware (unverified). Leave it plugged \
in for a few minutes; if it does not come back, unplug it for 10 seconds. Running \
`prime-ctl ota --flash` again starts the transfer from the beginning.";

async fn report(
    a: &OtaArgs,
    id: &str,
    what: &str,
    outcome: Outcome,
    t: &Transfer,
    before: &ChargerFacts,
) -> Result<(), Fail> {
    let p = t.progress();
    let (conditions, result) = match outcome {
        Outcome::Aborted => {
            return Err(Fail(
                format!(
                    "RESULT: stopped by Ctrl-C at packet {} of {}. {AFTER_STOP}",
                    p.acked, p.total
                ),
                1,
            ))
        }
        Outcome::Failed(e) => {
            let tail = if p.started {
                AFTER_STOP
            } else {
                "No image byte was sent; the charger is unchanged."
            };
            let hint = match e {
                OtaError::NotReady(_) => {
                    "\nPlease send this output: the meaning of the charger's answer is unknown."
                }
                _ => "",
            };
            return Err(Fail(format!("RESULT: {e}. {tail}{hint}"), 1));
        }
        Outcome::Transferred { conditions, result } => (conditions, result),
    };
    match result.as_ref().and_then(|r| r.result) {
        Some(code) => println!(
            "every packet was acknowledged; the charger's result code is {code} \
             (1 probably means success, as on the A1340; unverified)"
        ),
        None => println!("every packet was acknowledged; no result push arrived"),
    }
    let reboot = conditions
        .reboot_secs
        .map(|s| Duration::from_secs(u64::from(s).clamp(10, 300)))
        .unwrap_or(DEFAULT_REBOOT);
    println!(
        "waiting {} for the charger to install and reboot; keep it plugged in ...",
        human(reboot)
    );
    let mcu_version = t
        .images()
        .iter()
        .any(|i| matches!(i.kind(), ImageKind::Mcu));
    let verify = async {
        tokio::time::sleep(reboot).await;
        for attempt in 1..=6 {
            match connect(
                &a.target,
                id,
                what,
                Kind::OtaDryRun,
                &options(a.target.verbose),
            )
            .await
            {
                Ok(mut s) => {
                    let r = facts(&mut s).await;
                    s.close().await;
                    if let Ok((f, _)) = r {
                        return Some(f);
                    }
                }
                Err(Fail(e, _)) => println!("  reconnect {attempt}/6 failed: {e}"),
            }
            tokio::time::sleep(Duration::from_secs(15)).await;
        }
        None
    };
    let after = tokio::select! {
        f = verify => f,
        _ = tokio::signal::ctrl_c() => {
            println!("\nCtrl-C: stopped waiting. The transfer itself had finished.");
            None
        }
    };
    let Some(after) = after else {
        return Err(Fail(
            "RESULT: the transfer finished, but the charger could not be read afterwards. Leave \
             it plugged in, then run `prime-ctl status` to see its version."
                .into(),
            1,
        ));
    };
    println!(
        "after the update: firmware {}, module {}",
        after.firmware.as_deref().unwrap_or("?"),
        after.module.as_deref().unwrap_or("?")
    );
    let changed = if mcu_version {
        after.firmware != before.firmware
    } else {
        after.module != before.module
    };
    if changed {
        println!("RESULT: the charger reports a new version: the update took.");
        Ok(())
    } else {
        Err(Fail(
            "RESULT: the charger still reports its old version: the update did not take \
             (the charger kept its firmware)."
                .into(),
            1,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use prime_update::firmware::{compare_versions, parse_version};
    use serde_json::json;
    use std::cmp::Ordering;
    use std::path::Path;

    fn md5(b: &[u8]) -> String {
        ota::md5_hex(b)
    }

    /// A directory shaped like `anker-fw download` output.
    fn fwdir(images: &[(&str, &str, &str, &[u8])]) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        let mut list = Vec::new();
        for (component, source, version, bytes) in images {
            let name = format!("{component}__{version}.bin");
            std::fs::write(d.path().join(&name), bytes).unwrap();
            list.push(json!({
                "image": {
                    "component": component, "source": source, "version": version,
                    "url": format!("https://example.invalid/{name}"),
                    "size": bytes.len(), "md5": md5(bytes), "need_update": true,
                },
                "result": {
                    "path": format!("firmware/AQLDJW61G20701274/{name}"),
                    "bytes": bytes.len(), "md5": md5(bytes), "sha256": "x",
                    "md5_ok": true, "size_ok": true, "reused": false,
                }
            }));
        }
        let m = json!({"device_sn": "AQLDJW61G20701274", "images": list});
        std::fs::write(
            d.path().join("manifest.json"),
            serde_json::to_vec(&m).unwrap(),
        )
        .unwrap();
        d
    }

    fn facts(fw: &str) -> ChargerFacts {
        ChargerFacts {
            serial: Some("AQLDJW61G20701274".into()),
            firmware: Some(fw.into()),
            module: Some("v0.0.5.2".into()),
        }
    }

    #[test]
    fn versions() {
        assert_eq!(parse_version("v1.6.1.0"), Some(vec![1, 6, 1, 0]));
        assert_eq!(parse_version("V2.0"), Some(vec![2, 0]));
        assert_eq!(parse_version("abc"), None);
        assert_eq!(parse_version(""), None);
        assert_eq!(
            compare_versions("v1.7.0.0", "v1.6.1.0"),
            Some(Ordering::Greater)
        );
        assert_eq!(
            compare_versions("v1.6.1", "v1.6.1.0"),
            Some(Ordering::Equal)
        );
        assert_eq!(
            compare_versions("v1.6.0.9", "v1.6.1.0"),
            Some(Ordering::Less)
        );
        assert_eq!(compare_versions("x", "v1"), None);
    }

    #[test]
    fn loads_and_verifies_a_download() {
        let mcu = vec![7u8; 5000];
        let d = fwdir(&[
            ("A2687", "lastPackage", "v1.7.0.0", &[1, 2, 3]),
            ("A2687_mcu", "children[0]", "v1.7.0.0", &mcu),
        ]);
        let fw = load(d.path()).unwrap();
        assert_eq!(fw.device_sn, "AQLDJW61G20701274");
        assert_eq!(fw.images.len(), 1);
        assert_eq!(fw.images[0].image.bytes(), &mcu[..]);
        assert!(fw.images[0].names_model);
        assert!(!fw.images[0].whole_package);
        assert_eq!(fw.skipped.len(), 1);
        let c = check(&fw, &facts("v1.6.1.0"), false, ModuleChoice::Unset);
        assert!(c.problems.is_empty(), "{:?}", c.problems);
        assert_eq!(c.images.len(), 1);
    }

    #[test]
    fn whole_package_is_the_mcu_image_when_alone() {
        let d = fwdir(&[("A2687", "lastPackage", "v1.7.0.0", &[1, 2, 3])]);
        let fw = load(d.path()).unwrap();
        assert!(fw.images[0].whole_package);
        assert_eq!(fw.images[0].image.kind(), &ImageKind::Mcu);
        let c = check(&fw, &facts("v1.6.1.0"), false, ModuleChoice::Unset);
        assert!(c.problems.is_empty());
        assert!(c.notes.iter().any(|n| n.contains("whole package")));
    }

    #[test]
    fn a_tampered_file_is_refused() {
        let d = fwdir(&[("A2687_mcu", "children[0]", "v1.7.0.0", &[1, 2, 3, 4])]);
        std::fs::write(d.path().join("A2687_mcu__v1.7.0.0.bin"), [1, 2, 3, 5]).unwrap();
        assert!(load(d.path()).unwrap_err().contains("MD5"));
        std::fs::write(d.path().join("A2687_mcu__v1.7.0.0.bin"), [1, 2, 3]).unwrap();
        assert!(load(d.path()).unwrap_err().contains("bytes"));
        std::fs::remove_file(d.path().join("A2687_mcu__v1.7.0.0.bin")).unwrap();
        assert!(load(d.path()).is_err());
    }

    #[test]
    fn unverified_or_unknown_images_are_refused() {
        let d = fwdir(&[("A2687_mystery", "children[0]", "v1", &[1])]);
        assert!(load(d.path()).unwrap_err().contains("unknown chip type"));
        let d = fwdir(&[("A2687_mcu", "children[0]", "v1", &[1])]);
        let p = d.path().join("manifest.json");
        let s = std::fs::read_to_string(&p)
            .unwrap()
            .replace("\"md5_ok\":true", "\"md5_ok\":null");
        std::fs::write(&p, s).unwrap();
        assert!(load(d.path()).unwrap_err().contains("could not verify"));
        assert!(load(Path::new("/nonexistent/fw"))
            .unwrap_err()
            .contains("manifest"));
    }

    #[test]
    fn checks_refuse_wrong_charger_old_version_and_other_models() {
        let d = fwdir(&[("A2687_mcu", "children[0]", "v1.6.1.0", &[1, 2])]);
        let fw = load(d.path()).unwrap();
        let c = check(&fw, &facts("v1.6.1.0"), false, ModuleChoice::Unset);
        assert_eq!(c.problems.len(), 1);
        assert!(c.problems[0].contains("not newer"));
        let c = check(&fw, &facts("v1.6.1.0"), true, ModuleChoice::Unset);
        assert!(c.problems.is_empty());
        let mut other = facts("v1.0.0.0");
        other.serial = Some("AQLDJW00000000000".into());
        let c = check(&fw, &other, true, ModuleChoice::Unset);
        assert!(c.problems[0].contains("manifest is for"));
        let mut unknown = facts("v1.0.0.0");
        unknown.firmware = None;
        assert!(!check(&fw, &unknown, false, ModuleChoice::Unset)
            .problems
            .is_empty());

        let d = fwdir(&[("mcu", "children[0]", "v9", &[1, 2])]);
        let fw = load(d.path()).unwrap();
        let c = check(&fw, &facts("v1.6.1.0"), false, ModuleChoice::Unset);
        assert!(c.problems.iter().any(|p| p.contains("names the A2687")));
    }

    #[test]
    fn module_images_need_a_choice() {
        let d = fwdir(&[
            ("A2687_mcu", "children[0]", "v1.7.0.0", &[1, 2]),
            ("A2687_module", "children[1]", "v0.0.6.0", &[3, 4]),
        ]);
        let fw = load(d.path()).unwrap();
        let f = facts("v1.6.1.0");
        let c = check(&fw, &f, false, ModuleChoice::Unset);
        assert!(c.problems.iter().any(|p| p.contains("--include-module")));
        let c = check(&fw, &f, false, ModuleChoice::Include);
        assert!(c.problems.is_empty(), "{:?}", c.problems);
        assert_eq!(c.images.len(), 2);
        let c = check(&fw, &f, false, ModuleChoice::Skip);
        assert!(c.problems.is_empty());
        assert_eq!(c.images.len(), 1);
    }

    #[test]
    fn plan_fits_the_a2687_mtu() {
        let d = fwdir(&[("A2687_mcu", "children[0]", "v1.7.0.0", &[9; 196_608])]);
        let fw = load(d.path()).unwrap();
        let imgs: Vec<VerifiedImage> = fw.images.iter().map(|c| c.image.clone()).collect();
        let p = ota::plan(&imgs, &OtaConfig::a2687(295)).unwrap();
        assert_eq!(p[0].packets, 1639);
        assert!(ota::plan(&imgs, &OtaConfig::a2687(23)).is_err());
    }
}
