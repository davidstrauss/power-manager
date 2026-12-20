//! Firmware download with size and MD5 verification.

use std::path::{Path, PathBuf};

use futures_util::StreamExt;
use md5::{Digest, Md5};
use sha2::Sha256;
use tokio::io::AsyncWriteExt;

use crate::error::{Error, Result};
use crate::model::FirmwareImage;

/// Refuse anything bigger than this (the app streams whole images to a
/// charger MCU; real images are well under a few MiB).
pub const MAX_IMAGE_BYTES: u64 = 256 * 1024 * 1024;

/// Result of one verified download.
#[derive(Debug, Clone, serde::Serialize)]
pub struct DownloadOutcome {
    pub path: PathBuf,
    pub bytes: u64,
    pub md5: String,
    pub sha256: String,
    /// `None` if the metadata gave no MD5 to compare against.
    pub md5_ok: Option<bool>,
    pub size_ok: Option<bool>,
    /// The file was already present with the expected MD5; not re-downloaded.
    pub reused: bool,
}

/// Only HTTPS, except plain HTTP to loopback (used by tests).
pub fn check_download_url(raw: &str) -> Result<url::Url> {
    let u = url::Url::parse(raw).map_err(|e| Error::Invalid(format!("bad URL {raw:?}: {e}")))?;
    let loopback = matches!(
        u.host_str(),
        Some("127.0.0.1") | Some("localhost") | Some("[::1]")
    );
    match u.scheme() {
        "https" => {}
        "http" if loopback => {}
        s => {
            return Err(Error::Invalid(format!(
                "refusing to download over {s}: {raw} (only https is allowed)"
            )));
        }
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err(Error::Invalid(format!(
            "refusing a URL with embedded credentials: {raw}"
        )));
    }
    Ok(u)
}

fn sanitize(s: &str) -> String {
    let out: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let out = out.trim_start_matches('.').to_string();
    if out.is_empty() { "_".into() } else { out }
}

/// File name for an image: `<component>__<basename of URL>` (or
/// `<component>__<version>.bin`), restricted to a safe character set.
pub fn image_filename(img: &FirmwareImage) -> String {
    let base = img
        .url
        .as_deref()
        .and_then(|u| url::Url::parse(u).ok())
        .and_then(|u| {
            u.path_segments()
                .and_then(|mut s| s.next_back().map(str::to_string))
        })
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| format!("{}.bin", img.version.as_deref().unwrap_or("unknown")));
    format!("{}__{}", sanitize(&img.component), sanitize(&base))
}

fn io_err(path: &Path) -> impl FnOnce(std::io::Error) -> Error + '_ {
    move |source| Error::Io {
        path: path.display().to_string(),
        source,
    }
}

async fn hash_file(path: &Path) -> Result<(u64, String, String)> {
    let data = tokio::fs::read(path).await.map_err(io_err(path))?;
    Ok((
        data.len() as u64,
        hex::encode(Md5::digest(&data)),
        hex::encode(Sha256::digest(&data)),
    ))
}

/// Download `url` to `dest`, verifying size and MD5 when given. The data is
/// written to `dest.part` first and only renamed to `dest` once verified; on
/// mismatch the partial file is deleted and an [`Error::Integrity`] returned.
/// `progress(received, total)` is called as data arrives.
pub async fn download_verified(
    http: &reqwest::Client,
    url: &str,
    expected_md5: Option<&str>,
    expected_size: Option<u64>,
    dest: &Path,
    mut progress: impl FnMut(u64, Option<u64>),
) -> Result<DownloadOutcome> {
    let parsed = check_download_url(url)?;
    let expected_md5 = expected_md5.map(|m| m.trim().to_ascii_lowercase());
    if let Some(m) = &expected_md5
        && (m.len() != 32 || !m.chars().all(|c| c.is_ascii_hexdigit()))
    {
        return Err(Error::Invalid(format!(
            "metadata MD5 {m:?} is not 32 hex digits"
        )));
    }
    if let Some(s) = expected_size
        && s > MAX_IMAGE_BYTES
    {
        return Err(Error::Invalid(format!(
            "metadata size {s} exceeds the {MAX_IMAGE_BYTES}-byte limit"
        )));
    }

    // Reuse an existing verified file.
    if let Some(m) = &expected_md5
        && dest.is_file()
    {
        let (bytes, md5, sha256) = hash_file(dest).await?;
        if &md5 == m && expected_size.is_none_or(|s| s == bytes) {
            return Ok(DownloadOutcome {
                path: dest.to_path_buf(),
                bytes,
                md5,
                sha256,
                md5_ok: Some(true),
                size_ok: expected_size.map(|_| true),
                reused: true,
            });
        }
    }

    let resp = http
        .get(parsed.clone())
        .send()
        .await
        .map_err(|source| Error::Transport {
            url: url.into(),
            source,
        })?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(Error::Http {
            method: "GET".into(),
            url: url.into(),
            status: status.as_u16(),
            api: None,
            body: crate::model::truncate(&body, 1000),
        });
    }
    let total = resp.content_length().or(expected_size);
    if let Some(t) = total
        && t > MAX_IMAGE_BYTES
    {
        return Err(Error::Invalid(format!(
            "server announces {t} bytes, over the {MAX_IMAGE_BYTES}-byte limit"
        )));
    }

    let mut part = dest.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    let mut file = tokio::fs::File::create(&part)
        .await
        .map_err(io_err(&part))?;
    let mut md5 = Md5::new();
    let mut sha = Sha256::new();
    let mut received: u64 = 0;
    let mut stream = resp.bytes_stream();
    let result: Result<()> = async {
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|source| Error::Transport {
                url: url.into(),
                source,
            })?;
            received += chunk.len() as u64;
            if received > MAX_IMAGE_BYTES {
                return Err(Error::Invalid(format!(
                    "download exceeded the {MAX_IMAGE_BYTES}-byte limit"
                )));
            }
            md5.update(&chunk);
            sha.update(&chunk);
            file.write_all(&chunk).await.map_err(io_err(&part))?;
            progress(received, total);
        }
        file.flush().await.map_err(io_err(&part))?;
        file.sync_all().await.map_err(io_err(&part))?;
        Ok(())
    }
    .await;
    drop(file);
    if let Err(e) = result {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(e);
    }

    let md5_hex = hex::encode(md5.finalize());
    let sha_hex = hex::encode(sha.finalize());
    let size_ok = expected_size.map(|s| s == received);
    let md5_ok = expected_md5.as_ref().map(|m| *m == md5_hex);
    if size_ok == Some(false) || md5_ok == Some(false) {
        let _ = tokio::fs::remove_file(&part).await;
        let mut detail = Vec::new();
        if size_ok == Some(false) {
            detail.push(format!(
                "size {received} != expected {}",
                expected_size.unwrap_or_default()
            ));
        }
        if md5_ok == Some(false) {
            detail.push(format!(
                "md5 {md5_hex} != expected {}",
                expected_md5.unwrap_or_default()
            ));
        }
        return Err(Error::Integrity {
            url: url.into(),
            detail: detail.join("; "),
        });
    }
    tokio::fs::rename(&part, dest).await.map_err(io_err(dest))?;
    Ok(DownloadOutcome {
        path: dest.to_path_buf(),
        bytes: received,
        md5: md5_hex,
        sha256: sha_hex,
        md5_ok,
        size_ok,
        reused: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpListener;

    /// Minimal one-shot HTTP/1.1 server returning `body`.
    async fn serve(body: Vec<u8>) -> String {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = l.accept().await else {
                    return;
                };
                let body = body.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let _ = s.read(&mut buf).await;
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = s.write_all(head.as_bytes()).await;
                    let _ = s.write_all(&body).await;
                });
            }
        });
        format!("http://127.0.0.1:{}/ota/A2687_MCU_V1.bin", addr.port())
    }

    fn body() -> Vec<u8> {
        (0..100_000u32).map(|i| (i % 251) as u8).collect()
    }

    #[tokio::test]
    async fn verified_download() {
        let b = body();
        let md5 = hex::encode(Md5::digest(&b));
        let url = serve(b.clone()).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("fw.bin");
        let http = reqwest::Client::new();
        let mut calls = 0;
        let out = download_verified(
            &http,
            &url,
            Some(&md5),
            Some(b.len() as u64),
            &dest,
            |_, _| calls += 1,
        )
        .await
        .unwrap();
        assert_eq!(out.md5_ok, Some(true));
        assert_eq!(out.size_ok, Some(true));
        assert!(!out.reused);
        assert!(calls > 0);
        assert_eq!(std::fs::read(&dest).unwrap(), b);
        // Second run reuses the verified file.
        let out = download_verified(&http, &url, Some(&md5), None, &dest, |_, _| {})
            .await
            .unwrap();
        assert!(out.reused);
    }

    #[tokio::test]
    async fn md5_mismatch_deletes() {
        let url = serve(body()).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("fw.bin");
        let http = reqwest::Client::new();
        let e = download_verified(
            &http,
            &url,
            Some("00000000000000000000000000000000"),
            None,
            &dest,
            |_, _| {},
        )
        .await
        .unwrap_err();
        assert!(matches!(e, Error::Integrity { .. }), "{e}");
        assert!(!dest.exists());
        assert!(!dir.path().join("fw.bin.part").exists());
    }

    #[tokio::test]
    async fn size_mismatch() {
        let url = serve(body()).await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("fw.bin");
        let e = download_verified(
            &reqwest::Client::new(),
            &url,
            None,
            Some(5),
            &dest,
            |_, _| {},
        )
        .await
        .unwrap_err();
        assert!(e.to_string().contains("size 100000 != expected 5"), "{e}");
    }

    #[test]
    fn url_policy() {
        assert!(check_download_url("https://cdn.example.com/a.bin").is_ok());
        assert!(check_download_url("http://cdn.example.com/a.bin").is_err());
        assert!(check_download_url("ftp://x/a").is_err());
        assert!(check_download_url("https://u:p@cdn.example.com/a.bin").is_err());
        assert!(check_download_url("http://127.0.0.1:8/a").is_ok());
    }

    #[test]
    fn filenames() {
        let mut img = FirmwareImage {
            component: "A2687_mcu".into(),
            source: "children[0]".into(),
            version: Some("v1.3".into()),
            url: Some("https://x/ota/2026/A2687_MCU_V1.3.0.0.bin?sig=1".into()),
            size: None,
            md5: None,
            need_update: None,
            forced: None,
            change_log: None,
            current_version: None,
        };
        assert_eq!(image_filename(&img), "A2687_mcu__A2687_MCU_V1.3.0.0.bin");
        img.url = Some("https://x/".into());
        img.component = "../evil/".into();
        assert_eq!(image_filename(&img), "_evil___v1.3.bin");
    }
}
