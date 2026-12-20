//! Read-only client for Anker's `ankerpower-api` cloud, as used by the Anker
//! app for its Prime chargers: log in (or act as the app's guest mode), list
//! the account's devices, ask for the firmware offered to a device, and
//! download the images with size and MD5 verification.
//!
//! Nothing here talks Bluetooth or flashes anything. The API is described in
//! `docs/protocol/anker-prime.md` (§7.2–7.3, §8); thomluther/anker-solix-api (MIT)
//! was the reference for the login encryption and endpoint
//! shapes.

pub mod client;
pub mod crypto;
pub mod download;
pub mod error;
pub mod model;
pub mod redact;
pub mod region;
pub mod request;

pub use client::{AnkerClient, ApiResponse};
pub use download::{DownloadOutcome, download_verified, image_filename};
pub use error::{ApiError, Error, Result};
pub use model::{Device, FirmwareImage, LoginInfo, OtaUpdate};
pub use region::Region;
pub use request::{Auth, ClientInfo, Credentials, DEFAULT_OTA_VERSION, OtaCheckParams};
