//! Firmware update and screensaver upload over a [`prime_ble::Session`],
//! shared by `prime-ctl` and the Power Manager app so that both run the
//! same checks and the same transfer driver. **Untested on hardware.**
//!
//! * [`firmware`]: the firmware directory (verified again on every load)
//!   and the checks of serial, model, and version before a flash.
//! * [`drive`]: the I/O driver for [`prime_proto::ota::Transfer`] and
//!   [`prime_proto::screensaver::Upload`], with a cancel signal.
//! * [`status`]: the status reads around a transfer.
//! * [`screensaver`]: what the status says after an upload.
//!
//! Nothing here chooses an allowlist: each caller opens the session with
//! its own list, and only for the transfer the user confirmed.

pub mod drive;
pub mod firmware;
pub mod screensaver;
pub mod status;
