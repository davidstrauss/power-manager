//! Reading device replies: decrypting the payload, the leading status byte,
//! and the TLV list behind it.
//!
//! Reply payloads start with a status byte (§12: `00 A1 01 31 ...` = success,
//! `09 A1 02 1E 00` = needAuthentication), followed by TLVs. Pushes (`03 00`)
//! have no status byte. The status can also arrive as TLV
//! `A0`.

use crate::crypto::Cipher;
use crate::frame::Frame;
use crate::status::BleStatus;
use crate::tlv::{parse_tlvs, tlv_start, Tlv};

/// Status of a reply payload: a leading status byte or a TLV `A0`.
pub fn status(plain: &[u8]) -> Option<BleStatus> {
    if let Some(&first) = plain.first() {
        if first < 0xA0 && (plain.len() == 1 || tlv_start(plain) == Some(1)) {
            return Some(BleStatus::from_wire(first));
        }
    }
    let start = tlv_start(plain)?;
    let tlvs = parse_tlvs(&plain[start..]).ok()?;
    tlvs.iter()
        .find(|t| t.tag == 0xA0 && t.value.len() == 1)
        .map(|t| BleStatus::from_wire(t.value[0]))
}

/// The TLVs of a reply or push payload, skipping a status byte or prefix.
pub fn tlvs(plain: &[u8]) -> Option<Vec<Tlv>> {
    let start = tlv_start(plain)?;
    parse_tlvs(&plain[start..]).ok()
}

/// Decrypt a frame's payload with the first cipher that authenticates it.
/// A plaintext frame is returned as is. Some firmware puts one extra byte
/// before the ciphertext of multi-part reports (§11), so each cipher is also
/// tried on `payload[1..]`.
pub fn open(frame: &Frame, ciphers: &[&Cipher]) -> Option<Vec<u8>> {
    if !frame.is_encrypted() {
        return Some(frame.payload.clone());
    }
    let usable = || ciphers.iter().filter(|c| !c.is_plain());
    usable()
        .find_map(|c| c.decrypt(&frame.payload).ok())
        .or_else(|| {
            if frame.payload.len() < 2 {
                return None;
            }
            usable().find_map(|c| c.decrypt(&frame.payload[1..]).ok())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::GcmLayout;

    #[test]
    fn status_detection() {
        assert_eq!(status(&[0x00, 0xA1, 0x01, 0x31]), Some(BleStatus::Success));
        assert_eq!(
            status(&[0x04, 0xA1, 0x01, 0x31]),
            Some(BleStatus::ParameterVerifyFailed)
        );
        assert_eq!(status(&[0x02]), Some(BleStatus::AccountVerifyFailed));
        assert_eq!(
            status(&[0xA0, 0x01, 0x02, 0xA1, 0x00]),
            Some(BleStatus::AccountVerifyFailed)
        );
        assert_eq!(status(&[0xA1, 0x01, 0x31]), None);
        // §12: the non-owner refusal of 00 27.
        assert_eq!(
            status(&[0x09, 0xA1, 0x02, 0x1E, 0x00]),
            Some(BleStatus::NeedAuthentication)
        );
    }

    #[test]
    fn tlvs_skip_status() {
        let t = tlvs(&[0x00, 0xA1, 0x01, 0x31, 0xA9, 0x02, 0x01, 0x50]).unwrap();
        assert_eq!(t.len(), 2);
        assert_eq!(t[1].tag, 0xA9);
        assert_eq!(tlvs(&[0x05]), None);
    }

    #[test]
    fn open_tries_ciphers_and_prefix() {
        let a = Cipher::secure_initial(GcmLayout::NonceAad);
        let b = Cipher::gcm_from_shared(&[7; 32], GcmLayout::NonceAad);
        let plain = vec![0xA1, 0x01, 0x31];
        let mut f = Frame::request(0x0F, 0x0300, b.encrypt(&plain), true);
        assert_eq!(open(&f, &[&a, &b]), Some(plain.clone()));
        assert_eq!(open(&f, &[&a]), None);
        f.payload.insert(0, 0x12);
        assert_eq!(open(&f, &[&a, &b]), Some(plain.clone()));
        let p = Frame::request(0x0F, 0x0300, plain.clone(), false);
        assert_eq!(open(&p, &[]), Some(plain));
    }
}
