//! prime-ctl: a minimal control CLI for the Anker A2687 (160W Prime Charger).
//!
//! `status` prints one decoded snapshot; `brightness` writes the screen
//! brightness and reads it back. `guest-id` and `bind` support the
//! experimental guest mode. See tools/prime-ctl/README.md.

mod guest;
mod safety;

use clap::{Parser, Subcommand, ValueEnum};
use prime_ble::{Allowlist, ConnectOptions, Incoming, Session};
use prime_proto::a2687::{self, PORT_NAMES};
use prime_proto::account::{self, GuestIdSource};
use prime_proto::frame::{FUNCTION_SESSION, FUNCTION_TELEMETRY};
use prime_proto::opcodes::{BIND, BIND_SUCCESS, GET_ALL_INFO, SET_BRIGHTNESS};
use prime_proto::requests::{self, Brightness, StatusBody};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Parser, Debug)]
#[command(
    name = "prime-ctl",
    version,
    about = "Status and screen brightness for the Anker A2687 160W Prime Charger"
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
}

const REPLY_TIMEOUT: Duration = Duration::from_secs(6);

fn now() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as u32)
        .unwrap_or(0)
}

/// A failure: message, exit code (1 = the charger said no, 2 = setup).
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

async fn connect(
    t: &Target,
    id: &str,
    what: &str,
    allow: Allowlist,
    opts: &ConnectOptions,
) -> Result<Session, Fail> {
    let addr = prime_ble::parse_address(&t.mac)
        .ok_or_else(|| Fail(format!("{:?} is not a Bluetooth address", t.mac), 2))?;
    println!("connecting to {addr} with {what} {} ...", account::mask(id));
    let verbose = opts.trace.is_some();
    let s = Session::establish(addr, id, allow, opts, |step| {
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
    Ok(s)
}

/// Read one snapshot with `02 00`; fall back to the next push with status
/// fields if the reply does not come.
async fn read_status(s: &mut Session) -> Result<a2687::Status, Fail> {
    let body = requests::get_all_info(StatusBody::Public, now());
    if let Some(r) = s
        .request(FUNCTION_TELEMETRY, GET_ALL_INFO, &body, REPLY_TIMEOUT)
        .await?
    {
        if let Some(st) = r.a2687_status() {
            return Ok(st);
        }
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while let Some(left) = deadline.checked_duration_since(tokio::time::Instant::now()) {
        match s.recv(left).await? {
            Some(i) => {
                if let Some(st) = i.a2687_status() {
                    return Ok(st);
                }
            }
            None => break,
        }
    }
    Err(Fail("no status reply or push arrived".into(), 1))
}

fn print_status(st: &a2687::Status) {
    let fw = st
        .firmware
        .map(|f| f.to_string())
        .unwrap_or_else(|| "-".into());
    println!("  firmware    {fw}");
    match st.brightness {
        Some(b) => println!("  brightness  {b} %"),
        None => println!("  brightness  -"),
    }
    for (name, p) in PORT_NAMES.iter().zip(st.ports.iter()) {
        match p {
            None => println!("  {name}          -"),
            Some(p) if p.active() => println!(
                "  {name}          active  {:.3} V  {:.3} A  {:.2} W",
                p.volts(),
                p.amps(),
                p.watts()
            ),
            Some(_) => println!("  {name}          idle"),
        }
    }
    if let Some(cw) = st.total_centiwatts() {
        println!("  total       {:.2} W", f64::from(cw) / 100.0);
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
    let mut s = connect(&t, &id, what, safety::STATUS, &options(t.verbose)).await?;
    let r = read_status(&mut s).await;
    s.close().await;
    let st = r?;
    println!("status:");
    print_status(&st);
    Ok(())
}

async fn cmd_brightness(t: Target, percent: Brightness) -> Result<(), Fail> {
    let (id, what) = resolve_id(&t)?;
    let mut s = connect(&t, &id, what, safety::BRIGHTNESS, &options(t.verbose)).await?;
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
    let s = connect(&t, &id, what, safety::BIND_LIST, &opts).await?;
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
    let mut s = connect(&t, &id, what, safety::STATUS, &options(true)).await?;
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
        Cmd::GuestId => cmd_guest_id(),
        Cmd::Bind {
            target,
            method,
            country,
            a3,
            yes_rebind,
        } => cmd_bind(target, method, country, a3, yes_rebind).await,
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(Fail(msg, code)) => {
            eprintln!("{msg}");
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
        assert!(matches!(c.cmd, Cmd::Status(Target { guest: true, .. })));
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
