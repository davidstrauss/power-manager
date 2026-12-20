//! Password encryption for `/passport/login`.
//!
//! The client sends `client_secret_info.public_key` with the login body. The exact
//! scheme below is the one anker-solix-api (MIT, thomluther) uses against the
//! live servers:
//!
//! 1. Make an ephemeral P-256 key pair.
//! 2. ECDH with Anker's fixed server public key; the shared secret is the
//!    32-byte x coordinate.
//! 3. AES-256-CBC, key = shared secret, IV = first 16 bytes of the shared
//!    secret, PKCS#7 padding, over the UTF-8 password; base64 (standard) out.
//! 4. Send our public key as uncompressed SEC1 hex (`04 || X || Y`).

use aes::cipher::{BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use p256::{PublicKey, SecretKey, elliptic_curve::sec1::ToEncodedPoint};

/// Anker's server ECDH public key (uncompressed SEC1, hex). The same key is
/// used by both the `com` and the `eu` host.
pub const SERVER_PUBLIC_KEY_HEX: &str = "04c5c00c4f8d1197cc7c3167c52bf7acb054d722f0ef08dcd7e0883236e0d72a3868d9750cb47fa4619248f3d83f0f662671dadc6e2d31c2f41db0161651c7c076";

type Aes256CbcEnc = cbc::Encryptor<aes::Aes256>;

/// An ephemeral login key pair plus the derived shared secret.
pub struct LoginCrypto {
    public_key_hex: String,
    shared: [u8; 32],
}

impl LoginCrypto {
    /// Fresh random key pair (what a real login uses).
    pub fn generate() -> Self {
        Self::from_secret(SecretKey::random(&mut rand_core::OsRng))
    }

    /// Deterministic key pair from a 32-byte scalar (for tests).
    pub fn from_secret_bytes(bytes: &[u8; 32]) -> Result<Self, p256::elliptic_curve::Error> {
        Ok(Self::from_secret(SecretKey::from_slice(bytes)?))
    }

    fn from_secret(secret: SecretKey) -> Self {
        let server = server_public_key();
        let shared = p256::ecdh::diffie_hellman(secret.to_nonzero_scalar(), server.as_affine());
        let mut out = [0u8; 32];
        out.copy_from_slice(shared.raw_secret_bytes());
        let public_key_hex = hex::encode(secret.public_key().to_encoded_point(false).as_bytes());
        LoginCrypto {
            public_key_hex,
            shared: out,
        }
    }

    /// Our public key as uncompressed SEC1 hex, for `client_secret_info.public_key`.
    pub fn public_key_hex(&self) -> &str {
        &self.public_key_hex
    }

    /// Encrypt the password the way the login endpoint expects.
    pub fn encrypt_password(&self, password: &str) -> String {
        let mut iv = [0u8; 16];
        iv.copy_from_slice(&self.shared[..16]);
        let ct = Aes256CbcEnc::new(&self.shared.into(), &iv.into())
            .encrypt_padded_vec_mut::<Pkcs7>(password.as_bytes());
        B64.encode(ct)
    }

    #[cfg(test)]
    fn shared_hex(&self) -> String {
        hex::encode(self.shared)
    }
}

fn server_public_key() -> PublicKey {
    let bytes = hex::decode(SERVER_PUBLIC_KEY_HEX).expect("constant is valid hex");
    PublicKey::from_sec1_bytes(&bytes).expect("constant is a valid P-256 point")
}

/// `gtoken` header: lowercase hex MD5 of the user id string.
pub fn gtoken(user_id: &str) -> String {
    use md5::{Digest, Md5};
    hex::encode(Md5::digest(user_id.as_bytes()))
}

/// The guest (visitor) secret for Anker's production servers. The test
/// environments (ci, qa, qa_jc, beta) use `MM*_7_yxdHm8kQco8AyC`.
pub const VISITOR_SECRET: &str = "Au_9BYv9ww2VWqD9rCW@";

/// `X-Auth-Token` when nobody is signed in: lowercase hex SHA-1 of the Unix
/// time in seconds followed by [`VISITOR_SECRET`].
/// The same seconds go in `X-Auth-TS`.
pub fn guest_token(unix_s: i64) -> String {
    use sha1::{Digest, Sha1};
    hex::encode(Sha1::digest(format!("{unix_s}{VISITOR_SECRET}").as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_token_is_sha1_of_time_and_secret() {
        // printf '%s' '1700000000Au_9BYv9ww2VWqD9rCW@' | sha1sum
        assert_eq!(
            guest_token(1_700_000_000),
            "cb32e21eef77973a1035553898952985725abb31"
        );
    }

    // Vector computed independently with Python `cryptography` 51.0.1 using the
    // anker-solix-api algorithm; private scalar = sha256("anker-fw test vector").
    const PRIV: &str = "60807429cbbd0f0b85c19b811ffe0776bedb78811276edc1ae7bf760e7392e40";

    fn fixed() -> LoginCrypto {
        let mut k = [0u8; 32];
        k.copy_from_slice(&hex::decode(PRIV).unwrap());
        LoginCrypto::from_secret_bytes(&k).unwrap()
    }

    #[test]
    fn known_vector() {
        let c = fixed();
        assert_eq!(
            c.public_key_hex(),
            "0497664586177e836d7bfde76421d00a00dc13952b2ac1dc215e210535dcc6dad938f4582437bf724b8049b3c69ab7d76b5dbea336e94c3e37a82cf626e04b8b0e"
        );
        assert_eq!(
            c.shared_hex(),
            "95374feab70922d97f470d4752cd5c142b0de3ebab7b298386559ae4c4424b66"
        );
        assert_eq!(
            c.encrypt_password("correct horse battery staple"),
            "EiuTgMYDF66m1XHP44DRU4XXcu9OqQjYmO1tDxJ1PLE="
        );
        // Exactly one block of input gets a full padding block.
        assert_eq!(
            c.encrypt_password("0123456789abcdef"),
            "/Ta0c9sXRqJ3JSOq799vnxSDef1X8euumhJBizWixnU="
        );
    }

    #[test]
    fn random_keys_differ() {
        let a = LoginCrypto::generate();
        let b = LoginCrypto::generate();
        assert_ne!(a.public_key_hex(), b.public_key_hex());
        assert_eq!(a.public_key_hex().len(), 130);
        assert!(a.public_key_hex().starts_with("04"));
    }

    #[test]
    fn gtoken_is_md5_hex() {
        assert_eq!(
            gtoken("0123456789abcdef0123456789abcdef01234567"),
            "7a3b1efa99183d93e609f37947304db9"
        );
    }
}
