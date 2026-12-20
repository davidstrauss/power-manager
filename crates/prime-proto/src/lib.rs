//! Anker Prime charger BLE protocol ("ZX" / FF09 frames).
//!
//! This crate is transport-agnostic: it builds and parses frames, TLV payloads,
//! fragments, and the session ciphers, but it never touches Bluetooth. The
//! source of truth is `docs/protocol/anker-prime.md` in this repository; the
//! section numbers in the doc comments (§4.3, §5.1, ...) refer to it.
//!
//! Where the documentation marks a detail as inferred or guessed, the choice is
//! a parameter (for example [`crypto::GcmLayout`] or [`frag::FragmentLayout`])
//! rather than a hard-coded guess.

pub mod a2345;
pub mod a2687;
pub mod account;
pub mod crypto;
pub mod frag;
pub mod frame;
pub mod handshake;
pub mod models;
pub mod opcodes;
pub mod ota;
pub mod reply;
pub mod requests;
pub mod screensaver;
pub mod settings;
pub mod status;
pub mod tlv;

pub use frame::{checksum, Frame, FrameAssembler, FrameError};
pub use status::BleStatus;
