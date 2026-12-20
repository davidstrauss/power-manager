//! anker-fw: sign in to your Anker account (or act as the Anker app's guest
//! mode), see which firmware Anker offers for your Prime chargers, and
//! download and verify the images.
//!
//! Read-only against Anker's servers. Never talks Bluetooth, never flashes.

mod guest;
mod report;
mod session;

use std::collections::HashSet;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anker_cloud::{
    AnkerClient, ClientInfo, DEFAULT_OTA_VERSION, Device, Error, OtaCheckParams, OtaUpdate, Region,
    download_verified, image_filename, redact,
};
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde_json::{Value, json};

use session::Session;

#[derive(Parser)]
#[command(
    name = "anker-fw",
    version,
    about = "List and download the firmware Anker offers for your Prime chargers (read-only; never flashes)"
)]
struct Cli {
    /// Print every request and response (tokens, password and e-mail are masked).
    #[arg(short, long, global = true)]
    verbose: bool,

    /// Where session.json lives [default: $XDG_STATE_HOME/anker-fw or ~/.local/state/anker-fw].
    #[arg(long, global = true, env = "ANKER_FW_STATE_DIR")]
    state_dir: Option<PathBuf>,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Sign in and save the session; prints your account ID.
    Login(LoginArgs),
    /// Show the saved session (account ID, region, token expiry).
    Status,
    /// List the devices bound to your account.
    Devices {
        /// Also print the raw JSON response.
        #[arg(long)]
        raw: bool,
    },
    /// Ask Anker which firmware it offers for a device.
    Check(CheckArgs),
    /// Download and verify every image Anker offers for a device.
    Download {
        #[command(flatten)]
        check: CheckArgs,
        /// Output directory [default: ./firmware/<SN>].
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Forget the saved session (local only).
    Logout,
}

#[derive(Args)]
struct LoginArgs {
    /// Server region [default: from --country, else com].
    #[arg(long)]
    region: Option<Region>,
    /// Account country, ISO 3166 alpha-2 (US, DE, GB, ...) [default: US for com, DE for eu].
    #[arg(long)]
    country: Option<String>,
    /// Account e-mail (prompted if omitted).
    #[arg(long, env = "ANKER_EMAIL")]
    email: Option<String>,
    /// Model-Type header: the app sends PHONE, anker-solix-api sends DESKTOP.
    #[arg(long, default_value = "DESKTOP")]
    model_type: String,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Endpoint {
    /// POST /app/ota/{sn}/ALL/update/{version} (what the app's BLE OTA page uses).
    Single,
    /// POST /app/ota/batch/check_update.
    Batch,
    /// Both, one after the other.
    Both,
}

#[derive(Args)]
struct CheckArgs {
    /// Device serial number (see `anker-fw devices`).
    sn: String,
    /// Current firmware version to report [default: from the device list, else 1.0.0.0].
    #[arg(long)]
    version: Option<String>,
    /// BLE MAC for the request body [default: from the device list].
    #[arg(long)]
    mac: Option<String>,
    /// `device_type` body field (not sent unless given).
    #[arg(long)]
    device_type: Option<String>,
    /// `sub_package` body field as JSON, e.g. 1 or true (not sent unless given).
    #[arg(long)]
    sub_package: Option<String>,
    /// Send force_version=1.
    #[arg(long)]
    force_version: bool,
    /// Which OTA endpoint(s) to query.
    #[arg(long, value_enum, default_value = "both")]
    endpoint: Endpoint,
    /// Ask without signing in, as the Anker app's guest mode does (no session needed).
    #[arg(long)]
    guest: bool,
    /// With --guest: server region [default: from --country, else com].
    #[arg(long, requires = "guest")]
    region: Option<Region>,
    /// With --guest: Country header, ISO 3166 alpha-2 [default: US for com, DE for eu].
    #[arg(long, requires = "guest")]
    country: Option<String>,
}

const EXIT_ERROR: u8 = 1;
const EXIT_INTEGRITY: u8 = 2;

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let dir = match session::state_dir(cli.state_dir.as_deref()) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(EXIT_ERROR);
        }
    };
    let r = match cli.cmd {
        Cmd::Login(a) => login(&dir, a, cli.verbose).await,
        Cmd::Status => status(&dir),
        Cmd::Devices { raw } => devices(&dir, raw, cli.verbose).await,
        Cmd::Check(a) => check(&dir, &a, cli.verbose).await.map(|_| ()),
        Cmd::Download { check, out } => download(&dir, &check, out, cli.verbose).await,
        Cmd::Logout => logout(&dir),
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(code) => ExitCode::from(code),
    }
}

type CmdResult = Result<(), u8>;

fn fail(msg: impl std::fmt::Display) -> u8 {
    eprintln!("error: {msg}");
    EXIT_ERROR
}

fn fail_api(context: &str, e: &Error) -> u8 {
    eprint!("{}", report::error(context, e));
    if matches!(e, Error::Integrity { .. }) {
        EXIT_INTEGRITY
    } else {
        EXIT_ERROR
    }
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn fmt_time(t: i64) -> String {
    chrono::DateTime::from_timestamp(t, 0)
        .map(|d| d.format("%Y-%m-%d %H:%M:%S UTC").to_string())
        .unwrap_or_else(|| t.to_string())
}

fn install_trace(client: &mut AnkerClient, verbose: bool) {
    if verbose {
        client.set_trace(Box::new(|s| eprintln!("{s}")));
    }
}

fn random_hex(n: usize) -> String {
    use rand_core::RngCore;
    let mut b = vec![0u8; n];
    rand_core::OsRng.fill_bytes(&mut b);
    hex::encode(b)
}

fn prompt_line(prompt: &str) -> Result<String, u8> {
    eprint!("{prompt}");
    let _ = std::io::stderr().flush();
    let mut s = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut s)
        .map_err(|e| fail(format!("cannot read input: {e}")))?;
    Ok(s.trim().to_string())
}

// ---------------------------------------------------------------------------

/// `--region` / `--country` with the defaults `login` documents.
fn region_and_country(
    region: Option<Region>,
    country: Option<&str>,
) -> Result<(Region, String), u8> {
    let country = country.map(str::to_ascii_uppercase);
    let region = region
        .or_else(|| country.as_deref().map(Region::for_country))
        .unwrap_or(Region::Com);
    let country = country.unwrap_or_else(|| region.default_country().to_string());
    if country.len() != 2 || !country.chars().all(|c| c.is_ascii_alphabetic()) {
        return Err(fail(format!(
            "--country {country:?} must be a 2-letter code"
        )));
    }
    Ok((region, country))
}

async fn login(dir: &Path, a: LoginArgs, verbose: bool) -> CmdResult {
    let (region, country) = region_and_country(a.region, a.country.as_deref())?;
    let email = match a.email {
        Some(e) => e,
        None => prompt_line("Anker account email: ")?,
    };
    if !email.contains('@') {
        return Err(fail("that does not look like an email address"));
    }
    let password = rpassword::prompt_password("Anker password (not echoed): ")
        .map_err(|e| fail(format!("cannot read the password: {e}")))?;
    if password.is_empty() {
        return Err(fail("empty password"));
    }

    let openudid = random_hex(16);
    let mut info = ClientInfo::new(region, &country, &openudid);
    info.model_type = a.model_type.clone();
    let mut client = AnkerClient::new(info).map_err(|e| fail_api("setup", &e))?;
    install_trace(&mut client, verbose);
    println!(
        "Logging in to {} as {} (region {region}, country {country}) ...",
        region.base_url(),
        redact::email(&email)
    );
    let (li, _resp) = client.login(&email, &password).await.map_err(|e| {
        let code = fail_api("login", &e);
        if e.api().is_none() || matches!(e.api().map(|a| a.code), Some(26108 | 26156)) {
            eprintln!(
                "  note: accounts live on one region; if you are sure of the password, try `--region {}`",
                region.other()
            );
        }
        code
    })?;
    drop(password);

    let s = Session {
        region,
        country: country.clone(),
        email: email.clone(),
        user_id: li.user_id.clone(),
        auth_token: li.auth_token.clone(),
        token_expires_at: li.token_expires_at,
        nick_name: li.nick_name.clone(),
        openudid,
        model_type: a.model_type,
        created_at: now(),
    };
    let path = session::save(dir, &s).map_err(fail)?;

    println!();
    println!("Logged in.");
    println!("  Account ID (user_id): {}", li.user_id);
    println!(
        "      -> pass this to the BLE probe as --user-id {}",
        li.user_id
    );
    if let Some(n) = &li.nick_name {
        println!("  Nickname:             {n}");
    }
    if let Some(ab) = &li.ab_code {
        println!("  Account country:      {ab}");
        if !ab.eq_ignore_ascii_case(&country) {
            println!(
                "      (differs from --country {country}; if devices are missing, log in again with --country {ab})"
            );
        }
    }
    println!(
        "  Token:                {}{}",
        redact::token(&li.auth_token),
        li.token_expires_at
            .map(|t| format!(", expires {}", fmt_time(t)))
            .unwrap_or_default()
    );
    println!("  Session saved to:     {} (mode 0600)", path.display());

    // Quick sanity check that the account has devices on this region.
    match client.devices().await {
        Ok((devs, _)) if devs.is_empty() => println!(
            "\nNo devices are bound to this account on the {region} server. If the Anker app shows your chargers, \
             try `anker-fw login --region {}`.",
            region.other()
        ),
        Ok((devs, _)) => {
            println!("\n{} device(s) on this account:", devs.len());
            print!("{}", report::devices_table(&devs));
        }
        Err(e) => eprint!(
            "{}",
            report::error("device list (login itself succeeded)", &e)
        ),
    }
    Ok(())
}

fn status(dir: &Path) -> CmdResult {
    match session::load(dir).map_err(fail)? {
        None => {
            println!(
                "Not logged in (no {}).",
                session::session_path(dir).display()
            );
            Ok(())
        }
        Some(s) => {
            println!("Session:    {}", session::session_path(dir).display());
            println!("Account ID: {}", s.user_id);
            println!("Email:      {}", redact::email(&s.email));
            println!(
                "Server:     {} (region {}, country {})",
                s.region.base_url(),
                s.region,
                s.country
            );
            println!("Token:      {}", redact::token(&s.auth_token));
            match s.token_expires_at {
                Some(t) if s.expired(now()).is_some() => {
                    println!(
                        "Expires:    {} (EXPIRED: run `anker-fw login`)",
                        fmt_time(t)
                    )
                }
                Some(t) => println!("Expires:    {}", fmt_time(t)),
                None => println!("Expires:    unknown"),
            }
            Ok(())
        }
    }
}

fn logout(dir: &Path) -> CmdResult {
    if session::remove(dir).map_err(fail)? {
        println!(
            "Removed {}. (The token is not revoked on Anker's side; it expires on its own.)",
            session::session_path(dir).display()
        );
    } else {
        println!("No saved session.");
    }
    Ok(())
}

fn client_from_session(dir: &Path, verbose: bool) -> Result<(AnkerClient, Session), u8> {
    let s = session::load(dir)
        .map_err(fail)?
        .ok_or_else(|| fail("not logged in; run `anker-fw login` first"))?;
    if let Some(t) = s.expired(now()) {
        return Err(fail(format!(
            "the saved token expired at {}; run `anker-fw login` again",
            fmt_time(t)
        )));
    }
    let mut c = AnkerClient::new(s.client_info())
        .map_err(|e| fail_api("setup", &e))?
        .with_credentials(s.credentials());
    install_trace(&mut c, verbose);
    Ok((c, s))
}

async fn devices(dir: &Path, raw: bool, verbose: bool) -> CmdResult {
    let (client, s) = client_from_session(dir, verbose)?;
    let (devs, resp) = client
        .devices()
        .await
        .map_err(|e| fail_api("device list", &e))?;
    if raw {
        println!("Raw response:\n{}\n", report::pretty_redacted(&resp.body));
    }
    if devs.is_empty() {
        println!(
            "No devices bound to account {} on the {} server. If the Anker app lists your chargers, \
             run `anker-fw login --region {}`. Rerun with --raw to see the response.",
            s.user_id,
            s.region,
            s.region.other()
        );
    } else {
        print!("{}", report::devices_table(&devs));
    }
    Ok(())
}

/// A client in the app's guest mode: reuse the saved terminal ID, or ask
/// `/passport/terminal_id` for one and save it.
async fn guest_client(dir: &Path, a: &CheckArgs, verbose: bool) -> Result<AnkerClient, u8> {
    let (region, country) = region_and_country(a.region, a.country.as_deref())?;
    let mut info = ClientInfo::new(region, &country, "");
    info.model_type = "PHONE".into(); // what the app sends
    let mut client = AnkerClient::new(info).map_err(|e| fail_api("setup", &e))?;
    install_trace(&mut client, verbose);
    let terminal_id = match guest::load(dir).map_err(fail)? {
        Some(g) => g.terminal_id,
        None => {
            println!(
                "Guest mode: asking {} for a terminal ID (POST /passport/terminal_id) ...",
                region.base_url()
            );
            let (id, _) = client
                .request_terminal_id()
                .await
                .map_err(|e| fail_api("guest terminal ID", &e))?;
            let p = guest::save(
                dir,
                &guest::Guest {
                    terminal_id: id.clone(),
                    created_at: now(),
                },
            )
            .map_err(fail)?;
            println!("  saved to {} (mode 0600)", p.display());
            id
        }
    };
    println!(
        "Guest mode on the {region} server (country {country}), terminal ID {}",
        redact::token(&terminal_id)
    );
    Ok(client.with_guest(terminal_id))
}

/// Everything `check` learned, for `download`.
struct CheckOutcome {
    sn: String,
    responses: Vec<(&'static str, Value)>,
    updates: Vec<OtaUpdate>,
    client: AnkerClient,
}

async fn check(dir: &Path, a: &CheckArgs, verbose: bool) -> Result<CheckOutcome, u8> {
    let client = if a.guest {
        guest_client(dir, a, verbose).await?
    } else {
        client_from_session(dir, verbose)?.0
    };
    let sn = a.sn.trim().to_string();

    // Fill version / MAC from the device list unless given (guests have none).
    let mut dev: Option<Device> = None;
    if !a.guest && (a.version.is_none() || a.mac.is_none()) {
        match client.devices().await {
            Ok((devs, _)) => {
                dev = devs.into_iter().find(|d| d.sn.eq_ignore_ascii_case(&sn));
                if dev.is_none() {
                    eprintln!(
                        "warning: {sn} is not in this account's device list (see `anker-fw devices`); continuing anyway"
                    );
                }
            }
            Err(e) => eprint!(
                "{}",
                report::error("device list (continuing without it)", &e)
            ),
        }
    }
    let (version, vsrc) = match (&a.version, dev.as_ref().and_then(|d| d.firmware.clone())) {
        (Some(v), _) => (v.clone(), "--version"),
        (None, Some(v)) => (v, "device list"),
        (None, None) => (DEFAULT_OTA_VERSION.to_string(), "app default"),
    };
    let mac = a
        .mac
        .clone()
        .or_else(|| dev.as_ref().and_then(|d| d.ble_mac.clone()));
    let sub_package = match &a.sub_package {
        Some(s) => Some(
            serde_json::from_str::<Value>(s)
                .map_err(|e| fail(format!("--sub-package {s:?} is not JSON: {e}")))?,
        ),
        None => None,
    };
    let params = OtaCheckParams {
        device_mac: mac.clone(),
        device_type: a.device_type.clone(),
        sub_package,
        sub_ota_way: 0,
        force_version: a.force_version,
    };
    println!(
        "Device {sn}: model {}, reporting version {version} (from {vsrc}), MAC {}",
        dev.as_ref()
            .and_then(|d| d.product_code.clone())
            .unwrap_or_else(|| "?".into()),
        mac.as_deref().unwrap_or("(none)")
    );

    let mut out = CheckOutcome {
        sn: sn.clone(),
        responses: Vec::new(),
        updates: Vec::new(),
        client,
    };
    let mut failures = 0;
    let mut attempts = 0;

    if matches!(a.endpoint, Endpoint::Single | Endpoint::Both) {
        attempts += 1;
        println!("\n== POST /app/ota/{sn}/ALL/update/{version}");
        match out.client.ota_check(&sn, &version, &params).await {
            Ok((ups, resp)) => {
                println!(
                    "HTTP {}. Raw response:\n{}",
                    resp.status,
                    report::pretty_redacted(&resp.body)
                );
                println!("\nSummary:\n{}", report::ota_summary(&ups));
                out.responses.push(("single", resp.body));
                out.updates.extend(ups);
            }
            Err(e) => {
                failures += 1;
                eprint!("{}", report::error("single-device OTA check", &e));
            }
        }
    }
    if matches!(a.endpoint, Endpoint::Batch | Endpoint::Both) {
        attempts += 1;
        println!("\n== POST /app/ota/batch/check_update");
        let ver = a.version.clone().unwrap_or_default();
        match out.client.ota_batch(&[(sn.clone(), ver)]).await {
            Ok((ups, resp)) => {
                println!(
                    "HTTP {}. Raw response:\n{}",
                    resp.status,
                    report::pretty_redacted(&resp.body)
                );
                println!("\nSummary:\n{}", report::ota_summary(&ups));
                out.responses.push(("batch", resp.body));
                out.updates.extend(ups);
            }
            Err(e) => {
                failures += 1;
                eprint!("{}", report::error("batch OTA check", &e));
            }
        }
    }
    if failures == attempts {
        if a.guest {
            eprintln!(
                "  note: if Anker no longer accepts the saved guest terminal ID, delete {} and retry",
                guest::guest_path(dir).display()
            );
        }
        return Err(EXIT_ERROR);
    }
    if a.guest
        && out
            .updates
            .iter()
            .all(|u| u.images.is_empty() && u.current_version.is_none())
    {
        println!(
            "\nNote: Anker accepted the guest request but returned an empty answer (no current version, no \
             package). In tests (December 20, 2026) guest checks for an A2687 always came back this way, even with \
             --version 1.0.0.0, so an empty guest answer does not prove the firmware is current. A signed-in \
             `anker-fw check {sn}` is the authoritative answer."
        );
    }
    Ok(out)
}

async fn download(dir: &Path, a: &CheckArgs, out: Option<PathBuf>, verbose: bool) -> CmdResult {
    let co = check(dir, a, verbose).await?;
    let out = out.unwrap_or_else(|| PathBuf::from("firmware").join(&co.sn));
    std::fs::create_dir_all(&out)
        .map_err(|e| fail(format!("cannot create {}: {e}", out.display())))?;

    for (name, body) in &co.responses {
        let p = out.join(format!("ota-{name}.json"));
        let data = serde_json::to_vec_pretty(&redact::json(body)).expect("JSON serializes");
        std::fs::write(&p, data).map_err(|e| fail(format!("cannot write {}: {e}", p.display())))?;
    }

    // Unique images by URL, in response order (single first).
    let mut seen = HashSet::new();
    let images: Vec<_> = co
        .updates
        .iter()
        .flat_map(|u| u.downloadable())
        .filter(|i| seen.insert(i.url.clone().unwrap_or_default()))
        .cloned()
        .collect();
    if images.is_empty() {
        println!(
            "\nAnker listed no downloadable images for {}. The responses are saved in {}.",
            co.sn,
            out.display()
        );
        println!(
            "Try `anker-fw check {} --version 1.0.0.0` (asks as if the device had no firmware) and send the output.",
            co.sn
        );
        return Ok(());
    }

    let client = &co.client;
    println!(
        "\nDownloading {} image(s) to {} ...",
        images.len(),
        out.display()
    );
    let mut manifest = Vec::new();
    let mut bad = 0;
    for img in &images {
        let url = img.url.as_deref().unwrap_or_default();
        let dest = out.join(image_filename(img));
        if img.md5.is_none() {
            eprintln!(
                "warning: {} has no MD5 in the metadata; it cannot be verified",
                img.component
            );
        }
        let r = download_verified(
            client.http(),
            url,
            img.md5.as_deref(),
            img.size,
            &dest,
            |_, _| {},
        )
        .await;
        match r {
            Ok(o) => {
                println!(
                    "  OK   {}  {} bytes  md5 {} ({})  sha256 {}{}",
                    o.path.display(),
                    o.bytes,
                    o.md5,
                    match o.md5_ok {
                        Some(true) => "matches",
                        _ => "UNVERIFIED",
                    },
                    o.sha256,
                    if o.reused { "  [already present]" } else { "" }
                );
                manifest.push(json!({"image": img, "result": o}));
            }
            Err(e) => {
                bad += 1;
                eprint!(
                    "{}",
                    report::error(&format!("download of {}", img.component), &e)
                );
                manifest.push(json!({"image": img, "error": e.to_string()}));
            }
        }
    }
    let mpath = out.join("manifest.json");
    let m = json!({
        "device_sn": co.sn,
        "downloaded_at": chrono::Utc::now().to_rfc3339(),
        "tool": concat!("anker-fw ", env!("CARGO_PKG_VERSION")),
        "note": "MD5/size checks only confirm the transfer matched Anker's metadata; no signature was verified.",
        "images": manifest,
    });
    std::fs::write(
        &mpath,
        serde_json::to_vec_pretty(&m).expect("JSON serializes"),
    )
    .map_err(|e| fail(format!("cannot write {}: {e}", mpath.display())))?;
    println!(
        "\n{} of {} image(s) verified; responses and manifest.json are in {}",
        images.len() - bad,
        images.len(),
        out.display()
    );
    if bad > 0 {
        return Err(EXIT_INTEGRITY);
    }
    Ok(())
}
