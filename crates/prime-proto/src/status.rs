//! Command status codes (§4.4).
//!
//! The wire values are not sequential: e.g. `needAuthentication` is 0x09.

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BleStatus {
    Success,
    Fail,
    AccountVerifyFailed,
    TimestampVerifyFailed,
    ParameterVerifyFailed,
    NoMoreData,
    LowPower,
    NeedAuthentication,
    PasswordWrongAuthenticationFailed,
    PasswordRetryCountExceededAuthenticationFailed,
    ScanWifiFailed,
    WifiConnectFailedForWrongPwd,
    WifiConnectFailedForOtherReason,
    WifiActivateFailedForMissIp,
    WifiActivateFailedForCommFailed,
    Crc32VerifyFailed,
    FirmwareVerifyFailed,
    /// A code with no known meaning.
    Unknown(u8),
}

impl BleStatus {
    pub fn from_wire(code: u8) -> Self {
        use BleStatus::*;
        match code {
            0x00 => Success,
            0x01 => Fail,
            0x02 => AccountVerifyFailed,
            0x03 => TimestampVerifyFailed,
            0x04 => ParameterVerifyFailed,
            0x05 => NoMoreData,
            0x06 => LowPower,
            0x09 => NeedAuthentication,
            0x0A => PasswordWrongAuthenticationFailed,
            0x0B => PasswordRetryCountExceededAuthenticationFailed,
            0x21 => ScanWifiFailed,
            0x22 => WifiConnectFailedForWrongPwd,
            0x23 => WifiConnectFailedForOtherReason,
            0x24 => WifiActivateFailedForMissIp,
            0x25 => WifiActivateFailedForCommFailed,
            0x71 => Crc32VerifyFailed,
            0x72 => FirmwareVerifyFailed,
            other => Unknown(other),
        }
    }

    pub fn to_wire(self) -> u8 {
        use BleStatus::*;
        match self {
            Success => 0x00,
            Fail => 0x01,
            AccountVerifyFailed => 0x02,
            TimestampVerifyFailed => 0x03,
            ParameterVerifyFailed => 0x04,
            NoMoreData => 0x05,
            LowPower => 0x06,
            NeedAuthentication => 0x09,
            PasswordWrongAuthenticationFailed => 0x0A,
            PasswordRetryCountExceededAuthenticationFailed => 0x0B,
            ScanWifiFailed => 0x21,
            WifiConnectFailedForWrongPwd => 0x22,
            WifiConnectFailedForOtherReason => 0x23,
            WifiActivateFailedForMissIp => 0x24,
            WifiActivateFailedForCommFailed => 0x25,
            Crc32VerifyFailed => 0x71,
            FirmwareVerifyFailed => 0x72,
            Unknown(c) => c,
        }
    }

    pub fn is_success(self) -> bool {
        self == BleStatus::Success
    }

    /// The app's name for the status.
    pub fn name(self) -> &'static str {
        use BleStatus::*;
        match self {
            Success => "success",
            Fail => "fail",
            AccountVerifyFailed => "accountVerifyFailed",
            TimestampVerifyFailed => "timestampVerifyFailed",
            ParameterVerifyFailed => "parameterVerifyFailed",
            NoMoreData => "noMoreData",
            LowPower => "lowPower",
            NeedAuthentication => "needAuthentication",
            PasswordWrongAuthenticationFailed => "passwordWrongAuthenticationFailed",
            PasswordRetryCountExceededAuthenticationFailed => {
                "passwordRetryCountExceededAuthenticationFailed"
            }
            ScanWifiFailed => "scanWifiFailed",
            WifiConnectFailedForWrongPwd => "wifiConnectFailedForWrongPwd",
            WifiConnectFailedForOtherReason => "wifiConnectFailedForOtherReason",
            WifiActivateFailedForMissIp => "wifiActivateFailedForMissIp",
            WifiActivateFailedForCommFailed => "wifiActivateFailedForCommFailed",
            Crc32VerifyFailed => "crc32VerifyFailed",
            FirmwareVerifyFailed => "fireWarmVeriryFailed",
            Unknown(_) => "unknown",
        }
    }
}

impl fmt::Display for BleStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (0x{:02X})", self.name(), self.to_wire())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_every_byte() {
        for b in 0..=255u8 {
            assert_eq!(BleStatus::from_wire(b).to_wire(), b);
        }
    }

    #[test]
    fn key_values() {
        assert_eq!(BleStatus::from_wire(2), BleStatus::AccountVerifyFailed);
        assert_eq!(BleStatus::from_wire(9), BleStatus::NeedAuthentication);
        assert_eq!(BleStatus::from_wire(0x0E), BleStatus::Unknown(0x0E));
        assert!(BleStatus::from_wire(0).is_success());
        assert_eq!(
            BleStatus::AccountVerifyFailed.to_string(),
            "accountVerifyFailed (0x02)"
        );
    }
}
