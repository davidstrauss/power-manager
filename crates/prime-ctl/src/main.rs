//! prime-ctl: a minimal control CLI for the Anker A2687 (160W Prime Charger).
//!
//! `status` prints one decoded snapshot; `brightness`, `port`,
//! `charging-mode`, `screen-timeout`, `orientation` and `auto-rotate` write
//! one setting and read it back; `power-cap` is an experimental custom
//! profile write; `selftest` tries every new write and restores it.
//! `guest-id` and `bind` support the experimental guest mode. `ota` is the
//! firmware update (dry run by default; untested on hardware).
//! `screensaver` uploads and selects custom screensaver pictures
//! (experimental; untested on hardware). See tools/prime-ctl/README.md.

mod guest;
mod model_check;
mod ota;
mod safety;
mod screensaver;
mod selftest;

use clap::{Parser, Subcommand, ValueEnum};
use model_check::Decision;
use prime_ble::{ConnectOptions, Incoming, Session};
use prime_proto::a2687::{self, PORT_NAMES};
use prime_proto::account::{self, GuestIdSource};
use prime_proto::frame::{FUNCTION_SESSION, FUNCTION_TELEMETRY};
use prime_proto::models::identify_device;
use prime_proto::opcodes::{BIND, BIND_SUCCESS, GET_ALL_INFO, SET_BRIGHTNESS};
use prime_proto::requests::{self, Brightness, StatusBody};
use prime_proto::screensaver::picture::Fit;
use prime_proto::settings::{
    ChargingMode, Choice, CustomPower, Orientation, Port, ScreenOffTime, Write,
};
use prime_proto::tlv::Tlv;
use safety::Kind;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Parser, Debug)]
#[command(
    name = "prime-ctl",
    version,
    about = "Status and settings for the Anker A2687 160W Prime Charger"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(clap::Args, Debug)]
struct Target {
    /// Charger Bluetooth address, e.g. 7C:E9:13:77:C3:64.
    mac: String,
    /// The Anker account ID the charger is bound to (40 hex characters).
    #[arg(long, env = "ANKER_USER_ID", required_unless_present = "guest")]
    user_id: Option<String>,
    /// Use the saved guest ID (see `guest-id`) instead of --user-id.
    #[arg(long, conflicts_with = "user_id")]
    guest: bool,
    /// Print every frame sent and received.
    #[arg(long, short)]
    verbose: bool,
    /// Treat a charger whose model cannot be identified (an unknown serial
    /// prefix) as an A2687. Never overrides a charger identified as another
    /// model.
    #[arg(long)]
    assume_a2687: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum BindMethod {
    /// `02 0A` bind success, as the official app sends it.
    BindSuccess,
    /// `00 23` bind user, an older handshake step (not used by any
    /// known A2687 implementation).
    Legacy0023,
    /// `00 23`, then `02 0A`.
    Both,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum OnOff {
    On,
    Off,
}

impl OnOff {
    fn on(self) -> bool {
        self == OnOff::On
    }
}

fn choice<T: Choice>(s: &str) -> Result<T, String> {
    T::parse_key(s)
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Connect, print one decoded status snapshot, disconnect.
    Status(Target),
    /// Set the screen brightness (0-100), then read the status back.
    Brightness {
        #[command(flatten)]
        target: Target,
        /// Brightness in percent, 0-100.
        percent: Brightness,
    },
    /// Switch a port's output on or off (02 07), then read AC-AE back.
    Port {
        #[command(flatten)]
        target: Target,
        /// C1, C2 or C3.
        port: Port,
        state: OnOff,
        /// Allow switching off a port that is delivering power.
        #[arg(long)]
        allow_active: bool,
    },
    /// Set the charging mode (02 06): ai or standard. Read back from AA.
    ChargingMode {
        #[command(flatten)]
        target: Target,
        #[arg(value_parser = choice::<ChargingMode>)]
        mode: ChargingMode,
    },
    /// Set the screen-off time (02 03): 30s, 1min, 5min, 30min or 12h. Read back from A8.
    ScreenTimeout {
        #[command(flatten)]
        target: Target,
        #[arg(value_parser = choice::<ScreenOffTime>)]
        time: ScreenOffTime,
    },
    /// Set the screen orientation (02 0B): up, left, down or right. Read back from AF.
    Orientation {
        #[command(flatten)]
        target: Target,
        #[arg(value_parser = choice::<Orientation>)]
        direction: Orientation,
    },
    /// Switch automatic screen rotation on or off (02 0D). Read back from B2.
    AutoRotate {
        #[command(flatten)]
        target: Target,
        state: OnOff,
    },
    /// EXPERIMENTAL: a custom charging profile with per-port caps (02 06),
    /// the only known way to cap output. The previous mode comes back after
    /// --restore-after seconds.
    PowerCap {
        #[command(flatten)]
        target: Target,
        /// Watts for C1 (0 = off, else 15-140).
        #[arg(long)]
        c1: u8,
        #[arg(long)]
        c2: u8,
        #[arg(long)]
        c3: u8,
        /// The A2 value for "custom" (sources disagree: 2 or 4).
        #[arg(long, default_value_t = 2)]
        mode_value: u8,
        /// Seconds before the previous charging mode is restored (0 = keep).
        #[arg(long, default_value_t = 10)]
        restore_after: u64,
    },
    /// Try every new setting write in turn, restore each, print a table.
    /// Never switches off a port that is delivering power.
    Selftest {
        #[command(flatten)]
        target: Target,
        /// Leave out the experimental custom-profile (power cap) probe.
        #[arg(long)]
        no_power_cap: bool,
    },
    /// Print the saved guest ID, creating it on first use.
    GuestId,
    /// EXPERIMENTAL: bind a reset charger to an ID. This re-binds the charger:
    /// the Anker phone app is refused afterwards until the charger is reset
    /// and paired there again.
    Bind {
        #[command(flatten)]
        target: Target,
        /// Which bind request to send.
        #[arg(long, value_enum, default_value_t = BindMethod::BindSuccess)]
        method: BindMethod,
        /// A2 country code of `02 0A` (the app defaults to US).
        #[arg(long, default_value = "US")]
        country: String,
        /// A3 string of `00 23` (meaning inferred: region or user name).
        #[arg(long, default_value = "US")]
        a3: String,
        /// Required: confirms you understand this re-binds the charger.
        #[arg(long)]
        yes_rebind: bool,
    },
    /// Firmware update for the A2687, UNTESTED ON HARDWARE. A dry run unless
    /// --flash is given.
    #[command(long_about = OTA_ABOUT)]
    Ota {
        #[command(flatten)]
        target: Target,
        /// Directory written by `anker-fw download` (with manifest.json).
        #[arg(long, value_name = "DIR")]
        firmware: PathBuf,
        /// Check everything and print the plan; send no OTA frame (the default).
        #[arg(long, conflicts_with = "flash")]
        dry_run: bool,
        /// Really flash. Asks you to type the charger's serial number first.
        #[arg(long)]
        flash: bool,
        /// Allow an image that is not newer than the charger's firmware.
        #[arg(long)]
        allow_same_or_older: bool,
        /// Also send a module (Wi-Fi/BLE chip) image, if the download has one.
        #[arg(long, conflicts_with = "skip_module")]
        include_module: bool,
        /// Leave out a module image and send only the MCU image.
        #[arg(long)]
        skip_module: bool,
    },
    /// Custom screensaver pictures: upload, show, on/off. EXPERIMENTAL,
    /// untested on hardware.
    #[command(subcommand)]
    Screensaver(ScreensaverCmd),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum FitArg {
    /// Cut out the middle square (what the official app does).
    Crop,
    /// Keep the whole picture and fill the rest with black.
    Letterbox,
}

impl From<FitArg> for Fit {
    fn from(f: FitArg) -> Self {
        match f {
            FitArg::Crop => Fit::Crop,
            FitArg::Letterbox => Fit::Letterbox,
        }
    }
}

/// Who to connect as, for subcommands whose charger address is optional.
#[derive(clap::Args, Debug)]
struct Who {
    /// The Anker account ID the charger is bound to (40 hex characters).
    #[arg(long, env = "ANKER_USER_ID")]
    user_id: Option<String>,
    /// Use the saved guest ID (see `guest-id`) instead of --user-id.
    #[arg(long, conflicts_with = "user_id")]
    guest: bool,
    /// Print every frame sent and received.
    #[arg(long, short)]
    verbose: bool,
    /// Treat a charger whose model cannot be identified as an A2687 (see
    /// the same flag on the other subcommands).
    #[arg(long)]
    assume_a2687: bool,
}

fn parse_crc(s: &str) -> Result<u32, String> {
    let t = s.trim();
    let t = t
        .strip_prefix("0x")
        .or_else(|| t.strip_prefix("0X"))
        .unwrap_or(t);
    if t.is_empty() || t.len() > 8 {
        return Err(format!("{s:?} is not a CRC-32 (up to 8 hex digits)"));
    }
    u32::from_str_radix(t, 16).map_err(|_| format!("{s:?} is not a CRC-32 (hex)"))
}

#[derive(Subcommand, Debug)]
enum ScreensaverCmd {
    /// Convert a picture to the charger's 240x240 JPEG and upload it
    /// (02 1F, 02 20, 02 21). --dry-run converts and checks only.
    #[command(long_about = SCREENSAVER_UPLOAD_ABOUT)]
    Upload {
        /// The picture: PNG, JPEG, GIF, BMP or WebP.
        image: PathBuf,
        /// Charger Bluetooth address, e.g. 7C:E9:13:77:C3:64. Optional with
        /// --dry-run: without it nothing is sent at all.
        mac: Option<String>,
        /// How a picture that is not square is made square.
        #[arg(long, value_enum, default_value_t = FitArg::Crop)]
        fit: FitArg,
        /// Also write the converted picture here as a PNG: the JPEG that
        /// would be sent, decoded again, to check colours and orientation.
        #[arg(long, value_name = "FILE")]
        preview: Option<PathBuf>,
        /// Convert and check, upload nothing. With a MAC it connects
        /// read-only (handshake and one status read).
        #[arg(long)]
        dry_run: bool,
        /// Picture id, 1-65535 (default: from the CRC, 1000-60999).
        #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
        id: Option<u16>,
        /// Confirm the experimental upload. Needed until one upload has
        /// worked (recorded in the state directory).
        #[arg(long)]
        yes: bool,
        #[command(flatten)]
        who: Who,
    },
    /// Show a picture that is already on the charger (02 1F), by the id and
    /// CRC that `upload` printed.
    Show {
        #[command(flatten)]
        target: Target,
        /// Picture id.
        #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
        id: u16,
        /// CRC-32 of the picture's JPEG, in hex.
        #[arg(long, value_parser = parse_crc)]
        crc: u32,
    },
    /// GUESS: switch the custom screensaver on (02 22). No public A2687
    /// source uses this command; needs --yes.
    On {
        #[command(flatten)]
        target: Target,
        /// Confirm sending a command whose effect on the A2687 is unknown.
        #[arg(long)]
        yes: bool,
    },
    /// GUESS: switch the custom screensaver off (02 22). No public A2687
    /// source uses this command; needs --yes.
    Off {
        #[command(flatten)]
        target: Target,
        /// Confirm sending a command whose effect on the A2687 is unknown.
        #[arg(long)]
        yes: bool,
    },
}

const SCREENSAVER_UPLOAD_ABOUT: &str = "\
Put your own picture on the A2687's screen (protocol doc §17).

EXPERIMENTAL: not yet run on this charger. The transfer follows public
implementations, one of them tested on an A2687 with module firmware v0.0.5.2.
It writes one of the charger's four picture slots (the oldest is replaced) and
touches nothing else.

The picture (PNG, JPEG, GIF, BMP or WebP) is turned upright per its EXIF
orientation, made square (--fit crop: the middle square; --fit letterbox: the
whole picture on black), scaled to 240x240 and encoded as a baseline JPEG.
--preview FILE writes that JPEG, decoded again, as a PNG, so you can check
colours and orientation first.

  prime-ctl screensaver upload photo.jpg --dry-run --preview out.png
  prime-ctl screensaver upload photo.jpg AA:BB:CC:DD:EE:FF --user-id ID --dry-run
  prime-ctl screensaver upload photo.jpg AA:BB:CC:DD:EE:FF --user-id ID --yes

--dry-run without an address sends nothing; with one it connects read-only
(handshake and one status read) and reports the picture on screen (status E1)
and the module firmware. A real upload sends 02 1F (select), 02 20 (start)
and the 02 21 chunks, then reads status until E1 shows the new picture id.
--yes is required until one upload has worked.

Exit codes: 0 = done (the picture is on screen; dry run: it converts);
1 = refused, failed or not confirmed; 2 = setup problem (files, Bluetooth).";

const OTA_ABOUT: &str = "\
Firmware update for the Anker A2687 over Bluetooth (protocol doc §7.4).

UNTESTED ON HARDWARE. The transfer follows an unverified description; a failed
update can leave the charger unusable (bricked).

Flow:
  1. anker-fw login, anker-fw check <SN>, anker-fw download <SN>
  2. prime-ctl ota <MAC> --firmware <DIR>            (dry run, the default)
  3. prime-ctl ota <MAC> --firmware <DIR> --flash    (asks for the serial number)

Every run first hashes each image again (size and MD5 from Anker's metadata).
It refuses unless the download is for the connected charger's serial number,
the image names the A2687, and its version is newer than the charger's
(--allow-same-or-older overrides that last check).

The dry run connects with a read-only allowlist: the handshake and one status
read, then it prints the plan (images, sizes, packets, time). It does not
send the 00 89 condition check, because it is not known to be read-only.

--flash needs an interactive terminal: you type the charger's serial number
to start. Keep the charger plugged in, unplug the devices on it, and do not
close the program. Ctrl-C stops sending at once; no abort command is known,
so the charger is left to time out.

Exit codes: 0 = done (dry run: every check passed); 1 = refused, failed or
cancelled; 2 = setup problem (files, Bluetooth).";

const REPLY_TIMEOUT: Duration = Duration::from_secs(6);

fn now() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as u32)
        .unwrap_or(0)
}

/// A failure: message, exit code (1 = the charger said no, 2 = setup).
#[derive(Debug)]
struct Fail(String, u8);

impl From<prime_ble::Error> for Fail {
    fn from(e: prime_ble::Error) -> Self {
        let mut s = e.to_string();
        if let Some(h) = e.hint() {
            s.push_str("\nhint: ");
            s.push_str(h);
        }
        let code = match e {
            prime_ble::Error::Handshake(_)
            | prime_ble::Error::NoReply(_)
            | prime_ble::Error::Protocol(_) => 1,
            _ => 2,
        };
        Fail(s, code)
    }
}

fn resolve_id(t: &Target) -> Result<(String, &'static str), Fail> {
    if t.guest {
        let dir = guest::state_dir().map_err(|e| Fail(e, 2))?;
        let mut store = guest::FileStore::new(&dir);
        let (id, _) =
            account::guest_id(&mut store, &mut rand::rngs::OsRng).map_err(|e| Fail(e, 2))?;
        return Ok((id, "guest ID"));
    }
    let id = t.user_id.clone().unwrap_or_default().trim().to_string();
    if id.is_empty() || id.len() > 250 {
        return Err(Fail("--user-id is empty or too long".into(), 2));
    }
    if !account::is_account_id(&id) {
        eprintln!(
            "warning: {:?} is not 40 lowercase hex characters like an Anker account ID; sending it anyway",
            account::mask(&id)
        );
    }
    Ok((id, "account ID"))
}

fn options(verbose: bool) -> ConnectOptions {
    let mut o = ConnectOptions::default();
    if verbose {
        o.trace = Some(Arc::new(|s: &str| println!("   {s}")));
    }
    o
}

/// Connect for `kind` with its allowlist, run the handshake, then the model
/// check ([`model_check`]): a refused device gets nothing more, and the
/// session is closed before the error returns.
async fn connect(
    t: &Target,
    id: &str,
    what: &str,
    kind: Kind,
    opts: &ConnectOptions,
) -> Result<Session, Fail> {
    let addr = prime_ble::parse_address(&t.mac)
        .ok_or_else(|| Fail(format!("{:?} is not a Bluetooth address", t.mac), 2))?;
    println!("connecting to {addr} with {what} {} ...", account::mask(id));
    let verbose = opts.trace.is_some();
    let s = Session::establish(addr, id, kind.allowlist(), opts, |step| {
        if verbose {
            println!("  - {step}");
        }
    })
    .await?;
    let i = s.info();
    println!(
        "connected: serial {}, module {}, device MTU {}",
        i.serial.as_deref().unwrap_or("?"),
        i.module_version.as_deref().unwrap_or("?"),
        i.device_mtu.map(|m| m.to_string()).unwrap_or("?".into())
    );
    // The handshake's basic info carries no model code, so PN is unknown here.
    let identity = identify_device(None, i.serial.as_deref(), s.advert_name());
    println!("{}", model_check::summary(&identity));
    match model_check::decide(&identity, kind, t.assume_a2687) {
        Decision::Allow => Ok(s),
        Decision::Assumed => {
            eprintln!("{}", model_check::ASSUMED_WARNING);
            Ok(s)
        }
        Decision::Refuse(msg) => {
            s.close().await;
            Err(Fail(msg, 1))
        }
    }
}

/// One decoded status and the TLVs it came from.
struct Snapshot {
    status: a2687::Status,
    tlvs: Vec<Tlv>,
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
/// first so that a stale push is never taken for the answer.
async fn read_snapshot(s: &mut Session) -> Result<Snapshot, Fail> {
    while s.recv(Duration::ZERO).await?.is_some() {}
    let body = requests::get_all_info(StatusBody::Public, now());
    if let Some(r) = s
        .request(FUNCTION_TELEMETRY, GET_ALL_INFO, &body, REPLY_TIMEOUT)
        .await?
    {
        if let Some(snap) = snapshot_of(r) {
            return Ok(snap);
        }
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while let Some(left) = deadline.checked_duration_since(tokio::time::Instant::now()) {
        match s.recv(left).await? {
            Some(i) => {
                if let Some(snap) = snapshot_of(i) {
                    return Ok(snap);
                }
            }
            None => break,
        }
    }
    Err(Fail("no status reply or push arrived".into(), 1))
}

async fn read_status(s: &mut Session) -> Result<a2687::Status, Fail> {
    Ok(read_snapshot(s).await?.status)
}

/// Send one setting write and wait for its acknowledgement.
async fn send_write(s: &mut Session, w: &Write) -> Result<Option<Incoming>, Fail> {
    Ok(s.request(
        FUNCTION_TELEMETRY,
        w.opcode(),
        &w.body(now()),
        REPLY_TIMEOUT,
    )
    .await?)
}

fn label_of<T: Choice>(v: Option<u8>) -> String {
    match v {
        None => "-".into(),
        Some(x) => match T::from_wire(x) {
            Some(c) => format!("{} ({x})", c.key()),
            None => format!("unknown ({x})"),
        },
    }
}

fn print_status(st: &a2687::Status) {
    let fw = st
        .firmware
        .map(|f| f.to_string())
        .unwrap_or_else(|| "-".into());
    println!("  firmware        {fw}");
    match st.brightness {
        Some(b) => println!("  brightness      {b} %"),
        None => println!("  brightness      -"),
    }
    println!(
        "  screen-timeout  {}",
        label_of::<ScreenOffTime>(st.screen_off)
    );
    println!(
        "  orientation     {}",
        label_of::<Orientation>(st.orientation)
    );
    println!(
        "  auto-rotate     {}",
        match st.auto_rotate {
            Some(true) => "on",
            Some(false) => "off",
            None => "-",
        }
    );
    println!(
        "  charging-mode   {}",
        label_of::<ChargingMode>(st.charging_mode)
    );
    for (i, name) in PORT_NAMES.iter().enumerate() {
        let switch = match st.controls[i] {
            Some(c) if c.on => "on ",
            Some(_) => "off",
            None => "-  ",
        };
        match st.ports[i] {
            None => println!("  {name}  output {switch}  -"),
            Some(p) if p.active() => println!(
                "  {name}  output {switch}  active  {:.3} V  {:.3} A  {:.2} W",
                p.volts(),
                p.amps(),
                p.watts()
            ),
            Some(_) => println!("  {name}  output {switch}  idle"),
        }
    }
    if let Some(cw) = st.total_centiwatts() {
        println!("  total           {:.2} W", f64::from(cw) / 100.0);
    }
}

/// The RESULT line for a single write, and whether it counts as success.
fn result_line(
    w: &Write,
    before: Option<u8>,
    after: Option<u8>,
    ack: Option<u8>,
) -> (String, bool) {
    let tlv = w.reflecting_tlv();
    let want = w.expected();
    let show = |v: Option<u8>| v.map(|v| v.to_string()).unwrap_or_else(|| "?".into());
    if let Some(code) = ack.filter(|c| *c != 0) {
        // The A2687 answers the custom-profile write with 0x04 yet applies
        // it, so trust the status read-back over the ack.
        if after == Some(want) && before != Some(want) {
            return (
                format!(
                    "RESULT: the charger answered the {} write with status 0x{code:02X}, but {tlv} is {want}: it was applied.",
                    w.setting()
                ),
                true,
            );
        }
        return (
            format!(
                "RESULT: the charger refused the {} write with status 0x{code:02X}; {tlv} is {}.",
                w.setting(),
                show(after)
            ),
            false,
        );
    }
    match (after, before) {
        (None, _) => (
            format!("RESULT: {tlv} is missing from the status, so the write cannot be confirmed."),
            false,
        ),
        (Some(a), Some(b)) if a == want && b != want => (
            format!(
                "RESULT: {tlv} changed {b} -> {a}: the {} write works.",
                w.setting()
            ),
            true,
        ),
        (Some(a), _) if a == want => (
            format!(
                "RESULT: {tlv} is {a}, but it already was; pick a different value to see a change."
            ),
            true,
        ),
        (Some(a), b) => (
            format!(
                "RESULT: {tlv} did not change to {want} (before {}, after {a}).",
                show(b)
            ),
            false,
        ),
    }
}

/// Write one setting and confirm it from status.
async fn write_flow(s: &mut Session, w: Write) -> Result<a2687::Status, Fail> {
    let before = read_status(s).await?;
    println!(
        "{} before: {} = {}",
        w.setting(),
        w.reflecting_tlv(),
        w.observed(&before)
            .map(|v| v.to_string())
            .unwrap_or("missing".into())
    );
    println!(
        "writing {:04X} {} {} ...",
        w.opcode(),
        w.setting(),
        w.value_text()
    );
    let ack = send_write(s, &w).await?;
    println!("  {}", describe_reply(&ack));
    tokio::time::sleep(selftest::SETTLE).await;
    let after = read_status(s).await?;
    println!("status after the write:");
    print_status(&after);
    let code = ack.as_ref().and_then(|a| a.status).map(|s| s.to_wire());
    let (line, ok) = result_line(&w, w.observed(&before), w.observed(&after), code);
    if ok {
        println!("{line}");
        Ok(after)
    } else {
        Err(Fail(line, 1))
    }
}

async fn cmd_write(t: Target, w: Write, allow_active: bool) -> Result<(), Fail> {
    let (id, what) = resolve_id(&t)?;
    let mut s = connect(&t, &id, what, Kind::for_write(&w), &options(t.verbose)).await?;
    let r = async {
        if let Write::PortSwitch { port, on: false } = w {
            let st = read_status(&mut s).await?;
            if let Some(p) = st.ports[port.index()].filter(|p| p.active()) {
                if !allow_active {
                    return Err(Fail(
                        format!(
                            "{port} is delivering {:.1} W; switching it off would cut that \
                             device off. Re-run with --allow-active to do it anyway.",
                            p.watts()
                        ),
                        2,
                    ));
                }
            }
        }
        write_flow(&mut s, w).await.map(|_| ())
    }
    .await;
    s.close().await;
    r
}

async fn cmd_power_cap(t: Target, c: CustomPower, restore_after: u64) -> Result<(), Fail> {
    let (id, what) = resolve_id(&t)?;
    let w = Write::CustomPower(c);
    let mut s = connect(&t, &id, what, Kind::for_write(&w), &options(t.verbose)).await?;
    println!("EXPERIMENTAL custom-profile write (low confidence, see protocol doc §16).");
    let r = async {
        let original = read_status(&mut s)
            .await?
            .charging_mode
            .and_then(ChargingMode::from_wire);
        let applied = write_flow(&mut s, w).await;
        if restore_after > 0 {
            match original {
                Some(m) => {
                    println!(
                        "holding for {restore_after} s, then restoring charging mode {}; per-port watts each second:",
                        m.key()
                    );
                    println!("    t      C1 W     C2 W     C3 W");
                    let start = std::time::Instant::now();
                    while start.elapsed() < Duration::from_secs(restore_after) {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        match read_status(&mut s).await {
                            Ok(st) => {
                                let w = |i: usize| match st.ports[i] {
                                    Some(p) if p.active() => format!("{:8.2}", p.watts()),
                                    _ => "    idle".to_string(),
                                };
                                println!(
                                    "  {:3} s  {} {} {}",
                                    start.elapsed().as_secs(),
                                    w(0),
                                    w(1),
                                    w(2)
                                );
                            }
                            Err(Fail(e, _)) => println!("  status read failed: {e}"),
                        }
                    }
                    write_flow(&mut s, Write::ChargingMode(m)).await?;
                }
                None => println!("the previous charging mode is unknown; not restoring it."),
            }
        }
        applied.map(|_| ())
    }
    .await;
    s.close().await;
    r
}

async fn cmd_selftest(t: Target, power_probe: bool) -> Result<(), Fail> {
    let (id, what) = resolve_id(&t)?;
    let mut s = connect(&t, &id, what, Kind::Selftest, &options(t.verbose)).await?;
    let r = selftest::run(&mut s, power_probe).await;
    s.close().await;
    match r? {
        true => Ok(()),
        false => Err(Fail(String::new(), 1)),
    }
}

/// The outcome of a brightness write as read back from `A9`.
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    /// A9 now equals the requested value.
    Applied { changed: bool },
    /// A9 is something else.
    NotApplied { now: Option<u8> },
}

fn verdict(before: Option<u8>, requested: u8, after: Option<u8>) -> Verdict {
    if after == Some(requested) {
        Verdict::Applied {
            changed: before != Some(requested),
        }
    } else {
        Verdict::NotApplied { now: after }
    }
}

async fn cmd_status(t: Target) -> Result<(), Fail> {
    let (id, what) = resolve_id(&t)?;
    let mut s = connect(&t, &id, what, Kind::Status, &options(t.verbose)).await?;
    let r = read_status(&mut s).await;
    s.close().await;
    let st = r?;
    println!("status:");
    print_status(&st);
    Ok(())
}

async fn cmd_brightness(t: Target, percent: Brightness) -> Result<(), Fail> {
    let (id, what) = resolve_id(&t)?;
    let mut s = connect(&t, &id, what, Kind::Brightness, &options(t.verbose)).await?;
    let r = brightness_flow(&mut s, percent).await;
    s.close().await;
    r
}

async fn brightness_flow(s: &mut Session, percent: Brightness) -> Result<(), Fail> {
    let before = read_status(s).await?.brightness;
    println!(
        "brightness before: {}",
        before.map(|b| format!("{b} %")).unwrap_or("unknown".into())
    );
    println!("writing 02 04 brightness {} % ...", percent.percent());
    let ack = s
        .request(
            FUNCTION_TELEMETRY,
            SET_BRIGHTNESS,
            &requests::set_brightness(percent, now()),
            REPLY_TIMEOUT,
        )
        .await?;
    match &ack {
        None => println!(
            "  no 0A 04 acknowledgement within {} s",
            REPLY_TIMEOUT.as_secs()
        ),
        Some(a) => println!(
            "  acknowledgement {:02X} {:02X}, status {}",
            a.frame.opcode[0],
            a.frame.opcode[1],
            a.status
                .map(|s| s.to_string())
                .unwrap_or_else(|| "none".into())
        ),
    }
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let st = read_status(s).await?;
    println!("status after the write:");
    print_status(&st);
    match verdict(before, percent.percent(), st.brightness) {
        Verdict::Applied { changed: true } => {
            println!(
                "RESULT: A9 changed {} -> {} %: the brightness write works.",
                before.map(|b| b.to_string()).unwrap_or("?".into()),
                percent.percent()
            );
            Ok(())
        }
        Verdict::Applied { changed: false } => {
            println!(
                "RESULT: A9 is {} %, but it already was; pick a different value to see a change.",
                percent.percent()
            );
            Ok(())
        }
        Verdict::NotApplied { now } => Err(Fail(
            format!(
                "RESULT: A9 did not change to {} % (before {}, after {}).",
                percent.percent(),
                before.map(|b| b.to_string()).unwrap_or("?".into()),
                now.map(|b| b.to_string()).unwrap_or("?".into())
            ),
            1,
        )),
    }
}

fn cmd_guest_id() -> Result<(), Fail> {
    let dir = guest::state_dir().map_err(|e| Fail(e, 2))?;
    let mut store = guest::FileStore::new(&dir);
    let (id, src) =
        account::guest_id(&mut store, &mut rand::rngs::OsRng).map_err(|e| Fail(e, 2))?;
    match src {
        GuestIdSource::Created => eprintln!("created and saved {}", store.path().display()),
        GuestIdSource::Stored => eprintln!("from {}", store.path().display()),
    }
    println!("{id}");
    Ok(())
}

fn describe_reply(r: &Option<Incoming>) -> String {
    match r {
        None => "no reply".into(),
        Some(i) => format!(
            "reply {:02X} {:02X}, status {}",
            i.frame.opcode[0],
            i.frame.opcode[1],
            i.status
                .map(|s| s.to_string())
                .unwrap_or_else(|| "none".into())
        ),
    }
}

async fn cmd_bind(
    t: Target,
    method: BindMethod,
    country: String,
    a3: String,
    yes: bool,
) -> Result<(), Fail> {
    if !yes {
        return Err(Fail(
            "bind re-binds the charger to the given ID: afterwards the Anker phone app (and any \
             other ID) is refused until the charger is reset and paired again.\n\
             Reset the charger's Bluetooth first (hold its button for about 7 seconds), then \
             re-run with --yes-rebind."
                .into(),
            2,
        ));
    }
    let (id, what) = resolve_id(&t)?;
    let mut opts = options(true);
    opts.tolerate_identity_refusal = true;
    println!("EXPERIMENTAL bind (untested on hardware); every frame is printed.");
    let s = connect(&t, &id, what, Kind::Bind, &opts).await?;
    let mut s = s;
    match s.identity_status() {
        Some(st) if !st.is_success() => println!(
            "00 27 was refused with {st}; trying to bind anyway (an unbound charger may answer this way)."
        ),
        Some(st) => println!("00 27 answered {st}."),
        None => println!("00 27 got no direct reply."),
    }
    let result = async {
        if matches!(method, BindMethod::Legacy0023 | BindMethod::Both) {
            println!("sending 00 23 bind (A3 = {a3:?}) ...");
            let r = s
                .request(
                    FUNCTION_SESSION,
                    BIND,
                    &requests::bind(now(), &id, &a3),
                    REPLY_TIMEOUT,
                )
                .await?;
            println!("  00 23: {}", describe_reply(&r));
        }
        if matches!(method, BindMethod::BindSuccess | BindMethod::Both) {
            println!("sending 02 0A bind success (A2 = {country:?}) ...");
            let r = s
                .request(
                    FUNCTION_TELEMETRY,
                    BIND_SUCCESS,
                    &requests::bind_success(now(), &id, &country),
                    REPLY_TIMEOUT,
                )
                .await?;
            println!("  02 0A: {}", describe_reply(&r));
        }
        println!("listening 3 s ...");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while let Some(left) = deadline.checked_duration_since(tokio::time::Instant::now()) {
            if s.recv(left).await?.is_none() {
                break;
            }
        }
        Ok::<(), Fail>(())
    }
    .await;
    s.close().await;
    result?;

    println!();
    println!("checking: a fresh session with the same ID, then a status read ...");
    tokio::time::sleep(Duration::from_secs(3)).await;
    let mut s = connect(&t, &id, what, Kind::Status, &options(true)).await?;
    let r = read_status(&mut s).await;
    s.close().await;
    let st = r?;
    print_status(&st);
    println!("RESULT: the charger accepted this ID in a normal session; the bind holds.");
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let r = match cli.cmd {
        Cmd::Status(t) => cmd_status(t).await,
        Cmd::Brightness { target, percent } => cmd_brightness(target, percent).await,
        Cmd::Port {
            target,
            port,
            state,
            allow_active,
        } => {
            let w = Write::PortSwitch {
                port,
                on: state.on(),
            };
            cmd_write(target, w, allow_active).await
        }
        Cmd::ChargingMode { target, mode } => {
            cmd_write(target, Write::ChargingMode(mode), false).await
        }
        Cmd::ScreenTimeout { target, time } => {
            cmd_write(target, Write::ScreenOff(time), false).await
        }
        Cmd::Orientation { target, direction } => {
            cmd_write(target, Write::Orientation(direction), false).await
        }
        Cmd::AutoRotate { target, state } => {
            cmd_write(target, Write::AutoRotate(state.on()), false).await
        }
        Cmd::PowerCap {
            target,
            c1,
            c2,
            c3,
            mode_value,
            restore_after,
        } => match CustomPower::new(mode_value, [c1, c2, c3]) {
            Ok(c) => cmd_power_cap(target, c, restore_after).await,
            Err(e) => Err(Fail(e, 2)),
        },
        Cmd::Selftest {
            target,
            no_power_cap,
        } => cmd_selftest(target, !no_power_cap).await,
        Cmd::GuestId => cmd_guest_id(),
        Cmd::Bind {
            target,
            method,
            country,
            a3,
            yes_rebind,
        } => cmd_bind(target, method, country, a3, yes_rebind).await,
        Cmd::Ota {
            target,
            firmware,
            dry_run: _,
            flash,
            allow_same_or_older,
            include_module,
            skip_module,
        } => {
            ota::cmd_ota(ota::OtaArgs {
                target,
                firmware,
                flash,
                allow_old: allow_same_or_older,
                module: match (include_module, skip_module) {
                    (true, _) => ota::ModuleChoice::Include,
                    (_, true) => ota::ModuleChoice::Skip,
                    _ => ota::ModuleChoice::Unset,
                },
            })
            .await
        }
        Cmd::Screensaver(c) => match c {
            ScreensaverCmd::Upload {
                image,
                mac,
                fit,
                preview,
                dry_run,
                id,
                yes,
                who,
            } => {
                screensaver::cmd_upload(screensaver::UploadArgs {
                    image,
                    mac,
                    user_id: who.user_id,
                    guest: who.guest,
                    verbose: who.verbose,
                    assume_a2687: who.assume_a2687,
                    fit: fit.into(),
                    preview,
                    dry_run,
                    id,
                    yes,
                })
                .await
            }
            ScreensaverCmd::Show { target, id, crc } => {
                screensaver::cmd_show(target, id, crc).await
            }
            ScreensaverCmd::On { target, yes } => screensaver::cmd_switch(target, true, yes).await,
            ScreensaverCmd::Off { target, yes } => {
                screensaver::cmd_switch(target, false, yes).await
            }
        },
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(Fail(msg, code)) => {
            if !msg.is_empty() {
                eprintln!("{msg}");
            }
            ExitCode::from(code)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn verdicts() {
        assert_eq!(
            verdict(Some(80), 50, Some(50)),
            Verdict::Applied { changed: true }
        );
        assert_eq!(
            verdict(Some(50), 50, Some(50)),
            Verdict::Applied { changed: false }
        );
        assert_eq!(
            verdict(Some(80), 50, Some(80)),
            Verdict::NotApplied { now: Some(80) }
        );
        assert_eq!(verdict(None, 50, None), Verdict::NotApplied { now: None });
    }

    #[test]
    fn result_lines() {
        let w = Write::ScreenOff(ScreenOffTime::Min5);
        let (l, ok) = result_line(&w, Some(1), Some(2), Some(0));
        assert!(ok);
        assert_eq!(
            l,
            "RESULT: A8 changed 1 -> 2: the screen-timeout write works."
        );
        let (l, ok) = result_line(&w, Some(2), Some(2), None);
        assert!(ok && l.contains("already was"));
        let (l, ok) = result_line(&w, Some(1), Some(1), Some(0));
        assert!(!ok);
        assert_eq!(l, "RESULT: A8 did not change to 2 (before 1, after 1).");
        let (l, ok) = result_line(&w, Some(1), Some(1), Some(4));
        assert!(!ok && l.contains("refused") && l.contains("0x04"));
        // A non-zero ack with the value applied (the custom-profile write).
        let (l, ok) = result_line(&w, Some(1), Some(2), Some(4));
        assert!(ok && l.contains("0x04") && l.contains("applied"));
        let (l, ok) = result_line(&w, None, None, Some(0));
        assert!(!ok && l.contains("missing"));
        let p = Write::PortSwitch {
            port: Port::new(2).unwrap(),
            on: false,
        };
        let (l, ok) = result_line(&p, Some(1), Some(0), Some(0));
        assert!(ok);
        assert!(l.starts_with("RESULT: AE[1] changed 1 -> 0"));
    }

    #[test]
    fn setting_subcommands_parse() {
        let parse = |args: &[&str]| {
            let mut v = vec!["prime-ctl"];
            v.extend_from_slice(args);
            v.extend_from_slice(&["--user-id", "x"]);
            Cli::try_parse_from(v)
        };
        let m = "AA:BB:CC:DD:EE:FF";
        assert!(matches!(
            parse(&["port", m, "c2", "off"]).unwrap().cmd,
            Cmd::Port { port, state: OnOff::Off, allow_active: false, .. } if port.index() == 1
        ));
        assert!(parse(&["port", m, "C4", "off"]).is_err());
        assert!(matches!(
            parse(&["charging-mode", m, "standard"]).unwrap().cmd,
            Cmd::ChargingMode {
                mode: ChargingMode::Standard,
                ..
            }
        ));
        assert!(parse(&["charging-mode", m, "custom"]).is_err());
        assert!(matches!(
            parse(&["screen-timeout", m, "30min"]).unwrap().cmd,
            Cmd::ScreenTimeout {
                time: ScreenOffTime::Min30,
                ..
            }
        ));
        assert!(matches!(
            parse(&["orientation", m, "left"]).unwrap().cmd,
            Cmd::Orientation {
                direction: Orientation::Left,
                ..
            }
        ));
        assert!(matches!(
            parse(&["auto-rotate", m, "on"]).unwrap().cmd,
            Cmd::AutoRotate {
                state: OnOff::On,
                ..
            }
        ));
        assert!(matches!(
            parse(&["power-cap", m, "--c1", "65", "--c2", "0", "--c3", "0"])
                .unwrap()
                .cmd,
            Cmd::PowerCap {
                c1: 65,
                mode_value: 2,
                restore_after: 10,
                ..
            }
        ));
        assert!(matches!(
            parse(&["selftest", m]).unwrap().cmd,
            Cmd::Selftest {
                no_power_cap: false,
                ..
            }
        ));
    }

    #[test]
    fn ota_defaults_to_a_dry_run() {
        let parse = |extra: &[&str]| {
            let mut v = vec![
                "prime-ctl",
                "ota",
                "AA:BB:CC:DD:EE:FF",
                "--firmware",
                "/firmware",
                "--user-id",
                "x",
            ];
            v.extend_from_slice(extra);
            Cli::try_parse_from(v)
        };
        assert!(matches!(
            parse(&[]).unwrap().cmd,
            Cmd::Ota {
                flash: false,
                allow_same_or_older: false,
                include_module: false,
                skip_module: false,
                ..
            }
        ));
        assert!(matches!(
            parse(&["--dry-run"]).unwrap().cmd,
            Cmd::Ota { flash: false, .. }
        ));
        assert!(matches!(
            parse(&["--flash"]).unwrap().cmd,
            Cmd::Ota { flash: true, .. }
        ));
        assert!(parse(&["--flash", "--dry-run"]).is_err());
        assert!(parse(&["--include-module", "--skip-module"]).is_err());
        assert!(
            Cli::try_parse_from(["prime-ctl", "ota", "AA:BB:CC:DD:EE:FF", "--user-id", "x"])
                .is_err()
        );
    }

    #[test]
    fn cli_shape() {
        Cli::command().debug_assert();
        let c = Cli::try_parse_from([
            "prime-ctl",
            "brightness",
            "AA:BB:CC:DD:EE:FF",
            "50",
            "--user-id",
            "x",
        ])
        .unwrap();
        assert!(matches!(c.cmd, Cmd::Brightness { percent, .. } if percent.percent() == 50));
        assert!(Cli::try_parse_from([
            "prime-ctl",
            "brightness",
            "AA:BB:CC:DD:EE:FF",
            "101",
            "--user-id",
            "x"
        ])
        .is_err());
        let c =
            Cli::try_parse_from(["prime-ctl", "status", "AA:BB:CC:DD:EE:FF", "--guest"]).unwrap();
        assert!(matches!(
            c.cmd,
            Cmd::Status(Target {
                guest: true,
                assume_a2687: false,
                ..
            })
        ));
        let c = Cli::try_parse_from([
            "prime-ctl",
            "brightness",
            "AA:BB:CC:DD:EE:FF",
            "50",
            "--guest",
            "--assume-a2687",
        ])
        .unwrap();
        assert!(matches!(
            c.cmd,
            Cmd::Brightness {
                target: Target {
                    assume_a2687: true,
                    ..
                },
                ..
            }
        ));
        let c = Cli::try_parse_from(["prime-ctl", "bind", "AA:BB:CC:DD:EE:FF", "--guest"]).unwrap();
        assert!(matches!(
            c.cmd,
            Cmd::Bind {
                yes_rebind: false,
                method: BindMethod::BindSuccess,
                ..
            }
        ));
    }
}
