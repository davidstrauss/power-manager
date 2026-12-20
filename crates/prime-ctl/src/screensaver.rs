//! `prime-ctl screensaver`: custom screensaver pictures on the A2687
//! (protocol doc §17). **Untested on our charger**; the upload follows three
//! public implementations, one of which was tested on an A2687.
//!
//! * `upload <IMAGE> [MAC]` converts the picture to the charger's 240×240
//!   JPEG and, unless `--dry-run`, uploads it with `02 1F`, `02 20` and
//!   `02 21` ([`safety::SCREENSAVER_UPLOAD`]), then confirms from status
//!   `E1`. Until one upload has worked, it needs `--yes`.
//! * `--dry-run` sends nothing without a MAC; with one it connects on a
//!   read-only list ([`safety::SCREENSAVER_DRY_RUN`]) and reads the status.
//!   `--preview FILE` writes the JPEG that would be sent, decoded again, as
//!   a PNG.
//! * `show` selects a picture already on the charger (`02 1F` only).
//! * `on` / `off` send `02 22`, a guess from the A2345 table; they need
//!   `--yes`.

use crate::{
    connect, describe_reply, guest, now, options, ota, read_snapshot, resolve_id, safety, selftest,
    Fail, Snapshot, Target, REPLY_TIMEOUT,
};
use prime_ble::Session;
use prime_proto::screensaver::picture::{self, Converted, Fit};
use prime_proto::screensaver::{
    self, result, Ack, Action, Current, Event, Outcome, Upload, UploadConfig, UploadError,
};
use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::time::Instant;

/// Largest picture file read.
pub const MAX_INPUT: u64 = 64 << 20;
/// The module firmware on which the public upload was tested (LYJW131,
/// silviot). silviot saw an upload on v0.0.3.7 finish without the picture
/// appearing.
pub const TESTED_MODULE: &str = "v0.0.5.2";
/// File in the state directory that records a confirmed upload; until it
/// exists, an upload needs `--yes`.
const MARKER: &str = "screensaver-uploaded";
/// How long to watch status for the new id after the transfer.
const CONFIRM_WITHIN: Duration = Duration::from_secs(8);

const EXPERIMENTAL: &str = "\
EXPERIMENTAL: the screensaver upload has not been run on this charger yet.
It follows public implementations (one tested on an A2687 with module
firmware v0.0.5.2). It writes a picture into one of the charger's four
picture slots, overwriting the oldest. It does not touch the firmware or the
charging settings. Keep the Anker app closed during the upload.";

#[derive(Debug)]
pub struct UploadArgs {
    pub image: PathBuf,
    pub mac: Option<String>,
    pub user_id: Option<String>,
    pub guest: bool,
    pub verbose: bool,
    pub fit: Fit,
    pub preview: Option<PathBuf>,
    pub dry_run: bool,
    pub id: Option<u16>,
    pub yes: bool,
}

fn read_limited(path: &Path, max: u64) -> Result<Vec<u8>, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a file", path.display()));
    }
    if meta.len() > max {
        return Err(format!(
            "{} is {} bytes, more than the {max} accepted",
            path.display(),
            meta.len()
        ));
    }
    std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn marker_path() -> Option<PathBuf> {
    guest::state_dir().ok().map(|d| d.join(MARKER))
}

fn confirmed_before() -> bool {
    marker_path().is_some_and(|p| p.is_file())
}

fn remember_upload(id: u16, crc: u32) {
    let Some(p) = marker_path() else { return };
    let write = || -> std::io::Result<()> {
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&p, format!("id {id} crc {crc:08x} time {}\n", now()))
    };
    if let Err(e) = write() {
        println!("note: could not record the upload in {}: {e}", p.display());
    }
}

/// Whether a module version is older than the one the public upload was
/// tested on. `None` when it cannot be read.
pub fn module_older_than_tested(module: &str) -> Option<bool> {
    ota::compare_versions(module, TESTED_MODULE).map(|o| o == Ordering::Less)
}

fn describe_current(c: &Option<Current>) -> String {
    match c {
        Some(c) => c.to_string(),
        None => "missing (no E1 in the status)".into(),
    }
}

fn print_conversion(path: &Path, c: &Converted, id: u16, att_mtu: usize) {
    let p = &c.picture;
    println!("picture {}:", path.display());
    println!(
        "  read as         {} {}x{}{}",
        c.format
            .map(|f| format!("{f:?}").to_uppercase())
            .unwrap_or_else(|| "?".into()),
        c.stored_size.0,
        c.stored_size.1,
        if c.reoriented {
            format!(
                ", turned upright per its EXIF orientation to {}x{}",
                c.upright_size.0, c.upright_size.1
            )
        } else {
            String::new()
        }
    );
    println!(
        "  fit             {} ({})",
        c.fit,
        match c.fit {
            Fit::Crop => "the middle square, scaled to 240x240",
            Fit::Letterbox => "the whole picture, scaled into 240x240 on black",
        }
    );
    println!(
        "  sent as         {}x{} baseline JPEG, quality {}, {} bytes",
        c.pixels.width(),
        c.pixels.height(),
        c.quality,
        p.len()
    );
    println!("  CRC-32          {:08X}", p.crc());
    println!("  picture id      {id}");
    let cfg = UploadConfig::a2687(att_mtu);
    println!(
        "  transfer        {} chunks of {} bytes ({} bytes of padding), acks every {}; \
         at least {:.1} s",
        p.chunks(),
        screensaver::CHUNK,
        p.padding(),
        screensaver::ACK_EVERY,
        cfg.min_time(p.chunks()).as_secs_f64()
    );
}

fn print_plan(id: u16) {
    println!("plan (protocol doc §17, from public implementations):");
    println!("  1. 02 1F select id {id}; the charger answers 11 (no such picture yet) or 00");
    println!("  2. 02 20 start: id, CRC, size, ack every 10, 156-byte chunks, chunk count");
    println!("  3. 02 21 chunks, 40 ms apart, waiting for the ack after every 10th and the last");
    println!("  4. read status until E1 shows id {id} (02 1F once more if it does not)");
}

/// Read status and the picture on screen.
async fn current(s: &mut Session) -> Result<(Snapshot, Option<Current>), Fail> {
    let snap = read_snapshot(s).await?;
    let c = Current::from_tlvs(&snap.tlvs);
    Ok((snap, c))
}

fn need_id(who: &Target) -> Result<(), Fail> {
    if !who.guest && who.user_id.as_deref().is_none_or(|u| u.trim().is_empty()) {
        return Err(Fail(
            "connecting needs --user-id (or ANKER_USER_ID) or --guest".into(),
            2,
        ));
    }
    Ok(())
}

pub async fn cmd_upload(a: UploadArgs) -> Result<(), Fail> {
    println!(
        "prime-ctl screensaver upload ({}); EXPERIMENTAL, untested on this charger",
        if a.dry_run { "dry run" } else { "UPLOAD" }
    );
    // 1. The picture, before any Bluetooth.
    let bytes = read_limited(&a.image, MAX_INPUT).map_err(|e| Fail(e, 2))?;
    let c = picture::convert(&bytes, a.fit).map_err(|e| Fail(e, 2))?;
    let id =
        a.id.unwrap_or_else(|| screensaver::default_id(c.picture.crc()));
    print_conversion(&a.image, &c, id, 295);
    if let Some(out) = &a.preview {
        let png = picture::preview_png(&c.picture).map_err(|e| Fail(e, 2))?;
        std::fs::write(out, png)
            .map_err(|e| Fail(format!("cannot write {}: {e}", out.display()), 2))?;
        println!(
            "  preview         {} (the JPEG above, decoded again)",
            out.display()
        );
    }
    print_plan(id);

    let target = a.mac.clone().map(|mac| Target {
        mac,
        user_id: a.user_id.clone(),
        guest: a.guest,
        verbose: a.verbose,
    });
    let first = !confirmed_before();
    if a.dry_run {
        return dry_run(&c, id, target, first).await;
    }
    let Some(target) = target else {
        return Err(Fail(
            "give the charger's Bluetooth address after the picture, or use --dry-run".into(),
            2,
        ));
    };
    need_id(&target)?;
    if first && !a.yes {
        return Err(Fail(
            format!(
                "{EXPERIMENTAL}\n\nNothing was sent. Re-run with --yes to upload (needed until one \
                 upload has worked)."
            ),
            2,
        ));
    }
    println!();
    println!("{EXPERIMENTAL}");
    println!();
    let (uid, what) = resolve_id(&target)?;
    let mut s = connect(
        &target,
        &uid,
        what,
        safety::SCREENSAVER_UPLOAD,
        &options(target.verbose),
    )
    .await?;
    let r = upload(&mut s, &c, id).await;
    s.close().await;
    let line = r?;
    remember_upload(id, c.picture.crc());
    println!("{line}");
    Ok(())
}

async fn dry_run(c: &Converted, id: u16, target: Option<Target>, first: bool) -> Result<(), Fail> {
    let mut problems = Vec::new();
    match target {
        None => println!(
            "DRY RUN: no Bluetooth (give the charger's address to also check it read-only)."
        ),
        Some(t) => {
            need_id(&t)?;
            let (uid, what) = resolve_id(&t)?;
            let mut s = connect(
                &t,
                &uid,
                what,
                safety::SCREENSAVER_DRY_RUN,
                &options(t.verbose),
            )
            .await?;
            let r = current(&mut s).await;
            let att_mtu = s.att_mtu();
            let module = s.info().module_version.clone();
            s.close().await;
            let (_, cur) = r?;
            println!("charger:");
            println!("  picture on screen  {}", describe_current(&cur));
            println!("  module             {}", module.as_deref().unwrap_or("-"));
            println!("  ATT MTU            {att_mtu}");
            if cur.is_none() {
                problems.push(
                    "the status has no E1, so an upload could not be confirmed (older firmware?)"
                        .to_string(),
                );
            }
            match module.as_deref().and_then(module_older_than_tested) {
                Some(true) => println!(
                    "  NOTE: module {} is older than {TESTED_MODULE}, the version the public upload \
                     was tested on; on v0.0.3.7 an upload finished without the picture appearing",
                    module.as_deref().unwrap_or("?")
                ),
                Some(false) => println!("  OK: module firmware at least {TESTED_MODULE}"),
                None => println!("  NOTE: the module version could not be compared with {TESTED_MODULE}"),
            }
            if let Err(e) = Upload::new(c.picture.clone(), id, 0, UploadConfig::a2687(att_mtu)) {
                problems.push(e.to_string());
            }
            println!("DRY RUN: only the handshake and one status read were sent.");
        }
    }
    if !problems.is_empty() {
        return Err(Fail(
            format!(
                "RESULT: {}; an upload would not be confirmed.",
                problems.join("; ")
            ),
            1,
        ));
    }
    println!(
        "RESULT: the picture converts ({} bytes, {} chunks, CRC {:08X}, id {id}). To upload it, \
         run the same command with the charger's address and without --dry-run{}.",
        c.picture.len(),
        c.picture.chunks(),
        c.picture.crc(),
        if first { ", plus --yes" } else { "" }
    );
    Ok(())
}

/// The upload on an open session. Returns the RESULT line.
async fn upload(s: &mut Session, c: &Converted, id: u16) -> Result<String, Fail> {
    let (_, before) = current(s).await?;
    println!("picture on screen before: {}", describe_current(&before));
    if let Some(m) = s.info().module_version.clone() {
        if module_older_than_tested(&m) == Some(true) {
            println!(
                "NOTE: module {m} is older than {TESTED_MODULE}, the version the public upload was \
                 tested on; trying anyway"
            );
        }
    }
    let cfg = UploadConfig::a2687(s.att_mtu());
    let mut u = Upload::new(c.picture.clone(), id, now(), cfg)
        .map_err(|e| Fail(format!("RESULT: {e}; nothing was sent"), 1))?;
    while s.recv(Duration::ZERO).await?.is_some() {}
    println!("uploading; Ctrl-C stops it");
    let outcome = run_upload(s, &mut u).await?;
    let p = u.progress();
    let final_result = match outcome {
        Outcome::Aborted => {
            return Err(Fail(
                format!(
                    "RESULT: stopped by Ctrl-C after {} of {} chunks. {AFTER_STOP}",
                    p.acked, p.total
                ),
                1,
            ))
        }
        Outcome::Failed(e) => {
            let tail = match e {
                UploadError::Refused { .. } | UploadError::NoReply { .. } if p.acked == 0 => {
                    "No picture data was stored; the charger is unchanged."
                }
                _ => AFTER_STOP,
            };
            return Err(Fail(format!("RESULT: {e}. {tail}"), 1));
        }
        Outcome::Stored { final_result, .. } => final_result,
    };
    println!(
        "every chunk acknowledged; the last ack was 0x{final_result:02X} ({})",
        result::name(final_result)
    );
    // The screen should switch by itself; look for the id in E1.
    let mut after = watch_for(s, id, CONFIRM_WITHIN).await?;
    if after.as_ref().map(|c| c.id) != Some(id) {
        println!("E1 does not show id {id} yet; selecting it with 02 1F ...");
        let r = s
            .request(
                screensaver::FUNCTION,
                screensaver::SELECT,
                &screensaver::select_body(u32::from(id), c.picture.crc(), now()),
                REPLY_TIMEOUT,
            )
            .await?;
        println!("  {}", describe_select(&r));
        after = watch_for(s, id, CONFIRM_WITHIN).await?;
    }
    verdict(id, c.picture.crc(), &before, &after)
}

fn describe_select(r: &Option<prime_ble::Incoming>) -> String {
    match r.as_ref().and_then(|i| i.plain.as_deref()) {
        Some(p) => match Ack::parse(p).result {
            Some(code) => format!(
                "{}, result 0x{code:02X} ({})",
                describe_reply(r),
                result::name(code)
            ),
            None => describe_reply(r),
        },
        None => describe_reply(r),
    }
}

/// Read status about once a second until `E1` shows `id` or `within` ends.
async fn watch_for(s: &mut Session, id: u16, within: Duration) -> Result<Option<Current>, Fail> {
    let deadline = Instant::now() + within;
    let mut last = None;
    loop {
        match current(s).await {
            Ok((_, c)) => {
                if c.as_ref().is_some_and(|c| c.id == id) {
                    return Ok(c);
                }
                last = c;
            }
            Err(Fail(e, _)) => println!("  status read failed: {e}"),
        }
        if Instant::now() >= deadline {
            return Ok(last);
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// The RESULT line of an upload whose chunks were all acknowledged.
pub fn verdict(
    id: u16,
    crc: u32,
    before: &Option<Current>,
    after: &Option<Current>,
) -> Result<String, Fail> {
    let show = format!("prime-ctl screensaver show <MAC> --id {id} --crc {crc:08X}");
    match (before, after) {
        (_, None) => Err(Fail(
            "RESULT: the charger acknowledged every chunk, but its status has no E1, so the \
             picture cannot be confirmed; look at the charger's screen."
                .into(),
            1,
        )),
        (Some(b), Some(a)) if a.id == id && b.id != id => Ok(format!(
            "RESULT: E1 changed {} -> {}: the picture is uploaded and on the screen. \
             To show it again later: {show}",
            b.id, a.id
        )),
        (_, Some(a)) if a.id == id => Ok(format!(
            "RESULT: E1 shows id {id}: the picture is uploaded and on the screen. \
             To show it again later: {show}"
        )),
        (_, Some(a)) => Err(Fail(
            format!(
                "RESULT: the charger acknowledged every chunk, but E1 still shows {} instead of \
                 id {id}; look at the charger's screen.",
                a
            ),
            1,
        )),
    }
}

const AFTER_STOP: &str = "No abort command is known, so nothing more was sent. The charger \
keeps its other pictures; the slot being written holds a partial picture until a later upload \
overwrites it. Running the upload again starts from the beginning.";

/// Percent steps at which progress is printed.
const PROGRESS_STEP: u32 = 10;

fn print_event(e: &Event, shown: &mut u32) {
    match e {
        Event::SelectAnswered { result: r } => match r {
            Some(code) => println!("  02 1F select: 0x{code:02X} ({})", result::name(*code)),
            None => println!("  02 1F select: answered without a result code"),
        },
        Event::StartAccepted { chunks } => {
            *shown = 0;
            println!("  02 20 start accepted: {chunks} chunks")
        }
        Event::Acked { next, total } => {
            let pct = u32::from(*next) * 100 / u32::from((*total).max(1));
            if pct >= *shown + PROGRESS_STEP || next == total {
                *shown = pct - pct % PROGRESS_STEP;
                println!("  {next}/{total} chunks ({pct} %)");
            }
        }
        Event::Restart { attempt, at, why } => {
            println!(
                "  restarting the transfer from 02 20 (attempt {attempt}; at chunk {at}: {why})"
            )
        }
        Event::Stored { result: r } => {
            println!("  last chunk: 0x{r:02X} ({})", result::name(*r))
        }
    }
}

async fn run_upload(s: &mut Session, u: &mut Upload) -> Result<Outcome, Fail> {
    let start = Instant::now();
    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);
    let mut interrupted = false;
    let mut shown = 0u32;
    let outcome = loop {
        for e in u.take_events() {
            print_event(&e, &mut shown);
        }
        match u.poll(start.elapsed()) {
            Action::Send(o) => {
                if let Err(e) = s.send(o.function, o.opcode, &o.plain).await {
                    u.abort();
                    let p = u.progress();
                    return Err(Fail(
                        format!(
                            "{}\nRESULT: the upload broke off after {} of {} chunks. {AFTER_STOP}",
                            Fail::from(e).0,
                            p.acked,
                            p.total
                        ),
                        1,
                    ));
                }
            }
            Action::Wait { until } => {
                let left = until.saturating_sub(start.elapsed());
                tokio::select! {
                    r = s.recv(left) => match r {
                        Ok(Some(i)) => {
                            if let Some(p) = &i.plain {
                                u.on_frame(start.elapsed(), &i.frame, p);
                            }
                        }
                        Ok(None) => {}
                        Err(e) => {
                            u.abort();
                            let p = u.progress();
                            return Err(Fail(
                                format!(
                                    "{}\nRESULT: the link dropped after {} of {} chunks. {AFTER_STOP}",
                                    Fail::from(e).0, p.acked, p.total
                                ),
                                1,
                            ));
                        }
                    },
                    _ = &mut ctrl_c, if !interrupted => {
                        interrupted = true;
                        println!("\nCtrl-C: stopping");
                        u.abort();
                    }
                }
            }
            Action::Finished(o) => break o,
        }
    };
    for e in u.take_events() {
        print_event(&e, &mut shown);
    }
    Ok(outcome)
}

// ---------------------------------------------------------------------------
// show, on, off

pub async fn cmd_show(t: Target, id: u16, crc: u32) -> Result<(), Fail> {
    let (uid, what) = resolve_id(&t)?;
    let mut s = connect(
        &t,
        &uid,
        what,
        safety::SCREENSAVER_SHOW,
        &options(t.verbose),
    )
    .await?;
    let r = async {
        let (_, before) = current(&mut s).await?;
        println!("picture on screen before: {}", describe_current(&before));
        println!("writing 02 1F select id {id}, CRC {crc:08X} ...");
        let reply = s
            .request(
                screensaver::FUNCTION,
                screensaver::SELECT,
                &screensaver::select_body(u32::from(id), crc, now()),
                REPLY_TIMEOUT,
            )
            .await?;
        println!("  {}", describe_select(&reply));
        let code = reply
            .as_ref()
            .and_then(|i| i.plain.as_deref())
            .and_then(|p| Ack::parse(p).result);
        if code == Some(result::NOT_ON_DEVICE) {
            return Err(Fail(
                format!(
                    "RESULT: the charger has no picture under id {id} (it keeps four; a newer \
                     upload may have replaced it). Upload it again."
                ),
                1,
            ));
        }
        let after = watch_for(&mut s, id, Duration::from_secs(5)).await?;
        match after {
            Some(a) if a.id == id => {
                println!(
                    "RESULT: E1 {} -> {}: the picture is on the screen.",
                    before.map(|b| b.id.to_string()).unwrap_or("?".into()),
                    a.id
                );
                Ok(())
            }
            other => Err(Fail(
                format!(
                    "RESULT: E1 does not show id {id} (it shows {}).",
                    describe_current(&other)
                ),
                1,
            )),
        }
    }
    .await;
    s.close().await;
    r
}

pub async fn cmd_switch(t: Target, on: bool, yes: bool) -> Result<(), Fail> {
    let word = if on { "on" } else { "off" };
    let warning = "\
EXPERIMENTAL GUESS: 02 22 (custom screensaver switch) comes from the A2345's
command table. No public A2687 implementation sends it, so whether this
charger knows it, and what it does, is unknown. Other A2687 commands answer
unknown bodies with 0x04 or ignore them.";
    if !yes {
        return Err(Fail(
            format!("{warning}\n\nNothing was sent. Re-run with --yes to try it."),
            2,
        ));
    }
    println!("{warning}");
    let (uid, what) = resolve_id(&t)?;
    let mut s = connect(
        &t,
        &uid,
        what,
        safety::SCREENSAVER_SWITCH,
        &options(t.verbose),
    )
    .await?;
    let r = async {
        let (b, before) = current(&mut s).await?;
        println!("picture on screen before: {}", describe_current(&before));
        if let Some(c) = &before {
            println!("  E1 raw: {}", hexs(&c.raw));
        }
        println!("writing 02 22 custom screensaver {word} ...");
        let reply = s
            .request(
                screensaver::FUNCTION,
                screensaver::SWITCH,
                &screensaver::switch_body(on, now()),
                REPLY_TIMEOUT,
            )
            .await?;
        println!("  {}", describe_reply(&reply));
        tokio::time::sleep(selftest::SETTLE).await;
        let (a, after) = current(&mut s).await?;
        println!("picture on screen after: {}", describe_current(&after));
        if let Some(c) = &after {
            println!("  E1 raw: {}", hexs(&c.raw));
        }
        let changed = selftest::changed_tlvs(&b.tlvs, &a.tlvs);
        for line in &changed {
            println!("  changed: {line}");
        }
        let code = reply.as_ref().and_then(|i| i.status).map(|s| s.to_wire());
        switch_verdict(word, reply.is_some(), code, &changed)
    }
    .await;
    s.close().await;
    r.map(|line| println!("{line}"))
}

fn hexs(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The RESULT line of `on` / `off`: success only if the charger said 0x00
/// and some status field changed.
pub fn switch_verdict(
    word: &str,
    replied: bool,
    code: Option<u8>,
    changed: &[String],
) -> Result<String, Fail> {
    match (replied, code) {
        (false, _) => Err(Fail(
            "RESULT: no reply to 02 22; the A2687 probably does not know it. Nothing changed that the status shows.".to_string(),
            1,
        )),
        (true, Some(c)) if c != 0 => Err(Fail(
            format!("RESULT: the charger answered 02 22 with status 0x{c:02X}; the switch {word} did not apply."),
            1,
        )),
        (true, _) if changed.is_empty() => Err(Fail(
            format!(
                "RESULT: the charger acknowledged 02 22, but no status field changed; whether the \
                 screensaver is now {word} is unknown. Please report what the screen shows."
            ),
            1,
        )),
        (true, _) => Ok(format!(
            "RESULT: the charger acknowledged 02 22 and {} status field(s) changed (above); \
             please report what the screen shows.",
            changed.len()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cur(id: u16) -> Option<Current> {
        let mut raw = vec![0x80, 0x03];
        raw.extend_from_slice(&id.to_le_bytes());
        raw.extend_from_slice(&[0; 6]);
        Current::parse(&raw)
    }

    #[test]
    fn upload_verdicts() {
        let ok = verdict(1001, 0xABCD, &cur(24551), &cur(1001)).unwrap();
        assert!(ok.starts_with("RESULT: E1 changed 24551 -> 1001"), "{ok}");
        assert!(ok.contains("--id 1001 --crc 0000ABCD"));
        let same = verdict(1001, 1, &cur(1001), &cur(1001)).unwrap();
        assert!(same.starts_with("RESULT: E1 shows id 1001"));
        let none = verdict(1001, 1, &None, &cur(1001)).unwrap();
        assert!(none.starts_with("RESULT: E1 shows id 1001"));
        let Fail(msg, code) = verdict(1001, 1, &cur(5), &cur(5)).unwrap_err();
        assert_eq!(code, 1);
        assert!(msg.contains("still shows id 5"), "{msg}");
        let Fail(msg, _) = verdict(1001, 1, &cur(5), &None).unwrap_err();
        assert!(msg.contains("no E1"));
    }

    #[test]
    fn switch_verdicts() {
        assert!(switch_verdict("on", false, None, &[]).is_err());
        let Fail(m, _) = switch_verdict("on", true, Some(4), &[]).unwrap_err();
        assert!(m.contains("0x04"));
        let Fail(m, _) = switch_verdict("off", true, Some(0), &[]).unwrap_err();
        assert!(m.contains("no status field changed"));
        let ok = switch_verdict("on", true, Some(0), &["E1 a -> b".into()]).unwrap();
        assert!(ok.contains("1 status field(s) changed"));
    }

    #[test]
    fn module_versions() {
        assert_eq!(module_older_than_tested("v0.0.3.7"), Some(true));
        assert_eq!(module_older_than_tested("v0.0.5.2"), Some(false));
        assert_eq!(module_older_than_tested("v0.0.6.0"), Some(false));
        assert_eq!(module_older_than_tested("?"), None);
    }

    #[test]
    fn dry_run_without_a_charger_converts_and_previews() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("in.png");
        let img = image::RgbImage::from_fn(64, 32, |x, _| image::Rgb([x as u8 * 4, 0, 255]));
        img.save(&src).unwrap();
        let out = dir.path().join("preview.png");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(cmd_upload(UploadArgs {
            image: src,
            mac: None,
            user_id: None,
            guest: false,
            verbose: false,
            fit: Fit::Letterbox,
            preview: Some(out.clone()),
            dry_run: true,
            id: None,
            yes: false,
        }))
        .unwrap_or_else(|Fail(m, _)| panic!("{m}"));
        let back = image::open(&out).unwrap();
        assert_eq!((back.width(), back.height()), (240, 240));
    }

    #[test]
    fn upload_without_mac_or_with_bad_input_refuses_before_bluetooth() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("in.png");
        image::RgbImage::from_pixel(8, 8, image::Rgb([1, 2, 3]))
            .save(&src)
            .unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let args = |image: PathBuf, mac: Option<&str>| UploadArgs {
            image,
            mac: mac.map(str::to_string),
            user_id: None,
            guest: false,
            verbose: false,
            fit: Fit::Crop,
            preview: None,
            dry_run: false,
            id: None,
            yes: true,
        };
        let Fail(m, code) = rt
            .block_on(cmd_upload(args(src.clone(), None)))
            .unwrap_err();
        assert_eq!(code, 2);
        assert!(m.contains("Bluetooth address"), "{m}");
        let Fail(m, code) = rt
            .block_on(cmd_upload(args(src, Some("AA:BB:CC:DD:EE:FF"))))
            .unwrap_err();
        assert_eq!(code, 2);
        assert!(m.contains("--user-id"), "{m}");
        let bad = dir.path().join("bad.png");
        std::fs::write(&bad, b"not a picture").unwrap();
        let Fail(_, code) = rt.block_on(cmd_upload(args(bad, None))).unwrap_err();
        assert_eq!(code, 2);
    }
}
