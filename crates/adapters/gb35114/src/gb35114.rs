//! GB 35114 Class-A certificate chain, mutual REGISTER handshake,
//! VKEK key negotiation envelope, and SM4-CTR encrypted media framing.

use crate::crypto::{
    Sm2KeyPair, hex_decode, hex_encode, sm2_generate_keypair, sm2_sign, sm2_verify, sm3,
    sm4_cbc_decrypt, sm4_cbc_encrypt, sm4_ctr_xor,
};
use rand::RngCore;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GmCert {
    pub serial: String,
    pub subject: String,
    pub issuer: String,
    pub device_id: String,
    pub pub_hex: String,
    pub is_ca: bool,
    pub not_before: i64,
    pub not_after: i64,
    pub sig_hex: String,
}

impl GmCert {
    pub fn canonical_tbs(&self) -> Vec<u8> {
        format!(
            "GB35114-CERT|{}|{}|{}|{}|{}|{}|{}|{}",
            self.serial,
            self.subject,
            self.issuer,
            self.device_id,
            self.pub_hex,
            if self.is_ca { 1 } else { 0 },
            self.not_before,
            self.not_after
        )
        .into_bytes()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthProof {
    pub device_id: String,
    pub server_id: String,
    pub random1: String,
    pub random2: String,
    pub cert: GmCert,
    pub sign1: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MutualAuthReply {
    pub server_id: String,
    pub server_cert: GmCert,
    pub sign2: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VkekEnvelope {
    pub device_id: String,
    pub channel_id: String,
    pub key_version: u32,
    pub iv_hex: String,
    pub wrapped_hex: String,
    pub sig_hex: String,
    pub expires_at: i64,
}

impl VkekEnvelope {
    fn canonical_tbs(&self) -> Vec<u8> {
        format!(
            "GB35114-VKEK|{}|{}|{}|{}|{}|{}",
            self.device_id,
            self.channel_id,
            self.key_version,
            self.iv_hex,
            self.wrapped_hex,
            self.expires_at
        )
        .into_bytes()
    }
}

fn rand_serial() -> String {
    let mut b = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut b);
    hex_encode(&b)
}

pub fn generate_nonce_hex() -> String {
    let mut b = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut b);
    hex_encode(&b)
}

pub fn issue_root_ca(
    subject: &str,
    now_epoch: i64,
    ttl_secs: i64,
) -> Result<(GmCert, Sm2KeyPair), String> {
    let kp = sm2_generate_keypair();
    let mut cert = GmCert {
        serial: rand_serial(),
        subject: subject.to_owned(),
        issuer: subject.to_owned(),
        device_id: "ROOT-CA".to_owned(),
        pub_hex: kp.pub_hex.clone(),
        is_ca: true,
        not_before: now_epoch,
        not_after: now_epoch + ttl_secs.max(60),
        sig_hex: String::new(),
    };
    cert.sig_hex = sm2_sign(&kp.priv_hex, "ROOT-CA", &cert.canonical_tbs())?;
    Ok((cert, kp))
}

pub fn issue_device_cert(
    ca_cert: &GmCert,
    ca_priv_hex: &str,
    device_id: &str,
    subject: &str,
    is_ca: bool,
    now_epoch: i64,
    ttl_secs: i64,
) -> Result<(GmCert, Sm2KeyPair), String> {
    if !ca_cert.is_ca {
        return Err("issuer certificate is not a CA".into());
    }
    let kp = sm2_generate_keypair();
    let mut cert = GmCert {
        serial: rand_serial(),
        subject: subject.to_owned(),
        issuer: ca_cert.subject.clone(),
        device_id: device_id.to_owned(),
        pub_hex: kp.pub_hex.clone(),
        is_ca,
        not_before: now_epoch,
        not_after: now_epoch + ttl_secs.max(60),
        sig_hex: String::new(),
    };
    cert.sig_hex = sm2_sign(ca_priv_hex, &ca_cert.device_id, &cert.canonical_tbs())?;
    Ok((cert, kp))
}

pub fn verify_cert_chain(root_ca: &GmCert, cert: &GmCert, now_epoch: i64) -> Result<(), String> {
    if !root_ca.is_ca {
        return Err("root anchor is not a CA".into());
    }
    if now_epoch < root_ca.not_before || now_epoch > root_ca.not_after {
        return Err("root CA certificate expired or not yet valid".into());
    }
    if !sm2_verify(
        &root_ca.pub_hex,
        &root_ca.device_id,
        &root_ca.canonical_tbs(),
        &root_ca.sig_hex,
    ) {
        return Err("root CA self-signature verification failed".into());
    }
    if cert.issuer != root_ca.subject {
        return Err("certificate issuer mismatch".into());
    }
    if now_epoch < cert.not_before || now_epoch > cert.not_after {
        return Err("device certificate expired or not yet valid".into());
    }
    if !sm2_verify(
        &root_ca.pub_hex,
        &root_ca.device_id,
        &cert.canonical_tbs(),
        &cert.sig_hex,
    ) {
        return Err("device certificate CA signature verification failed".into());
    }
    Ok(())
}

pub fn build_device_auth_proof(
    device_id: &str,
    server_id: &str,
    random1: &str,
    cert: &GmCert,
    device_priv_hex: &str,
) -> Result<AuthProof, String> {
    let random2 = generate_nonce_hex();
    let tbs = format!("{random1}|{random2}|{server_id}|{device_id}");
    let sign1 = sm2_sign(device_priv_hex, device_id, tbs.as_bytes())?;
    Ok(AuthProof {
        device_id: device_id.to_owned(),
        server_id: server_id.to_owned(),
        random1: random1.to_owned(),
        random2,
        cert: cert.clone(),
        sign1,
    })
}

pub fn verify_and_countersign(
    root_ca: &GmCert,
    server_id: &str,
    server_cert: &GmCert,
    server_priv_hex: &str,
    proof: &AuthProof,
    expected_random1: &str,
    now_epoch: i64,
) -> Result<MutualAuthReply, String> {
    if proof.random1 != expected_random1 || expected_random1.is_empty() {
        return Err("challenge nonce mismatch".into());
    }
    if proof.server_id != server_id {
        return Err("target server_id mismatch".into());
    }
    if proof.cert.device_id != proof.device_id {
        return Err("certificate device_id mismatch".into());
    }
    verify_cert_chain(root_ca, &proof.cert, now_epoch)?;
    let tbs1 = format!(
        "{}|{}|{}|{}",
        proof.random1, proof.random2, proof.server_id, proof.device_id
    );
    if !sm2_verify(
        &proof.cert.pub_hex,
        &proof.device_id,
        tbs1.as_bytes(),
        &proof.sign1,
    ) {
        return Err("device SM2 signature verification failed".into());
    }
    let tbs2 = format!(
        "{}|{}|{}|{}",
        proof.random2, proof.random1, proof.device_id, server_id
    );
    let sign2 = sm2_sign(server_priv_hex, server_id, tbs2.as_bytes())?;
    Ok(MutualAuthReply {
        server_id: server_id.to_owned(),
        server_cert: server_cert.clone(),
        sign2,
    })
}

pub fn issue_vkek(
    device_id: &str,
    channel_id: &str,
    key_version: u32,
    kek_16: &[u8; 16],
    server_priv_hex: &str,
    expires_at: i64,
) -> Result<(VkekEnvelope, [u8; 16]), String> {
    let mut vkek = [0u8; 16];
    let mut iv = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut vkek);
    rand::thread_rng().fill_bytes(&mut iv);
    let wrapped = sm4_cbc_encrypt(kek_16, &iv, &vkek);
    let mut env = VkekEnvelope {
        device_id: device_id.to_owned(),
        channel_id: channel_id.to_owned(),
        key_version,
        iv_hex: hex_encode(&iv),
        wrapped_hex: hex_encode(&wrapped),
        sig_hex: String::new(),
        expires_at,
    };
    env.sig_hex = sm2_sign(server_priv_hex, "VKEK-SERVER", &env.canonical_tbs())?;
    Ok((env, vkek))
}

pub fn unwrap_vkek(
    env: &VkekEnvelope,
    kek_16: &[u8; 16],
    server_pub_hex: &str,
) -> Result<[u8; 16], String> {
    if !sm2_verify(
        server_pub_hex,
        "VKEK-SERVER",
        &env.canonical_tbs(),
        &env.sig_hex,
    ) {
        return Err("VKEK signature verification failed".into());
    }
    let iv: [u8; 16] = hex_decode(&env.iv_hex)?
        .try_into()
        .map_err(|_| "invalid iv length")?;
    let wrapped = hex_decode(&env.wrapped_hex)?;
    let raw = sm4_cbc_decrypt(kek_16, &iv, &wrapped)?;
    raw.try_into()
        .map_err(|_| "unwrapped VKEK length is not 16 bytes".into())
}

fn frame_nonce(vkek: &[u8; 16], frame_seq: u64) -> [u8; 16] {
    let mut material = [0u8; 24];
    material[..16].copy_from_slice(vkek);
    material[16..].copy_from_slice(&frame_seq.to_be_bytes());
    let h = sm3(&material);
    let mut nonce = [0u8; 16];
    nonce.copy_from_slice(&h[..16]);
    nonce
}

pub fn encrypt_media_frame(vkek: &[u8; 16], frame_seq: u64, payload: &[u8]) -> Vec<u8> {
    let nonce = frame_nonce(vkek, frame_seq);
    sm4_ctr_xor(vkek, &nonce, payload)
}

pub fn decrypt_media_frame(vkek: &[u8; 16], frame_seq: u64, cipher: &[u8]) -> Vec<u8> {
    let nonce = frame_nonce(vkek, frame_seq);
    sm4_ctr_xor(vkek, &nonce, cipher)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gb35114_mutual_auth_rejects_expired_and_forged_and_negotiates_vkek() {
        let now = 1_800_000_000;
        let (ca, ca_kp) = issue_root_ca("CN=WVP-Root-CA", now - 60, 86400 * 365).unwrap();
        let (srv_cert, srv_kp) = issue_device_cert(
            &ca,
            &ca_kp.priv_hex,
            "34020000002000000001",
            "CN=WVP-Server",
            false,
            now - 60,
            86400 * 30,
        )
        .unwrap();
        let (dev_cert, dev_kp) = issue_device_cert(
            &ca,
            &ca_kp.priv_hex,
            "34020000001320000001",
            "CN=IPC-01",
            false,
            now - 60,
            86400 * 30,
        )
        .unwrap();

        let r1 = generate_nonce_hex();
        let proof = build_device_auth_proof(
            "34020000001320000001",
            "34020000002000000001",
            &r1,
            &dev_cert,
            &dev_kp.priv_hex,
        )
        .unwrap();
        let reply = verify_and_countersign(
            &ca,
            "34020000002000000001",
            &srv_cert,
            &srv_kp.priv_hex,
            &proof,
            &r1,
            now,
        )
        .unwrap();
        assert!(!reply.sign2.is_empty());

        // Forged signature rejected
        let mut forged = proof.clone();
        forged.random2 = "0000000000000000".into();
        assert!(
            verify_and_countersign(
                &ca,
                "34020000002000000001",
                &srv_cert,
                &srv_kp.priv_hex,
                &forged,
                &r1,
                now,
            )
            .is_err()
        );

        // Expired cert rejected
        let (exp_cert, exp_kp) = issue_device_cert(
            &ca,
            &ca_kp.priv_hex,
            "34020000001320000002",
            "CN=IPC-Expired",
            false,
            now - 7200,
            3600,
        )
        .unwrap();
        let exp_proof = build_device_auth_proof(
            "34020000001320000002",
            "34020000002000000001",
            &r1,
            &exp_cert,
            &exp_kp.priv_hex,
        )
        .unwrap();
        assert!(
            verify_and_countersign(
                &ca,
                "34020000002000000001",
                &srv_cert,
                &srv_kp.priv_hex,
                &exp_proof,
                &r1,
                now,
            )
            .is_err()
        );

        // VKEK negotiation & encrypted media pipeline
        let kek = [0x42u8; 16];
        let (env, raw_vkek) = issue_vkek(
            "34020000001320000001",
            "ch-1",
            1,
            &kek,
            &srv_kp.priv_hex,
            now + 3600,
        )
        .unwrap();
        assert_eq!(unwrap_vkek(&env, &kek, &srv_kp.pub_hex).unwrap(), raw_vkek);
        let nal = b"\x00\x00\x00\x01\x65HELLO-SM4-VIDEO";
        let enc = encrypt_media_frame(&raw_vkek, 9, nal);
        assert_ne!(enc, nal);
        assert_eq!(decrypt_media_frame(&raw_vkek, 9, &enc), nal);
    }
}
