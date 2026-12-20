//! Session crypto (§4.3).
//!
//! * AES-128-CBC with PKCS7 padding (AES V1 and ECDH schemes).
//! * AES-128-GCM with a fixed 16-byte AAD and the 16-byte tag appended
//!   (secure ECDH scheme; also every A2687 handshake frame, per public work).
//! * P-256 ECDH: public keys travel as 64 bytes X‖Y; the shared secret is the
//!   32-byte x-coordinate, sliced without a KDF.

use aes::Aes128;
use aes_gcm::aead::consts::{U12, U16};
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::AesGcm;
use cbc::cipher::block_padding::Pkcs7;
use cbc::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use p256::elliptic_curve::rand_core::CryptoRngCore;
use p256::elliptic_curve::sec1::ToEncodedPoint;
use std::fmt;

/// Hard-coded initial key of the secure scheme.
pub const SECURE_INITIAL_KEY: [u8; 16] = [
    0xB8, 0xFF, 0x74, 0x22, 0x95, 0x5D, 0x4E, 0xB6, 0xD5, 0x54, 0xA2, 0xC4, 0x70, 0x28, 0x05, 0x59,
];
/// Hard-coded initial 12-byte nonce of the secure scheme.
pub const SECURE_INITIAL_NONCE: [u8; 12] = [
    0x6B, 0xA3, 0xE3, 0xF2, 0xF3, 0xA6, 0x0F, 0x29, 0x71, 0xCE, 0x5D, 0x1F,
];
/// Fixed 16-byte GCM additional data.
pub const GCM_AAD: [u8; 16] = [
    0x33, 0x22, 0x11, 0x00, 0x77, 0x66, 0x55, 0x44, 0xBB, 0xAA, 0x99, 0x88, 0xFF, 0xEE, 0xDD, 0xCC,
];

/// GCM tag length (appended to the ciphertext).
pub const GCM_TAG_LEN: usize = 16;

/// Which buffer is the GCM nonce and which the AAD. The doc marks this as
/// inferred; public A2687 implementations use [`GcmLayout::NonceAad`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum GcmLayout {
    /// nonce = the 12 session bytes, AAD = the 16-byte constant.
    #[default]
    NonceAad,
    /// nonce = the 16-byte constant, AAD = the 12 session bytes.
    Swapped,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CryptoError {
    /// GCM tag mismatch or wrong key.
    GcmAuth,
    /// CBC ciphertext not a multiple of 16 or bad padding.
    CbcPadding,
    /// Ciphertext shorter than the tag.
    TooShort(usize),
    /// Not a valid P-256 point.
    BadPublicKey,
    /// Key material shorter than needed (AES V1 with a short user ID/serial).
    ShortKeyMaterial { what: &'static str, len: usize },
}

impl fmt::Display for CryptoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CryptoError::GcmAuth => {
                write!(f, "AES-GCM authentication failed (wrong key/nonce/AAD)")
            }
            CryptoError::CbcPadding => {
                write!(f, "AES-CBC decrypt failed (length or PKCS7 padding)")
            }
            CryptoError::TooShort(n) => {
                write!(f, "ciphertext of {n} bytes is shorter than the GCM tag")
            }
            CryptoError::BadPublicKey => write!(f, "not a valid P-256 public key"),
            CryptoError::ShortKeyMaterial { what, len } => {
                write!(f, "{what} has only {len} bytes, 16 needed")
            }
        }
    }
}

impl std::error::Error for CryptoError {}

/// The cipher applied to frame payloads.
#[derive(Clone, PartialEq, Eq)]
pub enum Cipher {
    Plain,
    Cbc {
        key: [u8; 16],
        iv: [u8; 16],
    },
    Gcm {
        key: [u8; 16],
        nonce: [u8; 12],
        aad: [u8; 16],
        layout: GcmLayout,
    },
}

impl fmt::Debug for Cipher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.describe())
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

impl Cipher {
    /// The secure scheme's hard-coded initial GCM cipher.
    pub fn secure_initial(layout: GcmLayout) -> Self {
        Cipher::Gcm {
            key: SECURE_INITIAL_KEY,
            nonce: SECURE_INITIAL_NONCE,
            aad: GCM_AAD,
            layout,
        }
    }

    /// GCM session cipher from an ECDH shared secret: key = s[0..16),
    /// nonce = s[16..28).
    pub fn gcm_from_shared(shared: &[u8; 32], layout: GcmLayout) -> Self {
        let (key, nonce) = derive_gcm(shared);
        Cipher::Gcm {
            key,
            nonce,
            aad: GCM_AAD,
            layout,
        }
    }

    /// CBC session cipher from an ECDH shared secret: key = s[0..16),
    /// IV = s[16..32).
    pub fn cbc_from_shared(shared: &[u8; 32]) -> Self {
        let (key, iv) = derive_cbc(shared);
        Cipher::Cbc { key, iv }
    }

    pub fn is_plain(&self) -> bool {
        matches!(self, Cipher::Plain)
    }

    /// Human-readable description including key material (the probe prints
    /// it so a capture can be decrypted offline; these are ephemeral keys).
    pub fn describe(&self) -> String {
        match self {
            Cipher::Plain => "plaintext".into(),
            Cipher::Cbc { key, iv } => format!("AES-128-CBC key={} iv={}", hex(key), hex(iv)),
            Cipher::Gcm {
                key,
                nonce,
                aad,
                layout,
            } => format!(
                "AES-128-GCM key={} nonce12={} aad16={} layout={:?}",
                hex(key),
                hex(nonce),
                hex(aad),
                layout
            ),
        }
    }

    pub fn encrypt(&self, plain: &[u8]) -> Vec<u8> {
        match self {
            Cipher::Plain => plain.to_vec(),
            Cipher::Cbc { key, iv } => {
                let mut buf = vec![0u8; plain.len() + 16 - plain.len() % 16];
                buf[..plain.len()].copy_from_slice(plain);
                let enc = cbc::Encryptor::<Aes128>::new(key.into(), iv.into());
                enc.encrypt_padded_mut::<Pkcs7>(&mut buf, plain.len())
                    .expect("buffer sized for padding")
                    .to_vec()
            }
            Cipher::Gcm {
                key,
                nonce,
                aad,
                layout,
            } => match layout {
                GcmLayout::NonceAad => AesGcm::<Aes128, U12>::new(key.into())
                    .encrypt(nonce.into(), Payload { msg: plain, aad })
                    .expect("GCM encrypt cannot fail for small inputs"),
                GcmLayout::Swapped => AesGcm::<Aes128, U16>::new(key.into())
                    .encrypt(
                        aad.into(),
                        Payload {
                            msg: plain,
                            aad: nonce,
                        },
                    )
                    .expect("GCM encrypt cannot fail for small inputs"),
            },
        }
    }

    pub fn decrypt(&self, ct: &[u8]) -> Result<Vec<u8>, CryptoError> {
        match self {
            Cipher::Plain => Ok(ct.to_vec()),
            Cipher::Cbc { key, iv } => {
                if ct.is_empty() || !ct.len().is_multiple_of(16) {
                    return Err(CryptoError::CbcPadding);
                }
                let mut buf = ct.to_vec();
                let dec = cbc::Decryptor::<Aes128>::new(key.into(), iv.into());
                dec.decrypt_padded_mut::<Pkcs7>(&mut buf)
                    .map(|p| p.to_vec())
                    .map_err(|_| CryptoError::CbcPadding)
            }
            Cipher::Gcm {
                key,
                nonce,
                aad,
                layout,
            } => {
                if ct.len() < GCM_TAG_LEN {
                    return Err(CryptoError::TooShort(ct.len()));
                }
                match layout {
                    GcmLayout::NonceAad => AesGcm::<Aes128, U12>::new(key.into())
                        .decrypt(nonce.into(), Payload { msg: ct, aad })
                        .map_err(|_| CryptoError::GcmAuth),
                    GcmLayout::Swapped => AesGcm::<Aes128, U16>::new(key.into())
                        .decrypt(
                            aad.into(),
                            Payload {
                                msg: ct,
                                aad: nonce,
                            },
                        )
                        .map_err(|_| CryptoError::GcmAuth),
                }
            }
        }
    }
}

/// `(key, iv)` = `(s[0..16), s[16..32))`.
pub fn derive_cbc(shared: &[u8; 32]) -> ([u8; 16], [u8; 16]) {
    let mut key = [0u8; 16];
    let mut iv = [0u8; 16];
    key.copy_from_slice(&shared[..16]);
    iv.copy_from_slice(&shared[16..32]);
    (key, iv)
}

/// `(key, nonce)` = `(s[0..16), s[16..28))`.
pub fn derive_gcm(shared: &[u8; 32]) -> ([u8; 16], [u8; 12]) {
    let mut key = [0u8; 16];
    let mut nonce = [0u8; 12];
    key.copy_from_slice(&shared[..16]);
    nonce.copy_from_slice(&shared[16..28]);
    (key, nonce)
}

/// What to do when AES V1 key material is shorter than 16 bytes (open
/// question §10.1: the behaviour is unknown).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ShortKeyPolicy {
    #[default]
    Error,
    ZeroPad,
}

fn first16(what: &'static str, b: &[u8], policy: ShortKeyPolicy) -> Result<[u8; 16], CryptoError> {
    if b.len() < 16 && policy == ShortKeyPolicy::Error {
        return Err(CryptoError::ShortKeyMaterial { what, len: b.len() });
    }
    let mut out = [0u8; 16];
    let n = b.len().min(16);
    out[..n].copy_from_slice(&b[..n]);
    Ok(out)
}

/// AES V1 initial cipher: key = first 16 UTF-8 bytes of the user ID,
/// IV = first 16 bytes of the device serial (TLV A4 of `00 29`).
pub fn aes_v1_initial(
    user_id: &str,
    serial: &[u8],
    policy: ShortKeyPolicy,
) -> Result<Cipher, CryptoError> {
    Ok(Cipher::Cbc {
        key: first16("user ID", user_id.as_bytes(), policy)?,
        iv: first16("serial number", serial, policy)?,
    })
}

/// AES V1 session cipher: the key the device returned in `00 22` A1, IV still
/// the serial.
pub fn aes_v1_session(
    new_key: &[u8],
    serial: &[u8],
    policy: ShortKeyPolicy,
) -> Result<Cipher, CryptoError> {
    Ok(Cipher::Cbc {
        key: first16("returned session key", new_key, policy)?,
        iv: first16("serial number", serial, policy)?,
    })
}

/// An ephemeral P-256 key pair.
pub struct EcdhKeyPair {
    secret: p256::SecretKey,
}

impl EcdhKeyPair {
    pub fn generate(rng: &mut impl CryptoRngCore) -> Self {
        EcdhKeyPair {
            secret: p256::SecretKey::random(rng),
        }
    }

    /// From a 32-byte scalar (tests, replaying captures).
    pub fn from_scalar(bytes: &[u8; 32]) -> Result<Self, CryptoError> {
        p256::SecretKey::from_slice(bytes)
            .map(|secret| EcdhKeyPair { secret })
            .map_err(|_| CryptoError::BadPublicKey)
    }

    /// Our public key as 64 bytes X‖Y (uncompressed point without `04`).
    pub fn public_xy(&self) -> [u8; 64] {
        let point = self.secret.public_key().to_encoded_point(false);
        let mut out = [0u8; 64];
        out.copy_from_slice(&point.as_bytes()[1..65]);
        out
    }

    /// Shared secret (x-coordinate, 32 bytes) with a peer's 64-byte X‖Y key.
    /// A 65-byte key starting with `04` is accepted too.
    pub fn shared_x(&self, peer: &[u8]) -> Result<[u8; 32], CryptoError> {
        let sec1: Vec<u8> = match peer.len() {
            64 => [&[0x04u8][..], peer].concat(),
            65 if peer[0] == 0x04 => peer.to_vec(),
            _ => return Err(CryptoError::BadPublicKey),
        };
        let pk = p256::PublicKey::from_sec1_bytes(&sec1).map_err(|_| CryptoError::BadPublicKey)?;
        let shared = p256::ecdh::diffie_hellman(self.secret.to_nonzero_scalar(), pk.as_affine());
        let mut out = [0u8; 32];
        out.copy_from_slice(shared.raw_secret_bytes().as_slice());
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::rngs::OsRng;

    #[test]
    fn cbc_round_trip_and_padding() {
        let c = Cipher::Cbc {
            key: [1; 16],
            iv: [2; 16],
        };
        for len in [0usize, 1, 15, 16, 17, 100] {
            let p: Vec<u8> = (0..len as u8).collect();
            let ct = c.encrypt(&p);
            assert_eq!(ct.len(), (len / 16 + 1) * 16, "PKCS7 always adds padding");
            assert_eq!(c.decrypt(&ct).unwrap(), p);
        }
        assert_eq!(c.decrypt(&[0; 15]), Err(CryptoError::CbcPadding));
    }

    #[test]
    fn cbc_known_answer() {
        // NIST SP 800-38A F.2.1 CBC-AES128.Encrypt, first block, then PKCS7 block.
        let key: [u8; 16] = hex::decode("2b7e151628aed2a6abf7158809cf4f3c")
            .unwrap()
            .try_into()
            .unwrap();
        let iv: [u8; 16] = hex::decode("000102030405060708090a0b0c0d0e0f")
            .unwrap()
            .try_into()
            .unwrap();
        let pt = hex::decode("6bc1bee22e409f96e93d7e117393172a").unwrap();
        let ct = Cipher::Cbc { key, iv }.encrypt(&pt);
        assert_eq!(hex::encode(&ct[..16]), "7649abac8119b246cee98e9b12e9197d");
        assert_eq!(ct.len(), 32);
    }

    #[test]
    fn gcm_round_trip_both_layouts() {
        for layout in [GcmLayout::NonceAad, GcmLayout::Swapped] {
            let c = Cipher::secure_initial(layout);
            let p = b"\xa1\x04\x01\x00\x00\x00".to_vec();
            let ct = c.encrypt(&p);
            assert_eq!(ct.len(), p.len() + GCM_TAG_LEN);
            assert_eq!(c.decrypt(&ct).unwrap(), p);
            let mut bad = ct.clone();
            bad[0] ^= 1;
            assert_eq!(c.decrypt(&bad), Err(CryptoError::GcmAuth));
        }
        let a = Cipher::secure_initial(GcmLayout::NonceAad).encrypt(b"x");
        let b = Cipher::secure_initial(GcmLayout::Swapped).encrypt(b"x");
        assert_ne!(a, b);
        assert_eq!(
            Cipher::secure_initial(GcmLayout::NonceAad).decrypt(&[0; 3]),
            Err(CryptoError::TooShort(3))
        );
    }

    #[test]
    fn gcm_matches_standard_construction() {
        // Same plaintext/key/nonce/aad through aes-gcm directly.
        let ct = Cipher::secure_initial(GcmLayout::NonceAad).encrypt(b"hello");
        let direct = aes_gcm::Aes128Gcm::new((&SECURE_INITIAL_KEY).into())
            .encrypt(
                (&SECURE_INITIAL_NONCE).into(),
                Payload {
                    msg: b"hello",
                    aad: &GCM_AAD,
                },
            )
            .unwrap();
        assert_eq!(ct, direct);
    }

    #[test]
    fn ecdh_between_two_local_keypairs() {
        let a = EcdhKeyPair::generate(&mut OsRng);
        let b = EcdhKeyPair::generate(&mut OsRng);
        let sa = a.shared_x(&b.public_xy()).unwrap();
        let sb = b.shared_x(&a.public_xy()).unwrap();
        assert_eq!(sa, sb);
        // 65-byte form accepted
        let mut with_prefix = vec![0x04];
        with_prefix.extend_from_slice(&b.public_xy());
        assert_eq!(a.shared_x(&with_prefix).unwrap(), sa);
        // Both sides derive the same session ciphers and can talk.
        for (ca, cb) in [
            (Cipher::cbc_from_shared(&sa), Cipher::cbc_from_shared(&sb)),
            (
                Cipher::gcm_from_shared(&sa, GcmLayout::NonceAad),
                Cipher::gcm_from_shared(&sb, GcmLayout::NonceAad),
            ),
        ] {
            assert_eq!(ca, cb);
            assert_eq!(cb.decrypt(&ca.encrypt(b"ping")).unwrap(), b"ping");
        }
        // Slicing per §4.3.
        let (k, iv) = derive_cbc(&sa);
        assert_eq!(&k[..], &sa[..16]);
        assert_eq!(&iv[..], &sa[16..]);
        let (k, n) = derive_gcm(&sa);
        assert_eq!(&k[..], &sa[..16]);
        assert_eq!(&n[..], &sa[16..28]);
    }

    #[test]
    fn ecdh_known_scalar() {
        // Scalar 1 gives the generator point G.
        let mut one = [0u8; 32];
        one[31] = 1;
        let kp = EcdhKeyPair::from_scalar(&one).unwrap();
        assert_eq!(
            hex::encode(&kp.public_xy()[..32]),
            "6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296"
        );
        // shared_x(G) with scalar 1 is G.x
        let g = kp.public_xy();
        assert_eq!(kp.shared_x(&g).unwrap()[..], g[..32]);
    }

    #[test]
    fn ecdh_rejects_garbage() {
        let a = EcdhKeyPair::generate(&mut OsRng);
        assert_eq!(a.shared_x(&[0u8; 64]), Err(CryptoError::BadPublicKey));
        assert_eq!(a.shared_x(&[4u8; 10]), Err(CryptoError::BadPublicKey));
    }

    #[test]
    fn aes_v1_keys() {
        let c = aes_v1_initial(
            "0123456789abcdefXYZ",
            b"ASHDJW7CF49200487",
            ShortKeyPolicy::Error,
        )
        .unwrap();
        match c {
            Cipher::Cbc { key, iv } => {
                assert_eq!(&key, b"0123456789abcdef");
                assert_eq!(&iv, b"ASHDJW7CF4920048");
            }
            _ => unreachable!(),
        }
        assert!(matches!(
            aes_v1_initial("short", b"ASHDJW7CF49200487", ShortKeyPolicy::Error),
            Err(CryptoError::ShortKeyMaterial {
                what: "user ID",
                len: 5
            })
        ));
        let padded =
            aes_v1_initial("short", b"ASHDJW7CF49200487", ShortKeyPolicy::ZeroPad).unwrap();
        assert!(
            matches!(padded, Cipher::Cbc { key, .. } if &key[..5] == b"short" && key[5..] == [0; 11])
        );
    }
}
