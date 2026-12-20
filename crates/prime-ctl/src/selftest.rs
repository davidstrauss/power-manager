//! `prime-ctl selftest`: try every new setting write once, restore each
//! original value, and print a table to paste back.
//!
//! Safety rules:
//! * a port that is delivering power is never switched off (the busiest one
//!   is named in the output), so a laptop charging from the charger keeps
//!   charging;
//! * the charging mode is restored as soon as its read-back is in, a few
//!   seconds after the change;
//! * the first refusal or unexpected read-back stops the run; everything
//!   changed so far is then restored (newest first);
//! * the power-cap step saves the stored custom profile (`AB`) first and
//!   writes it back afterwards, so the user's own profile survives; the run
//!   reports whether `AB` ended as it was.

use crate::{now, read_snapshot, send_write, Fail, Snapshot};
use prime_ble::{Incoming, Session};
use prime_proto::a2687::{CustomProfileGuess, Status, PORT_NAMES};
use prime_proto::settings::{
    ChargingMode, Choice, CustomPower, Orientation, Port, Reflected, ScreenOffTime, Write,
};
use prime_proto::tlv::Tlv;
use std::fmt::Write as _;
use std::time::Duration;

/// Time between a write and its read-back.
pub const SETTLE: Duration = Duration::from_millis(1500);

/// One line of the result table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub step: String,
    pub write: String,
    pub ack: String,
    pub tlv: String,
    pub before: String,
    pub after: String,
    pub result: &'static str,
}

/// How a write went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    /// The acknowledgement carried a non-success status.
    Refused,
    /// Acknowledged (or not), but status shows another value.
    NotApplied,
    /// The reflecting field is missing from status.
    Unknown,
}

impl Outcome {
    pub fn label(self) -> &'static str {
        match self {
            Outcome::Ok => "ok",
            Outcome::Refused => "REFUSED",
            Outcome::NotApplied => "NOT APPLIED",
            Outcome::Unknown => "NO READBACK",
        }
    }
}

/// Judge a write from its acknowledgement status (`None`: no ack; `Some(0)`
/// success) and its read-back. The A2687 acknowledges the custom-profile
/// write with 0x04 even when it applies it, so for that write the read-back
/// alone decides.
pub fn judge(w: &Write, ack: Option<u8>, reflected: Reflected) -> Outcome {
    let ack = ack.filter(|_| !matches!(w, Write::CustomPower(_)));
    match (ack, reflected) {
        (Some(code), _) if code != 0 => Outcome::Refused,
        (_, Reflected::Yes) => Outcome::Ok,
        (_, Reflected::No) => Outcome::NotApplied,
        (_, Reflected::Unknown) => Outcome::Unknown,
    }
}

/// How the stored custom profile (`AB`) came out of the power-cap step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AbRestore {
    /// The probe never touched it.
    Unchanged,
    /// Back as it was, every byte but the active flag.
    Restored,
    /// The limits are back, but other bytes (the masks) differ.
    LimitsOnly { before: Vec<u8>, after: Vec<u8> },
    /// Still different from before.
    Different {
        before: Vec<u8>,
        after: Option<Vec<u8>>,
    },
    /// `AB` was not in the status before the probe, so it could not be saved.
    NotSaved,
}

impl AbRestore {
    /// Compare `AB` from before the probe with `AB` now; `written_back` says
    /// whether the saved profile was written back.
    pub fn judge(before: Option<&[u8]>, after: Option<&[u8]>, written_back: bool) -> AbRestore {
        let Some(before) = before else {
            return AbRestore::NotSaved;
        };
        let parse = CustomProfileGuess::parse;
        let different = || AbRestore::Different {
            before: before.to_vec(),
            after: after.map(<[u8]>::to_vec),
        };
        match (parse(before), after.and_then(parse)) {
            (Some(b), Some(a)) if b.same_profile(&a) => {
                if written_back {
                    AbRestore::Restored
                } else {
                    AbRestore::Unchanged
                }
            }
            (Some(b), Some(a)) if b.same_limits(&a) => AbRestore::LimitsOnly {
                before: before.to_vec(),
                after: after.unwrap_or_default().to_vec(),
            },
            _ if after == Some(before) => AbRestore::Unchanged,
            _ => different(),
        }
    }

    pub fn ok(&self) -> bool {
        matches!(
            self,
            AbRestore::Unchanged | AbRestore::Restored | AbRestore::LimitsOnly { .. }
        )
    }

    /// The `RESULT:` line for the run's summary.
    pub fn result_line(&self, before: Option<&[u8]>) -> String {
        let text = |v: &[u8]| {
            let w = CustomProfileGuess::parse(v)
                .map(|g| format!(" ({})", g.watts_text()))
                .unwrap_or_default();
            format!("{}{w}", hexs(v))
        };
        match self {
            AbRestore::Unchanged => format!(
                "RESULT: the stored custom profile AB is unchanged: {}.",
                before.map(text).unwrap_or_else(|| "absent".into())
            ),
            AbRestore::Restored => format!(
                "RESULT: the stored custom profile AB was restored: {}.",
                before.map(text).unwrap_or_default()
            ),
            AbRestore::LimitsOnly { before, after } => format!(
                "RESULT: the stored custom profile AB has its limits back, but other bytes \
                 differ: {} (was {}).",
                text(after),
                text(before)
            ),
            AbRestore::Different { before, after } => format!(
                "RESULT: AB RESTORE FAILED: the stored custom profile is {} (was {}).",
                after
                    .as_deref()
                    .map(text)
                    .unwrap_or_else(|| "absent".into()),
                text(before)
            ),
            AbRestore::NotSaved => {
                "RESULT: AB was missing from the status before the power-cap step, so the \
                 stored custom profile could not be saved or checked."
                    .into()
            }
        }
    }
}

fn opt(v: Option<u8>) -> String {
    v.map(|v| v.to_string()).unwrap_or_else(|| "-".into())
}

fn hexs(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// TLVs whose changes are noise (live port readings, attached devices,
/// device time) or are already covered by the table.
fn is_noise(tag: u8) -> bool {
    matches!(tag, 0xA1 | 0xA5..=0xA7 | 0xB4 | 0xFE)
}

/// TLVs that differ between two snapshots, except noise and port control
/// countdown fields, as `TAG old -> new`.
pub fn changed_tlvs(before: &[Tlv], after: &[Tlv]) -> Vec<String> {
    let mut tags: Vec<u8> = before.iter().chain(after).map(|t| t.tag).collect();
    tags.sort_unstable();
    tags.dedup();
    let get = |v: &[Tlv], tag| v.iter().find(|t| t.tag == tag).map(|t| t.value.clone());
    tags.into_iter()
        .filter(|t| !is_noise(*t))
        .filter_map(|tag| {
            let (a, b) = (get(before, tag), get(after, tag));
            (a != b).then(|| {
                format!(
                    "{tag:02X} {} -> {}",
                    a.as_deref().map(hexs).unwrap_or_else(|| "absent".into()),
                    b.as_deref().map(hexs).unwrap_or_else(|| "absent".into())
                )
            })
        })
        .collect()
}

/// Every TLV in one compact line per few entries, for the log.
pub fn raw_dump(tlvs: &[Tlv]) -> Vec<String> {
    let items: Vec<String> = tlvs
        .iter()
        .filter(|t| t.tag != 0xFE)
        .map(|t| format!("{:02X}={}", t.tag, hexs(&t.value)))
        .collect();
    let mut lines = Vec::new();
    let mut line = String::new();
    for i in items {
        if !line.is_empty() && line.len() + i.len() > 96 {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(&i);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// Per-port caps for the custom-profile probe that leave the busiest port at
/// least 15 W above its present draw (at least 100 W, at most 130 W) and add
/// up to 160 W, so nothing charging is slowed.
pub fn probe_caps(st: &Status) -> [u8; 3] {
    let mut caps = [30u8; 3];
    let top = st.busiest_port();
    let draw_w = top
        .and_then(|i| st.ports[i])
        .map(|p| u32::from(p.centiwatts).div_ceil(100))
        .unwrap_or(0);
    let top_w = (draw_w + 15).clamp(100, 130) as u8;
    let rest = (CustomPower::MAX_TOTAL_W as u8 - top_w) / 2;
    let top = top.unwrap_or(0);
    for (i, c) in caps.iter_mut().enumerate() {
        *c = if i == top { top_w } else { rest };
    }
    caps
}

/// Whether the stored profile can be written back without starving the busiest
/// port: it must allow that port at least 15 W above its present draw.
pub fn profile_restore_is_safe(st: &Status, g: &CustomProfileGuess) -> bool {
    match st.busiest_port() {
        None => true,
        Some(i) => {
            let draw_w = st.ports[i]
                .map(|p| u32::from(p.centiwatts).div_ceil(100))
                .unwrap_or(0);
            u32::from(g.watts[i]) >= draw_w + 15
        }
    }
}

/// The plan, derived from the first snapshot: what to try and what to skip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub screen_off: Option<(ScreenOffTime, ScreenOffTime)>,
    /// (target, original orientation, auto-rotate was on)
    pub orientation: Option<(Orientation, Orientation, bool)>,
    pub auto_rotate: Option<bool>,
    /// Ports to toggle, with their original state.
    pub ports: Vec<(Port, bool)>,
    pub charging_mode: Option<(ChargingMode, ChargingMode)>,
    pub power_probe: bool,
    pub skipped: Vec<String>,
}

pub fn plan(st: &Status, power_probe: bool) -> Plan {
    let mut skipped = Vec::new();
    let screen_off = match st.screen_off.and_then(ScreenOffTime::from_wire) {
        Some(o) => {
            let t = if o == ScreenOffTime::Min1 {
                ScreenOffTime::Min5
            } else {
                ScreenOffTime::Min1
            };
            Some((t, o))
        }
        None => {
            skipped.push(format!(
                "screen-timeout: A8 is {} (not a known value)",
                opt(st.screen_off)
            ));
            None
        }
    };
    let orientation = match st.orientation.and_then(Orientation::from_wire) {
        Some(o) => {
            let t = Orientation::from_wire((o.wire() + 2) % 4).expect("0..4");
            Some((t, o, st.auto_rotate == Some(true)))
        }
        None => {
            skipped.push(format!(
                "orientation: AF is {} (not a known value)",
                opt(st.orientation)
            ));
            None
        }
    };
    let auto_rotate = match st.auto_rotate {
        Some(a) => Some(a),
        None => {
            skipped.push("auto-rotate: B2 missing from status".into());
            None
        }
    };
    let busiest = st.busiest_port();
    let mut ports = Vec::new();
    for port in Port::ALL {
        let i = port.index();
        let reading = st.ports[i];
        if Some(i) == busiest {
            let w = reading.map(|p| p.watts()).unwrap_or(0.0);
            skipped.push(format!(
                "port {port}: active with the highest power ({w:.1} W); never switched"
            ));
        } else if reading.is_some_and(|p| p.active()) {
            let w = reading.map(|p| p.watts()).unwrap_or(0.0);
            skipped.push(format!("port {port}: in use ({w:.1} W); not switched"));
        } else {
            match st.controls[i] {
                Some(c) => ports.push((port, c.on)),
                None => skipped.push(format!(
                    "port {port}: control record {:02X} missing",
                    0xAC + i
                )),
            }
        }
    }
    let charging_mode = match st.charging_mode.and_then(ChargingMode::from_wire) {
        Some(m) => {
            let t = match m {
                ChargingMode::Intelligent => ChargingMode::Standard,
                ChargingMode::Standard => ChargingMode::Intelligent,
            };
            Some((t, m))
        }
        None => {
            skipped.push(format!(
                "charging-mode: AA is {} (custom or unknown; it could not be restored)",
                opt(st.charging_mode)
            ));
            None
        }
    };
    let power_probe = power_probe && charging_mode.is_some();
    Plan {
        screen_off,
        orientation,
        auto_rotate,
        ports,
        charging_mode,
        power_probe,
        skipped,
    }
}

/// Why the run stopped.
struct Stop(String);

struct Run<'a> {
    s: &'a mut Session,
    snap: Snapshot,
    rows: Vec<Row>,
    /// Restores still owed, one group per step, newest last.
    undo: Vec<Vec<Write>>,
    /// `AB` as saved before the power-cap step (`None`: no such step).
    ab_saved: Option<Option<Vec<u8>>>,
    /// A custom-profile write was sent, so `AB` may have changed.
    ab_touched: bool,
}

impl Run<'_> {
    /// Write, wait, read back; record a row and print what else changed.
    async fn write(&mut self, step: &str, w: Write) -> Result<Outcome, Fail> {
        let before = w.observed(&self.snap.status);
        println!("- {step}: writing {} ...", w.value_text());
        self.ab_touched |= matches!(w, Write::CustomPower(_));
        let ack: Option<Incoming> = send_write(self.s, &w).await?;
        let ack_code = ack.as_ref().and_then(|a| a.status).map(|s| s.to_wire());
        tokio::time::sleep(SETTLE).await;
        let snap = read_snapshot(self.s).await?;
        let outcome = judge(&w, ack_code, w.reflected(&snap.status));
        for c in changed_tlvs(&self.snap.tlvs, &snap.tlvs) {
            println!("    changed: {c}");
        }
        self.rows.push(Row {
            step: step.into(),
            write: w.value_text(),
            ack: match (&ack, ack_code) {
                (None, _) => "none".into(),
                (Some(_), Some(c)) => format!("{c:02x}"),
                (Some(_), None) => "?".into(),
            },
            tlv: w.reflecting_tlv(),
            before: opt(before),
            after: opt(w.observed(&snap.status)),
            result: outcome.label(),
        });
        println!(
            "    {} {} -> {}: {}",
            w.reflecting_tlv(),
            opt(before),
            opt(w.observed(&snap.status)),
            outcome.label()
        );
        self.snap = snap;
        Ok(outcome)
    }

    /// Change a setting and put it back. `restore` runs in order.
    async fn round_trip(
        &mut self,
        step: &str,
        target: Write,
        restore: Vec<Write>,
    ) -> Result<Result<(), Stop>, Fail> {
        self.undo.push(restore.clone());
        let o = self.write(step, target).await?;
        if o != Outcome::Ok {
            return Ok(Err(Stop(format!("{step}: {}", o.label()))));
        }
        for w in restore {
            let o = self.write(&format!("{step} restore"), w).await?;
            if o != Outcome::Ok {
                return Ok(Err(Stop(format!("{step} restore: {}", o.label()))));
            }
        }
        self.undo.pop();
        Ok(Ok(()))
    }

    /// Put back everything still owed, newest first; each write is tried twice.
    async fn clean_up(&mut self) -> Result<bool, Fail> {
        let mut all_ok = true;
        while let Some(group) = self.undo.pop() {
            for w in group {
                let mut ok = false;
                for _ in 0..2 {
                    if self.write("cleanup", w).await? == Outcome::Ok {
                        ok = true;
                        break;
                    }
                }
                all_ok &= ok;
            }
        }
        Ok(all_ok)
    }

    /// The custom-profile probe. The stored custom profile (`AB`) is saved
    /// first. Each candidate mode value is tried in turn, with the charging
    /// mode restored right after; a refusal of one candidate is a finding,
    /// not a stop. If `AB` changed, the saved profile is then written back
    /// (custom mode with the user's own limits, for a moment) and the
    /// original charging mode restored once more, so `AB` ends as it was.
    async fn power_probe(&mut self, original: ChargingMode) -> Result<Result<(), Stop>, Fail> {
        let caps = probe_caps(&self.snap.status);
        let saved = self.snap.status.custom_profile.clone();
        self.ab_saved = Some(saved.clone());
        let write_back = saved
            .as_deref()
            .and_then(CustomProfileGuess::parse)
            .map(|g| CustomPower::from_stored(&g));
        match &saved {
            Some(ab) => println!(
                "- power-cap: saved the stored custom profile AB {}",
                hexs(ab)
            ),
            None => println!("- power-cap: AB is missing from status, so it cannot be saved"),
        }
        // If the run stops midway, clean-up puts the profile back, then the mode.
        let mut undo = Vec::new();
        if let Some(Ok(c)) = write_back {
            undo.push(Write::CustomPower(c));
        }
        undo.push(Write::ChargingMode(original));

        for mode in [CustomPower::MODE, 4] {
            let Ok(c) = CustomPower::new(mode, caps) else {
                return Ok(Err(Stop("power-cap: bad probe caps".into())));
            };
            self.undo.push(undo.clone());
            let o = self
                .write(&format!("power-cap mode {mode}"), Write::CustomPower(c))
                .await?;
            // AA may now hold anything: restore the mode unconditionally.
            let r = self
                .write("power-cap restore", Write::ChargingMode(original))
                .await?;
            if r != Outcome::Ok {
                return Ok(Err(Stop(format!("power-cap restore: {}", r.label()))));
            }
            self.undo.pop();
            if o == Outcome::Ok {
                break;
            }
        }

        if !ab_changed(saved.as_deref(), self.snap.status.custom_profile.as_deref()) {
            return Ok(Ok(()));
        }
        match write_back {
            Some(Ok(c)) => {
                let g = CustomProfileGuess::parse(saved.as_deref().unwrap_or_default());
                if g.is_some_and(|g| !profile_restore_is_safe(&self.snap.status, &g)) {
                    println!(
                        "NOTE: writing the stored profile back holds the port in use to its \
                         own limit for a few seconds, until the charging mode is restored."
                    );
                }
                self.undo.push(undo);
                let p = self
                    .write("power-cap AB restore", Write::CustomPower(c))
                    .await?;
                if p != Outcome::Ok {
                    println!("NOTE: the profile write-back read back {}.", p.label());
                }
                let r = self
                    .write("power-cap restore", Write::ChargingMode(original))
                    .await?;
                if r != Outcome::Ok {
                    return Ok(Err(Stop(format!("power-cap restore: {}", r.label()))));
                }
                self.undo.pop();
            }
            Some(Err(e)) => println!("NOTE: the saved AB cannot be written back: {e}."),
            None => {}
        }
        Ok(Ok(()))
    }
}

/// The table row comparing `AB` before the power-cap step with `AB` now.
pub fn ab_row(saved: Option<&[u8]>, now: Option<&[u8]>, r: &AbRestore) -> Row {
    let watts = |v: Option<&[u8]>| match v {
        None => "-".to_string(),
        Some(v) => CustomProfileGuess::parse(v)
            .map(|g| g.watts_text())
            .unwrap_or_else(|| hexs(v)),
    };
    Row {
        step: "power-cap AB check".into(),
        write: "-".into(),
        ack: "-".into(),
        tlv: "AB".into(),
        before: watts(saved),
        after: watts(now),
        result: match r {
            AbRestore::Unchanged => "unchanged",
            AbRestore::Restored => "restored",
            AbRestore::LimitsOnly { .. } => "limits restored",
            AbRestore::Different { .. } => "NOT RESTORED",
            AbRestore::NotSaved => "NOT SAVED",
        },
    }
}

/// Whether `AB` differs from the saved value in anything but the active flag.
pub fn ab_changed(saved: Option<&[u8]>, now: Option<&[u8]>) -> bool {
    let parse = CustomProfileGuess::parse;
    match (saved.and_then(parse), now.and_then(parse)) {
        (Some(a), Some(b)) => !a.same_profile(&b),
        _ => saved != now,
    }
}

/// Format the table.
pub fn table(rows: &[Row]) -> String {
    let head = Row {
        step: "STEP".into(),
        write: "WRITE".into(),
        ack: "ACK".into(),
        tlv: "TLV".into(),
        before: "BEFORE".into(),
        after: "AFTER".into(),
        result: "RESULT",
    };
    let all: Vec<&Row> = std::iter::once(&head).chain(rows).collect();
    let w = |f: fn(&Row) -> usize| all.iter().map(|r| f(r)).max().unwrap_or(0);
    let (ws, ww, wa, wt, wb, wf) = (
        w(|r| r.step.len()),
        w(|r| r.write.len()),
        w(|r| r.ack.len()),
        w(|r| r.tlv.len()),
        w(|r| r.before.len()),
        w(|r| r.after.len()),
    );
    let mut out = String::new();
    for r in all {
        let _ = writeln!(
            out,
            "{:ws$}  {:ww$}  {:wa$}  {:wt$}  {:>wb$}  {:>wf$}  {}",
            r.step, r.write, r.ack, r.tlv, r.before, r.after, r.result
        );
    }
    out
}

pub async fn run(s: &mut Session, power_probe: bool) -> Result<bool, Fail> {
    let snap = read_snapshot(s).await?;
    println!("status before:");
    crate::print_status(&snap.status);
    println!("raw status TLVs:");
    for l in raw_dump(&snap.tlvs) {
        println!("  {l}");
    }
    let p = plan(&snap.status, power_probe);
    for sk in &p.skipped {
        println!("SKIP {sk}");
    }
    let mut run = Run {
        s,
        snap,
        rows: Vec::new(),
        undo: Vec::new(),
        ab_saved: None,
        ab_touched: false,
    };
    let stopped = steps(&mut run, &p).await?;
    let restored = match &stopped {
        Err(Stop(why)) => {
            println!("STOP at {why}; restoring what was changed ...");
            run.clean_up().await?
        }
        Ok(()) => true,
    };
    let ab = run.ab_saved.clone().map(|saved| {
        let now = run.snap.status.custom_profile.clone();
        let r = AbRestore::judge(saved.as_deref(), now.as_deref(), run.ab_touched);
        run.rows.push(ab_row(saved.as_deref(), now.as_deref(), &r));
        (saved, r)
    });
    println!();
    println!("SELFTEST TABLE (time {}):", now());
    print!("{}", table(&run.rows));
    for sk in &p.skipped {
        println!("skipped: {sk}");
    }
    let ab_ok = match &ab {
        Some((saved, r)) => {
            println!("{}", r.result_line(saved.as_deref()));
            r.ok()
        }
        None => true,
    };
    match (&stopped, restored) {
        (Ok(()), _) if !ab_ok => {
            println!(
                "SELFTEST: every setting write applied and was restored, but the stored custom \
                 profile AB was not (see the RESULT line above)."
            );
            Ok(false)
        }
        (Ok(()), _) => {
            println!(
                "SELFTEST: every write applied and was restored ({} writes).",
                run.rows.len() - usize::from(ab.is_some())
            );
            Ok(true)
        }
        (Err(Stop(why)), true) if !ab_ok => {
            println!(
                "SELFTEST: stopped at {why}; the settings were restored, but the stored custom \
                 profile AB was not (see the RESULT line above)."
            );
            Ok(false)
        }
        (Err(Stop(why)), true) => {
            println!("SELFTEST: stopped at {why}; everything changed was restored.");
            Ok(false)
        }
        (Err(Stop(why)), false) => {
            println!(
                "SELFTEST: stopped at {why}; RESTORE FAILED for a setting above (see the \
                 cleanup rows). Check the charger."
            );
            Ok(false)
        }
    }
}

async fn steps(run: &mut Run<'_>, p: &Plan) -> Result<Result<(), Stop>, Fail> {
    macro_rules! go {
        ($e:expr) => {
            if let Err(stop) = $e.await? {
                return Ok(Err(stop));
            }
        };
    }
    if let Some((t, o)) = p.screen_off {
        go!(run.round_trip(
            "screen-timeout",
            Write::ScreenOff(t),
            vec![Write::ScreenOff(o)]
        ));
    }
    if let Some((t, o, auto)) = p.orientation {
        let mut restore = vec![Write::Orientation(o)];
        if auto {
            restore.push(Write::AutoRotate(true));
        }
        go!(run.round_trip("orientation", Write::Orientation(t), restore));
    }
    if let Some(a) = p.auto_rotate {
        go!(run.round_trip(
            "auto-rotate",
            Write::AutoRotate(!a),
            vec![Write::AutoRotate(a)]
        ));
    }
    for (port, on) in &p.ports {
        let name = PORT_NAMES[port.index()];
        go!(run.round_trip(
            &format!("port {name}"),
            Write::PortSwitch {
                port: *port,
                on: !on
            },
            vec![Write::PortSwitch {
                port: *port,
                on: *on
            }]
        ));
    }
    if let Some((t, o)) = p.charging_mode {
        go!(run.round_trip(
            "charging-mode",
            Write::ChargingMode(t),
            vec![Write::ChargingMode(o)]
        ));
        if p.power_probe {
            go!(run.power_probe(o));
        }
    }
    Ok(Ok(()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use prime_proto::a2687::{PortControl, PortReading};

    fn control(on: bool) -> Option<PortControl> {
        Some(PortControl {
            on,
            cable: 3,
            ..PortControl::default()
        })
    }

    fn reading(cw: u16) -> Option<PortReading> {
        Some(PortReading {
            mode: u8::from(cw > 0),
            centiwatts: cw,
            ..PortReading::default()
        })
    }

    fn status() -> Status {
        Status {
            screen_off: Some(1),
            charging_mode: Some(0),
            orientation: Some(0),
            auto_rotate: Some(true),
            ports: [reading(7863), reading(0), reading(0)],
            controls: [control(true), control(true), control(false)],
            ..Status::default()
        }
    }

    #[test]
    fn plan_never_switches_the_busy_port() {
        let p = plan(&status(), true);
        assert_eq!(
            p.screen_off,
            Some((ScreenOffTime::Min5, ScreenOffTime::Min1))
        );
        assert_eq!(
            p.orientation,
            Some((Orientation::Down, Orientation::Up, true))
        );
        assert_eq!(p.auto_rotate, Some(true));
        let c2 = Port::new(1).unwrap();
        let c3 = Port::new(2).unwrap();
        assert_eq!(p.ports, vec![(c2, true), (c3, false)]);
        assert_eq!(
            p.charging_mode,
            Some((ChargingMode::Standard, ChargingMode::Intelligent))
        );
        assert!(p.power_probe);
        assert!(p.skipped[0].contains("port C1: active with the highest power (78.6 W)"));
    }

    #[test]
    fn plan_skips_ports_in_use_and_unknown_values() {
        let mut st = status();
        st.ports[2] = reading(500);
        st.charging_mode = Some(2);
        st.screen_off = None;
        st.controls[1] = None;
        let p = plan(&st, true);
        assert!(p.ports.is_empty());
        assert_eq!(p.screen_off, None);
        assert_eq!(p.charging_mode, None);
        assert!(!p.power_probe, "no probe when the mode cannot be restored");
        let all = p.skipped.join("\n");
        assert!(all.contains("port C3: in use (5.0 W)"));
        assert!(all.contains("port C2: control record AD missing"));
        assert!(all.contains("AA is 2"));
        assert!(all.contains("A8 is -"));
        // nothing plugged in: every port is tried
        let mut st = status();
        st.ports = [reading(0), reading(0), reading(0)];
        assert_eq!(plan(&st, false).ports.len(), 3);
        assert!(!plan(&st, false).power_probe);
    }

    #[test]
    fn judging() {
        let w = Write::ScreenOff(ScreenOffTime::Min5);
        assert_eq!(judge(&w, Some(0), Reflected::Yes), Outcome::Ok);
        assert_eq!(judge(&w, None, Reflected::Yes), Outcome::Ok);
        assert_eq!(judge(&w, Some(4), Reflected::Yes), Outcome::Refused);
        assert_eq!(judge(&w, Some(0), Reflected::No), Outcome::NotApplied);
        assert_eq!(judge(&w, None, Reflected::Unknown), Outcome::Unknown);
        // The custom profile is acked 0x04 even when applied: read-back decides.
        let c = Write::CustomPower(CustomPower::new(2, [100, 30, 30]).unwrap());
        assert_eq!(judge(&c, Some(4), Reflected::Yes), Outcome::Ok);
        assert_eq!(judge(&c, Some(4), Reflected::No), Outcome::NotApplied);
        assert_eq!(judge(&c, Some(0), Reflected::No), Outcome::NotApplied);
    }

    fn h(s: &str) -> Vec<u8> {
        hex::decode(s.replace(' ', "")).unwrap()
    }

    #[test]
    fn ab_restore_is_judged_on_everything_but_the_active_flag() {
        // The user's profile, then as the charger left it after the probe.
        let saved = h("04 00 00 0f 2d 00 02 3b 00");
        let probed = h("04 00 00 64 1e 1e 3b 3b 3b");
        let back = h("04 00 00 0f 2d 00 02 3b 00");
        let active = h("04 01 00 0f 2d 00 02 3b 00");
        let masks = h("04 00 00 0f 2d 00 3b 3b 00");

        assert!(ab_changed(Some(&saved), Some(&probed)));
        assert!(!ab_changed(Some(&saved), Some(&active)));
        assert!(ab_changed(Some(&saved), None));
        assert!(!ab_changed(None, None));

        let r = AbRestore::judge(Some(&saved), Some(&back), true);
        assert_eq!(r, AbRestore::Restored);
        assert!(r.ok());
        let line = r.result_line(Some(&saved));
        assert_eq!(
            line,
            "RESULT: the stored custom profile AB was restored: 0400000f2d00023b00 (15/45/0 W)."
        );
        assert_eq!(
            AbRestore::judge(Some(&saved), Some(&active), false),
            AbRestore::Unchanged
        );
        let r = AbRestore::judge(Some(&saved), Some(&masks), true);
        assert!(matches!(r, AbRestore::LimitsOnly { .. }) && r.ok());
        assert!(r.result_line(Some(&saved)).contains("other bytes differ"));
        let r = AbRestore::judge(Some(&saved), Some(&probed), true);
        assert!(!r.ok());
        let line = r.result_line(Some(&saved));
        assert!(line.contains("AB RESTORE FAILED") && line.contains("(100/30/30 W)"));
        assert!(line.contains("was 0400000f2d00023b00 (15/45/0 W)"));
        let r = AbRestore::judge(None, Some(&probed), true);
        assert_eq!(r, AbRestore::NotSaved);
        assert!(!r.ok());

        let row = ab_row(Some(&saved), Some(&back), &AbRestore::Restored);
        assert_eq!(
            (row.tlv.as_str(), row.before.as_str(), row.after.as_str()),
            ("AB", "15/45/0 W", "15/45/0 W")
        );
        assert_eq!(row.result, "restored");
        assert_eq!(ab_row(Some(&saved), None, &r).after, "-");
    }

    #[test]
    fn saved_ab_becomes_its_write_back() {
        let g = CustomProfileGuess::parse(&h("04 00 00 0f 2d 00 02 3b 00")).unwrap();
        let c = CustomPower::from_stored(&g).unwrap();
        assert_eq!(c.mode, 2);
        assert_eq!(c.watts, [15, 45, 0]);
        assert_eq!(c.masks, [0x02, 0x3B, 0]);
        // Status after the write-back, then after AI is restored.
        let mut st = status();
        st.charging_mode = Some(2);
        st.custom_profile = Some(h("04 01 00 0f 2d 00 02 3b 00"));
        assert_eq!(Write::CustomPower(c).reflected(&st), Reflected::Yes);
        st.charging_mode = Some(0);
        st.custom_profile = Some(h("04 00 00 0f 2d 00 02 3b 00"));
        assert_eq!(
            Write::ChargingMode(ChargingMode::Intelligent).reflected(&st),
            Reflected::Yes
        );
    }

    #[test]
    fn caps_leave_room_for_the_busy_port() {
        let st = status(); // C1 at 78.63 W
        let c = probe_caps(&st);
        assert_eq!(c, [100, 30, 30]);
        let mut st = status();
        st.ports[1] = reading(12_000);
        assert_eq!(probe_caps(&st), [15, 130, 15], "busiest C2 at 120 W");
        assert_eq!(probe_caps(&Status::default()), [100, 30, 30]);
        for st in [status(), st] {
            assert!(CustomPower::new(2, probe_caps(&st)).is_ok());
        }
        let g = CustomProfileGuess {
            active: 0,
            auto_exit: 0,
            watts: [0, 55, 105],
            masks: [0, 0x3B, 0x3B],
        };
        assert!(!profile_restore_is_safe(&status(), &g), "C1 would get 0 W");
        let mut st = status();
        st.ports = [reading(0), reading(0), reading(6000)];
        assert!(profile_restore_is_safe(&st, &g), "C3 keeps 105 W for 60 W");
    }

    #[test]
    fn tlv_diff_ignores_noise() {
        let a = vec![
            Tlv::new(0xA5, vec![4, 1, 2]),
            Tlv::new(0xA8, vec![1, 1]),
            Tlv::new(0xFE, vec![1]),
        ];
        let b = vec![
            Tlv::new(0xA5, vec![4, 1, 3]),
            Tlv::new(0xA8, vec![1, 2]),
            Tlv::new(0xB1, vec![1, 0]),
            Tlv::new(0xFE, vec![2]),
        ];
        assert_eq!(
            changed_tlvs(&a, &b),
            vec![
                "A8 0101 -> 0102".to_string(),
                "B1 absent -> 0100".to_string()
            ]
        );
        assert!(changed_tlvs(&a, &a).is_empty());
    }

    #[test]
    fn table_and_dump() {
        let rows = vec![Row {
            step: "screen-timeout".into(),
            write: "5min".into(),
            ack: "00".into(),
            tlv: "A8".into(),
            before: "1".into(),
            after: "2".into(),
            result: "ok",
        }];
        let t = table(&rows);
        let lines: Vec<&str> = t.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with("STEP"));
        assert!(lines[1].starts_with("screen-timeout  5min"));
        assert!(lines[1].ends_with("ok"));
        let tlvs: Vec<Tlv> = (0..20)
            .map(|i| Tlv::new(0xA0 + i, vec![1, 2, 3, 4]))
            .collect();
        let d = raw_dump(&tlvs);
        assert!(d.len() > 1);
        assert!(d.iter().all(|l| l.len() <= 100));
        assert!(d[0].starts_with("A0=01020304"));
    }
}
