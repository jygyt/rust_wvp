use crate::{sm2, sm3 as sm3_impl, sm4};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sm2KeyPair {
    pub priv_hex: String,
    pub pub_hex: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HsmProbe {
    pub lib_path: String,
    pub loaded: bool,
    pub mode: String,
}

/// Probes whether an external GM/T HSM/UKey PKCS#11/SDF/SKF dynamic library exists.
/// Does not load arbitrary binaries automatically; falls back cleanly to pure-Rust software crypto.
pub fn probe_hsm_provider(lib_path: &str) -> HsmProbe {
    let trimmed = lib_path.trim();
    let exists = !trimmed.is_empty() && Path::new(trimmed).is_file();
    HsmProbe {
        lib_path: trimmed.to_owned(),
        loaded: false,
        mode: if exists {
            "hsm_plugin_available".into()
        } else {
            "software_pure_rust".into()
        },
    }
}

pub trait GmCryptoProvider: Send + Sync {
    fn name(&self) -> &'static str;
    fn sm3(&self, data: &[u8]) -> [u8; 32];
    fn sm4_encrypt_block(&self, key: &[u8; 16], block: &[u8; 16]) -> [u8; 16];
    fn sm4_decrypt_block(&self, key: &[u8; 16], block: &[u8; 16]) -> [u8; 16];
    fn sm2_generate_keypair(&self) -> Sm2KeyPair;
    fn sm2_sign(&self, kp: &Sm2KeyPair, user_id: &str, msg: &[u8]) -> Result<String, String>;
    fn sm2_verify(&self, pub_hex: &str, user_id: &str, msg: &[u8], sig_hex: &str) -> bool;
}

pub struct SoftwareGmProvider;

pub fn sm3(data: &[u8]) -> [u8; 32] {
    sm3_impl::digest(data)
}

pub fn sm4_encrypt_block(key: &[u8; 16], block: &[u8; 16]) -> [u8; 16] {
    sm4::encrypt_block(key, block)
}

pub fn sm4_decrypt_block(key: &[u8; 16], block: &[u8; 16]) -> [u8; 16] {
    sm4::decrypt_block(key, block)
}

pub fn sm4_cbc_encrypt(key: &[u8; 16], iv: &[u8; 16], plaintext: &[u8]) -> Vec<u8> {
    sm4::cbc_encrypt(key, iv, plaintext)
}

pub fn sm4_cbc_decrypt(
    key: &[u8; 16],
    iv: &[u8; 16],
    ciphertext: &[u8],
) -> Result<Vec<u8>, String> {
    sm4::cbc_decrypt(key, iv, ciphertext)
}

pub fn sm4_ctr_xor(key: &[u8; 16], nonce: &[u8; 16], input: &[u8]) -> Vec<u8> {
    sm4::ctr_xor(key, nonce, input)
}

pub fn sm2_generate_keypair() -> Sm2KeyPair {
    sm2::generate_keypair()
}

pub fn sm2_sign(priv_hex: &str, user_id: &str, msg: &[u8]) -> Result<String, String> {
    sm2::sign(priv_hex, user_id, msg)
}

pub fn sm2_verify(pub_hex: &str, user_id: &str, msg: &[u8], sig_hex: &str) -> bool {
    sm2::verify(pub_hex, user_id, msg, sig_hex)
}

pub fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

pub fn hex_decode(s: &str) -> Result<Vec<u8>, String> {
    let clean = s.trim();
    if !clean.len().is_multiple_of(2) {
        return Err("odd hex length".into());
    }
    let mut out = Vec::with_capacity(clean.len() / 2);
    for i in (0..clean.len()).step_by(2) {
        let b =
            u8::from_str_radix(&clean[i..i + 2], 16).map_err(|e| format!("invalid hex: {e}"))?;
        out.push(b);
    }
    Ok(out)
}

impl GmCryptoProvider for SoftwareGmProvider {
    fn name(&self) -> &'static str {
        "software_pure_rust"
    }
    fn sm3(&self, data: &[u8]) -> [u8; 32] {
        sm3(data)
    }
    fn sm4_encrypt_block(&self, key: &[u8; 16], block: &[u8; 16]) -> [u8; 16] {
        sm4_encrypt_block(key, block)
    }
    fn sm4_decrypt_block(&self, key: &[u8; 16], block: &[u8; 16]) -> [u8; 16] {
        sm4_decrypt_block(key, block)
    }
    fn sm2_generate_keypair(&self) -> Sm2KeyPair {
        sm2_generate_keypair()
    }
    fn sm2_sign(&self, kp: &Sm2KeyPair, user_id: &str, msg: &[u8]) -> Result<String, String> {
        sm2_sign(&kp.priv_hex, user_id, msg)
    }
    fn sm2_verify(&self, pub_hex: &str, user_id: &str, msg: &[u8], sig_hex: &str) -> bool {
        sm2_verify(pub_hex, user_id, msg, sig_hex)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sm3_matches_official_vector() {
        let digest = sm3(b"abc");
        assert_eq!(
            hex_encode(&digest),
            "66c7f0f462eeedd9d1f2d46bdc10e4e24167c4875cf2f7a2297da02b8f4ba8e0"
        );
    }

    #[test]
    fn sm4_matches_official_vector_and_cbc_ctr_roundtrip() {
        let key: [u8; 16] = hex_decode("0123456789abcdeffedcba9876543210")
            .unwrap()
            .try_into()
            .unwrap();
        let pt: [u8; 16] = key;
        let ct = sm4_encrypt_block(&key, &pt);
        assert_eq!(hex_encode(&ct), "681edf34d206965e86b3e94f536e4246");
        assert_eq!(sm4_decrypt_block(&key, &ct), pt);

        let iv = [7u8; 16];
        let msg = b"GB35114-VKEK-SECRET-KEY-TEST";
        let cbc = sm4_cbc_encrypt(&key, &iv, msg);
        assert_eq!(sm4_cbc_decrypt(&key, &iv, &cbc).unwrap(), msg);

        let ctr = sm4_ctr_xor(&key, &iv, msg);
        assert_ne!(ctr, msg);
        assert_eq!(sm4_ctr_xor(&key, &iv, &ctr), msg);
    }

    #[test]
    fn sm2_keygen_sign_verify_and_tamper_reject() {
        let kp = sm2_generate_keypair();
        assert_eq!(kp.priv_hex.len(), 64);
        assert!(kp.pub_hex.starts_with("04") && kp.pub_hex.len() == 130);
        let sig = sm2_sign(&kp.priv_hex, "34020000002000000001", b"nonce-123456").unwrap();
        assert!(sm2_verify(
            &kp.pub_hex,
            "34020000002000000001",
            b"nonce-123456",
            &sig
        ));
        assert!(!sm2_verify(
            &kp.pub_hex,
            "34020000002000000001",
            b"nonce-tampered",
            &sig
        ));
        let other = sm2_generate_keypair();
        assert!(!sm2_verify(
            &other.pub_hex,
            "34020000002000000001",
            b"nonce-123456",
            &sig
        ));
    }
}
