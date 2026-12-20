//! The firmware directory and the checks before a flash (protocol doc
//! §7.4), shared by `prime-ctl ota` and the app.
//!
//! 1. [`load`] reads a directory as `anker-fw download` (or the app) leaves
//!    it, and hashes every image again (size and MD5 against the cloud's
//!    metadata) before anything else happens.
//! 2. [`check`] compares it with what the charger reports: the manifest's
//!    serial must be the connected charger's, the image must name the A2687,
//!    and its version must be newer than the charger's (unless the policy
//!    allows otherwise; the app never does).

use prime_proto::ota::{self, ImageKind, VerifiedImage};
use serde_json::Value;
use std::cmp::Ordering;
use std::path::{Path, PathBuf};

/// Largest manifest accepted.
const MAX_MANIFEST: u64 = 1 << 20;
/// The only model flashed.
pub const MODEL: &str = "A2687";

/// One image of the manifest, verified and classified.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub component: String,
    pub source: String,
    pub version: Option<String>,
    pub file: PathBuf,
    pub image: VerifiedImage,
    /// The whole package (`lastPackage`) taken as the MCU image because the
    /// cloud listed no per-chip MCU image (a guess).
    pub whole_package: bool,
    /// The component or file name names the A2687.
    pub names_model: bool,
}

/// What `anker-fw download` left in a directory.
#[derive(Debug, Clone)]
pub struct FirmwareDir {
    pub dir: PathBuf,
    pub device_sn: String,
    pub downloaded_at: Option<String>,
    pub images: Vec<Candidate>,
    /// Images left out, with the reason.
    pub skipped: Vec<(String, String)>,
}

fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn u64_of(v: &Value, key: &str) -> Option<u64> {
    match v.get(key)? {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// How the cloud's `device_type` (`component`) maps to §7.4's two paths.
pub fn classify(component: &str) -> Option<ImageKind> {
    let c = component.to_ascii_lowercase();
    if c.contains("mcu") {
        Some(ImageKind::Mcu)
    } else if ["module", "esp32", "wifi", "ble"]
        .iter()
        .any(|k| c.contains(k))
    {
        Some(ImageKind::Module {
            module_type: component.to_string(),
        })
    } else {
        None
    }
}

/// Read a file of at most `max` bytes.
pub fn read_limited(path: &Path, max: u64) -> Result<Vec<u8>, String> {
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

/// Read `manifest.json` in `dir` and verify every image it lists against
/// the size and MD5 the cloud gave. Any image that fails is an error: a
/// directory with a bad file is not used at all.
pub fn load(dir: &Path) -> Result<FirmwareDir, String> {
    let mpath = dir.join("manifest.json");
    let raw = read_limited(&mpath, MAX_MANIFEST).map_err(|e| {
        format!("cannot read the manifest: {e}\n(run `anker-fw download <SN>` and pass its output directory)")
    })?;
    let m: Value = serde_json::from_slice(&raw)
        .map_err(|e| format!("{} is not valid JSON: {e}", mpath.display()))?;
    let device_sn = str_of(&m, "device_sn")
        .ok_or_else(|| format!("{} has no device_sn", mpath.display()))?
        .to_string();
    let entries = m
        .get("images")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{} has no images list", mpath.display()))?;

    let mut out = FirmwareDir {
        dir: dir.to_path_buf(),
        device_sn,
        downloaded_at: str_of(&m, "downloaded_at").map(str::to_string),
        images: Vec::new(),
        skipped: Vec::new(),
    };
    let mut whole = Vec::new();
    for (i, e) in entries.iter().enumerate() {
        let img = e.get("image").unwrap_or(&Value::Null);
        let component = str_of(img, "component").unwrap_or("?").to_string();
        let source = str_of(img, "source").unwrap_or("?").to_string();
        let name = format!("{component} ({source})");
        if let Some(err) = str_of(e, "error") {
            out.skipped
                .push((name, format!("its download failed: {err}")));
            continue;
        }
        if img.get("need_update").and_then(Value::as_bool) == Some(false) {
            out.skipped
                .push((name, "the cloud says this chip needs no update".into()));
            continue;
        }
        let result = e
            .get("result")
            .ok_or_else(|| format!("manifest image {i} ({name}) has no download result"))?;
        if result.get("md5_ok").and_then(Value::as_bool) != Some(true) {
            return Err(format!(
                "{name}: anker-fw could not verify its MD5 at download time; it will not be flashed"
            ));
        }
        let md5 = str_of(img, "md5").ok_or_else(|| format!("{name}: no MD5 in the manifest"))?;
        if let Some(r) = str_of(result, "md5") {
            if !r.eq_ignore_ascii_case(md5) {
                return Err(format!(
                    "{name}: the manifest's MD5 values disagree ({md5} vs {r})"
                ));
            }
        }
        let size = u64_of(img, "size").ok_or_else(|| format!("{name}: no size in the manifest"))?;
        // Only the file name: the manifest's path is where anker-fw wrote it,
        // which is not where this directory is mounted now.
        let file_name = str_of(result, "path")
            .and_then(|p| Path::new(p).file_name())
            .ok_or_else(|| format!("{name}: no file path in the manifest"))?;
        let file = dir.join(file_name);
        let kind = if source == "lastPackage" {
            ImageKind::Mcu
        } else {
            classify(&component).ok_or_else(|| {
                format!(
                    "{name}: unknown chip type {component:?}; neither MCU nor module, so it is not flashed \
                     (please report the manifest)"
                )
            })?
        };
        let bytes = read_limited(&file, ota::MAX_IMAGE_LEN as u64)?;
        let image = VerifiedImage::verify(kind, bytes, md5, size)
            .map_err(|e| format!("{}: {e}", file.display()))?;
        let fname = file_name.to_string_lossy().to_ascii_uppercase();
        let c = Candidate {
            names_model: component.to_ascii_uppercase().contains(MODEL) || fname.contains(MODEL),
            component,
            source: source.clone(),
            version: str_of(img, "version").map(str::to_string),
            file,
            image,
            whole_package: source == "lastPackage",
        };
        if c.whole_package {
            whole.push(c);
        } else {
            out.images.push(c);
        }
    }
    let has_mcu = out
        .images
        .iter()
        .any(|c| matches!(c.image.kind(), ImageKind::Mcu));
    for c in whole {
        if has_mcu || !out.images.is_empty() {
            out.skipped.push((
                format!("{} ({})", c.component, c.source),
                "the per-chip images are used instead of the whole package".into(),
            ));
        } else {
            out.images.push(c);
        }
    }
    if out.images.is_empty() {
        return Err(format!(
            "{} lists no image to flash{}",
            mpath.display(),
            if out.skipped.is_empty() {
                String::new()
            } else {
                format!(
                    " ({})",
                    out.skipped
                        .iter()
                        .map(|(n, why)| format!("{n}: {why}"))
                        .collect::<Vec<_>>()
                        .join("; ")
                )
            }
        ));
    }
    Ok(out)
}

/// `"v1.6.1.0"` → `[1, 6, 1, 0]`.
pub fn parse_version(s: &str) -> Option<Vec<u32>> {
    let t = s.trim().trim_start_matches(['v', 'V']);
    let parts: Option<Vec<u32>> = t.split('.').map(|p| p.parse().ok()).collect();
    parts.filter(|p| !p.is_empty())
}

/// How `image` compares with `current`, padding the shorter with zeros.
pub fn compare_versions(image: &str, current: &str) -> Option<Ordering> {
    let (mut a, mut b) = (parse_version(image)?, parse_version(current)?);
    let n = a.len().max(b.len());
    a.resize(n, 0);
    b.resize(n, 0);
    Some(a.cmp(&b))
}

/// What the charger reported about itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChargerFacts {
    pub serial: Option<String>,
    /// Main firmware from status `A2`, e.g. "v1.6.1.0".
    pub firmware: Option<String>,
    /// Basic-info `A3`, e.g. "v0.0.5.2" (presumably the BLE module).
    pub module: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModuleChoice {
    /// Neither `--include-module` nor `--skip-module`.
    Unset,
    Include,
    Skip,
}

/// How strict [`check`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    /// Allow an image that is not newer than the charger's firmware
    /// (prime-ctl's `--allow-same-or-older`; never in the app).
    pub allow_old: bool,
    pub module: ModuleChoice,
    /// Name prime-ctl's command-line options in the messages.
    pub cli_hints: bool,
}

impl Policy {
    /// The app's: only a newer MCU image; module images are left out and
    /// nothing can be overridden.
    pub const APP: Policy = Policy {
        allow_old: false,
        module: ModuleChoice::Skip,
        cli_hints: false,
    };
}

/// The images to send and the outcome of each check. `problems` empty means
/// the plan may be flashed.
#[derive(Debug, Default)]
pub struct Checked {
    pub images: Vec<Candidate>,
    pub ok: Vec<String>,
    pub notes: Vec<String>,
    pub problems: Vec<String>,
}

pub fn check(fw: &FirmwareDir, facts: &ChargerFacts, policy: Policy) -> Checked {
    let hint = |s: &str| {
        if policy.cli_hints {
            s.to_string()
        } else {
            String::new()
        }
    };
    let mut c = Checked::default();
    match &facts.serial {
        Some(s) if s.eq_ignore_ascii_case(&fw.device_sn) => {
            c.ok.push(format!("serial {s} matches the manifest"))
        }
        Some(s) => c.problems.push(format!(
            "the manifest is for {}, but the connected charger is {s}",
            fw.device_sn
        )),
        None => c
            .problems
            .push("the charger did not report its serial number".into()),
    }
    for cand in &fw.images {
        let label = format!("{} {}", cand.image.kind(), cand.component);
        if let ImageKind::Module { .. } = cand.image.kind() {
            match policy.module {
                ModuleChoice::Skip => {
                    c.notes
                        .push(format!("{label}: left out{}", hint(" (--skip-module)")));
                    continue;
                }
                ModuleChoice::Unset => c.problems.push(format!(
                    "{label}: the update includes a module image, whose transfer (§7.4 step 2) is \
                     even less certain than the MCU's{}",
                    hint("; choose --include-module or --skip-module")
                )),
                ModuleChoice::Include => {}
            }
        }
        if cand.names_model {
            c.ok.push(format!("{label}: the image names the {MODEL}"));
        } else {
            c.problems.push(format!(
                "{label}: neither the chip type nor the file name ({}) names the {MODEL}",
                cand.file.display()
            ));
        }
        if cand.whole_package {
            c.notes.push(format!(
                "{label}: the cloud listed no per-chip MCU image, so the whole package is sent as \
                 the MCU image (a guess)"
            ));
        }
        let current = match cand.image.kind() {
            ImageKind::Mcu => facts.firmware.as_deref(),
            ImageKind::Module { .. } => facts.module.as_deref(),
        };
        let cmp = match (cand.version.as_deref(), current) {
            (Some(v), Some(cur)) => compare_versions(v, cur).map(|o| (v, cur, o)),
            _ => None,
        };
        match cmp {
            Some((v, cur, Ordering::Greater)) => {
                c.ok.push(format!("{label}: {v} is newer than the charger's {cur}"))
            }
            Some((v, cur, _)) if policy.allow_old => c.notes.push(format!(
                "{label}: {v} is not newer than the charger's {cur}; allowed by --allow-same-or-older"
            )),
            Some((v, cur, _)) => c.problems.push(format!(
                "{label}: {v} is not newer than the charger's {cur}{}",
                hint(" (--allow-same-or-older overrides)")
            )),
            None if policy.allow_old => c.notes.push(format!(
                "{label}: versions cannot be compared (image {}, charger {}); allowed by --allow-same-or-older",
                cand.version.as_deref().unwrap_or("?"),
                current.unwrap_or("?")
            )),
            None => c.problems.push(format!(
                "{label}: versions cannot be compared (image {}, charger {}){}",
                cand.version.as_deref().unwrap_or("?"),
                current.unwrap_or("?"),
                hint("; --allow-same-or-older overrides")
            )),
        }
        c.images.push(cand.clone());
    }
    if c.images.is_empty() {
        c.problems.push("no image is left to send".into());
    }
    c
}

/// The `manifest.json` entry of one image `anker-fw download` (or the app)
/// fetched: the cloud's metadata and the verified download, or the error.
pub fn manifest_entry(image: Value, result: Result<Value, String>) -> Value {
    match result {
        Ok(r) => serde_json::json!({"image": image, "result": r}),
        Err(e) => serde_json::json!({"image": image, "error": e}),
    }
}

/// A whole `manifest.json`, as [`load`] reads it.
pub fn manifest(device_sn: &str, downloaded_at: &str, tool: &str, images: Vec<Value>) -> Value {
    serde_json::json!({
        "device_sn": device_sn,
        "downloaded_at": downloaded_at,
        "tool": tool,
        "note": "MD5/size checks only confirm the transfer matched Anker's metadata; no signature was verified.",
        "images": images,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A directory written with [`manifest`] and [`manifest_entry`], as the
    /// app writes it.
    fn fwdir(images: &[(&str, &str, &str, &[u8])]) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        let mut list = Vec::new();
        for (component, source, version, bytes) in images {
            let name = format!("{component}__{version}.bin");
            std::fs::write(d.path().join(&name), bytes).unwrap();
            let md5 = ota::md5_hex(bytes);
            list.push(manifest_entry(
                json!({
                    "component": component, "source": source, "version": version,
                    "size": bytes.len(), "md5": md5, "need_update": true,
                }),
                Ok(json!({
                    "path": d.path().join(&name), "bytes": bytes.len(), "md5": md5,
                    "md5_ok": true, "size_ok": true, "reused": false,
                })),
            ));
        }
        let m = manifest("AQLDJW61G20701274", "2026-12-20T00:00:00Z", "test", list);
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

    /// The app's policy: no override and no command-line options named,
    /// module images left out.
    #[test]
    fn app_policy_refuses_without_naming_options() {
        let d = fwdir(&[
            ("A2687_mcu", "children[0]", "v1.6.1.0", &[1, 2]),
            ("A2687_module", "children[1]", "v0.0.6.0", &[3, 4]),
        ]);
        let fw = load(d.path()).unwrap();
        let c = check(&fw, &facts("v1.6.1.0"), Policy::APP);
        assert_eq!(c.problems.len(), 1, "{:?}", c.problems);
        assert!(c.problems[0].contains("not newer"));
        assert!(c.problems.iter().chain(&c.notes).all(|p| !p.contains("--")));
        assert_eq!(c.images.len(), 1, "the module image is left out");
        let c = check(&fw, &facts("v1.6.0.0"), Policy::APP);
        assert!(c.problems.is_empty(), "{:?}", c.problems);
    }

    #[test]
    fn app_policy_refuses_another_charger_or_model() {
        let d = fwdir(&[("mcu", "children[0]", "v9", &[1, 2])]);
        let fw = load(d.path()).unwrap();
        let mut other = facts("v1.0.0.0");
        other.serial = Some("AQLDJW00000000000".into());
        let c = check(&fw, &other, Policy::APP);
        assert!(c.problems.iter().any(|p| p.contains("manifest is for")));
        assert!(c.problems.iter().any(|p| p.contains("names the A2687")));
    }
}
