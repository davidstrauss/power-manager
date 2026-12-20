//! prime-probe: a read-only BLE handshake probe for Anker Prime chargers.
//!
//! See tools/prime-probe/README.md for how to run it, and
//! docs/protocol/anker-prime.md for the protocol.

mod ble;
mod decode;
mod probe;
mod safety;
mod scan;
mod state;

use clap::{Parser, Subcommand, ValueEnum};
use std::process::ExitCode;

#[derive(Parser, Debug)]
#[command(
    name = "prime-probe",
    version,
    about = "Read-only BLE handshake probe for Anker Prime chargers"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// List nearby devices advertising service 0xFF09 or 0x2215 (raw advert data in hex).
    Scan(ScanArgs),
    /// Connect to a charger and run the handshake, printing every frame.
    Probe(ProbeArgs),
    /// Print the opcodes this tool is able to send, and nothing else.
    Allowlist,
}

#[derive(clap::Args, Debug)]
pub struct ScanArgs {
    /// Scan duration in seconds.
    #[arg(long, default_value_t = 10)]
    pub duration: u64,
    /// Show every BLE device, not only FF09/2215 ones.
    #[arg(long)]
    pub all: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Scheme {
    /// Try `secure` first; if the charger ignores it, fall back to the
    /// plaintext handshake and pick aes/ecdh/secure from its flags (§4.2).
    Auto,
    /// A2687 flow: every frame AES-GCM with the fixed key, ECDH, then GCM session.
    Secure,
    /// Plaintext handshake, ECDH, then AES-128-CBC (key s[0..16], IV s[16..32]).
    Ecdh,
    /// Plaintext handshake, AES V1: key = userId[0..16], IV = serial[0..16], then 00 22.
    Aes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, ValueEnum)]
pub enum Step {
    /// 00 01
    Connect,
    /// 00 03
    Negotiate,
    /// 00 29
    Info,
    /// 00 05
    Setcap,
    /// 00 21 (or AES V1 key setup)
    Keyx,
    /// 00 22
    Session,
    /// 00 27
    Auth,
    /// 00 23 (only with --try-bind)
    Bind,
    /// 02 00 / 02 0A (only with --try-status)
    Status,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum GcmOrder {
    /// nonce = 12 session bytes, AAD = 16-byte constant (public A2687 work).
    NonceAad,
    /// nonce = 16-byte constant, AAD = 12 session bytes.
    Swapped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum FragLayout {
    /// marker = (index << 4) | total
    IndexTotal,
    /// marker = (total << 4) | index
    TotalIndex,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum WriteMode {
    /// Write without response (public A2687 work); falls back to request if
    /// the characteristic lacks the flag or a frame exceeds the MTU.
    Command,
    /// Write with response.
    Request,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum StatusBodyArg {
    /// A1 01 21, FE 04 <ts> (public A2687 work)
    Public,
    /// A1 01 21, F0 = u32 1, FE 05 03 <ts> (older handshake form)
    Doc,
}

#[derive(clap::Args, Debug)]
pub struct ProbeArgs {
    /// Charger Bluetooth address, e.g. 7C:E9:13:77:C3:64 (from `scan`).
    pub mac: String,

    /// ID sent in A2 of 00 27 (and 00 01/03/29/05 in the plaintext flows).
    /// For a session that persists, use YOUR Anker account ID (40 hex chars,
    /// see README). Default: a random 40-hex ID saved under
    /// $XDG_STATE_HOME/prime-probe and reused.
    #[arg(long, env = "ANKER_USER_ID")]
    pub user_id: Option<String>,

    /// Key-exchange scheme.
    #[arg(long, value_enum, default_value_t = Scheme::Auto)]
    pub scheme: Scheme,

    /// Stop after this step (inclusive).
    #[arg(long, value_enum)]
    pub stop_after: Option<Step>,

    /// Seconds to wait for each reply.
    #[arg(long, default_value_t = 6)]
    pub timeout: u64,

    /// Seconds to wait for discovery + connection.
    #[arg(long, default_value_t = 25)]
    pub connect_timeout: u64,

    /// Also send 00 23 bind. Off by default: binding may change who the
    /// charger considers its owner.
    #[arg(long)]
    pub try_bind: bool,

    /// A3 string of 00 23 bind (region or user name; inferred).
    #[arg(long, default_value = "US")]
    pub bind_a3: String,

    /// After the handshake send the read-only status polls 02 00 and 02 0A and
    /// listen for pushes.
    #[arg(long)]
    pub try_status: bool,

    /// Seconds to keep listening for pushes after --try-status.
    #[arg(long, default_value_t = 10)]
    pub listen: u64,

    /// Function type (frame byte 6) of the status polls: 15 per public A2687
    /// work, 1 per the A2345 code.
    #[arg(long, default_value_t = 15)]
    pub status_function: u8,

    /// Body of the 02 00 poll.
    #[arg(long, value_enum, default_value_t = StatusBodyArg::Public)]
    pub status_body: StatusBodyArg,

    /// Which buffer is the GCM nonce vs the AAD (doc: inferred).
    #[arg(long, value_enum, default_value_t = GcmOrder::NonceAad)]
    pub gcm_order: GcmOrder,

    /// Nibble order of the fragment marker byte (doc: inferred).
    #[arg(long, value_enum, default_value_t = FragLayout::IndexTotal)]
    pub frag_layout: FragLayout,

    /// GATT write type.
    #[arg(long, value_enum, default_value_t = WriteMode::Command)]
    pub write_mode: WriteMode,

    /// A5 (authenticationType) of 00 05 in the plaintext flows. 0x40 in the
    /// published legacy A2687 capture.
    #[arg(long, default_value = "0x40", value_parser = parse_u8)]
    pub auth_type: u8,

    /// AES V1: zero-pad a user ID / serial shorter than 16 bytes instead of failing.
    #[arg(long)]
    pub aes_zero_pad: bool,

    /// AES V1: A5 time-zone string of 00 22.
    #[arg(long, default_value = "GMT+00:00")]
    pub aes_timezone: String,
}

fn parse_u8(s: &str) -> Result<u8, String> {
    let r = if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u8::from_str_radix(h, 16)
    } else {
        s.parse()
    };
    r.map_err(|e| e.to_string())
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Scan(a) => match scan::run(a).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("scan failed: {e}");
                ble::hint(&e);
                ExitCode::from(2)
            }
        },
        Cmd::Probe(a) => probe::run(a).await,
        Cmd::Allowlist => {
            println!("prime-probe can send only these opcodes (enforced in code):");
            for (op, why) in safety::ALLOWED_OPCODES {
                println!("  {:02X} {:02X}  {}", op >> 8, op & 0xFF, why);
            }
            ExitCode::SUCCESS
        }
    }
}
