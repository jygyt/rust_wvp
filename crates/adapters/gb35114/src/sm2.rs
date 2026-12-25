//! Pure-Rust GM/T 0003-2012 SM2 256-bit elliptic curve keypair, sign, and verify.

use crate::{crypto::Sm2KeyPair, sm3};
use rand::RngCore;

type U256 = [u64; 4];

const ZERO: U256 = [0, 0, 0, 0];
const ONE: U256 = [1, 0, 0, 0];

const P: U256 = [
    0xffff_ffff_ffff_ffff,
    0xffff_ffff_0000_0000,
    0xffff_ffff_ffff_ffff,
    0xffff_fffe_ffff_ffff,
];
const P_MINUS_2: U256 = [
    0xffff_ffff_ffff_fffd,
    0xffff_ffff_0000_0000,
    0xffff_ffff_ffff_ffff,
    0xffff_fffe_ffff_ffff,
];
const A: U256 = [
    0xffff_ffff_ffff_fffc,
    0xffff_ffff_0000_0000,
    0xffff_ffff_ffff_ffff,
    0xffff_fffe_ffff_ffff,
];
const B: U256 = [
    0xddbc_bd41_4d94_0e93,
    0xf397_89f5_15ab_8f92,
    0x4d5a_9e4b_cf65_09a7,
    0x28e9_fa9e_9d9f_5e34,
];
const N: U256 = [
    0x53bb_f409_39d5_4123,
    0x7203_df6b_21c6_052b,
    0xffff_ffff_ffff_ffff,
    0xffff_fffe_ffff_ffff,
];
const N_MINUS_2: U256 = [
    0x53bb_f409_39d5_4121,
    0x7203_df6b_21c6_052b,
    0xffff_ffff_ffff_ffff,
    0xffff_fffe_ffff_ffff,
];
const GX: U256 = [
    0x715a_4589_334c_74c7,
    0x8fe3_0bbf_f266_0be1,
    0x5f99_0446_6a39_c994,
    0x32c4_ae2c_1f19_8119,
];
const GY: U256 = [
    0x02df_32e5_2139_f0a0,
    0xd0a9_877c_c62a_4740,
    0x59bd_cee3_6b69_2153,
    0xbc37_36a2_f4f6_779c,
];

#[inline]
fn ge(a: U256, b: U256) -> bool {
    for i in (0..4).rev() {
        if a[i] != b[i] {
            return a[i] > b[i];
        }
    }
    true
}

#[inline]
fn add_raw(a: U256, b: U256) -> (U256, bool) {
    let mut out = [0u64; 4];
    let mut carry = 0u128;
    for i in 0..4 {
        let sum = u128::from(a[i]) + u128::from(b[i]) + carry;
        out[i] = sum as u64;
        carry = sum >> 64;
    }
    (out, carry != 0)
}

#[inline]
fn sub_raw(a: U256, b: U256) -> (U256, bool) {
    let mut out = [0u64; 4];
    let mut borrow = 0i128;
    for i in 0..4 {
        let diff = i128::from(a[i]) - i128::from(b[i]) - borrow;
        if diff < 0 {
            out[i] = (diff + (1i128 << 64)) as u64;
            borrow = 1;
        } else {
            out[i] = diff as u64;
            borrow = 0;
        }
    }
    (out, borrow != 0)
}

#[inline]
fn add_mod(a: U256, b: U256, m: U256) -> U256 {
    let (s, carry) = add_raw(a, b);
    if carry || ge(s, m) {
        sub_raw(s, m).0
    } else {
        s
    }
}

#[inline]
fn sub_mod(a: U256, b: U256, m: U256) -> U256 {
    let (d, borrow) = sub_raw(a, b);
    if borrow {
        add_raw(d, m).0
    } else {
        d
    }
}

fn mul_wide(a: U256, b: U256) -> [u64; 8] {
    let mut prod = [0u64; 8];
    for i in 0..4 {
        let mut carry = 0u128;
        for j in 0..4 {
            let sum = u128::from(a[i]) * u128::from(b[j])
                + u128::from(prod[i + j])
                + carry;
            prod[i + j] = sum as u64;
            carry = sum >> 64;
        }
        prod[i + 4] = carry as u64;
    }
    prod
}

/// Fast generalized-Mersenne reduction modulo SM2 prime
/// P = 2^256 - 2^224 - 2^96 + 2^64 - 1 (i.e. 2^256 ≡ 2^224 + 2^96 - 2^64 + 1 mod P).
fn mul_mod_p(a: U256, b: U256) -> U256 {
    let prod = mul_wide(a, b);
    let mut t = [0i128; 16];
    for i in 0..8 {
        t[i * 2] = i128::from(prod[i] as u32);
        t[i * 2 + 1] = i128::from((prod[i] >> 32) as u32);
    }
    for k in (8..16).rev() {
        let w = t[k];
        t[k] = 0;
        let d = k - 8;
        t[d] += w;
        t[d + 2] -= w;
        t[d + 3] += w;
        t[d + 7] += w;
    }
    let normalize = |limbs: &mut [i128; 16]| -> i128 {
        let mut carry = 0i128;
        for slot in limbs.iter_mut().take(8) {
            let v = *slot + carry;
            *slot = v.rem_euclid(1i128 << 32);
            carry = v.div_euclid(1i128 << 32);
        }
        carry
    };
    let mut carry = normalize(&mut t);
    while carry != 0 {
        let c = carry;
        t[0] += c;
        t[2] -= c;
        t[3] += c;
        t[7] += c;
        carry = normalize(&mut t);
    }
    let mut res = ZERO;
    for i in 0..4 {
        res[i] = (t[i * 2] as u64) | ((t[i * 2 + 1] as u64) << 32);
    }
    reduce_once(res, P)
}

fn mul_mod(a: U256, b: U256, m: U256) -> U256 {
    if m == P {
        return mul_mod_p(a, b);
    }
    let mut res = ZERO;
    let mut cur = a;
    for limb in b {
        let mut w = limb;
        for _ in 0..64 {
            if (w & 1) != 0 {
                res = add_mod(res, cur, m);
            }
            cur = add_mod(cur, cur, m);
            w >>= 1;
        }
    }
    res
}

fn sqr_mod(a: U256, m: U256) -> U256 {
    mul_mod(a, a, m)
}

fn pow_mod(mut base: U256, exp: U256, m: U256) -> U256 {
    let mut res = ONE;
    for limb in exp {
        let mut w = limb;
        for _ in 0..64 {
            if (w & 1) != 0 {
                res = mul_mod(res, base, m);
            }
            base = sqr_mod(base, m);
            w >>= 1;
        }
    }
    res
}

fn inv_p(a: U256) -> U256 {
    pow_mod(a, P_MINUS_2, P)
}

fn inv_n(a: U256) -> U256 {
    pow_mod(a, N_MINUS_2, N)
}

fn to_be_bytes(v: U256) -> [u8; 32] {
    let mut out = [0u8; 32];
    for i in 0..4 {
        out[(3 - i) * 8..(4 - i) * 8].copy_from_slice(&v[i].to_be_bytes());
    }
    out
}

fn from_be_bytes(b: &[u8; 32]) -> U256 {
    let mut out = ZERO;
    for i in 0..4 {
        let chunk: [u8; 8] = b[(3 - i) * 8..(4 - i) * 8].try_into().unwrap();
        out[i] = u64::from_be_bytes(chunk);
    }
    out
}

fn reduce_once(mut v: U256, m: U256) -> U256 {
    while ge(v, m) {
        v = sub_raw(v, m).0;
    }
    v
}

#[derive(Clone, Copy)]
struct Jac {
    x: U256,
    y: U256,
    z: U256,
}

impl Jac {
    const INF: Self = Self {
        x: ONE,
        y: ONE,
        z: ZERO,
    };

    fn is_inf(self) -> bool {
        self.z == ZERO
    }

    fn from_affine(x: U256, y: U256) -> Self {
        Self { x, y, z: ONE }
    }

    fn to_affine(self) -> Option<(U256, U256)> {
        if self.is_inf() {
            return None;
        }
        let zinv = inv_p(self.z);
        let zinv2 = sqr_mod(zinv, P);
        let zinv3 = mul_mod(zinv2, zinv, P);
        Some((mul_mod(self.x, zinv2, P), mul_mod(self.y, zinv3, P)))
    }
}

fn jac_double(pt: Jac) -> Jac {
    if pt.is_inf() || pt.y == ZERO {
        return Jac::INF;
    }
    let delta = sqr_mod(pt.z, P);
    let gamma = sqr_mod(pt.y, P);
    let beta = mul_mod(pt.x, gamma, P);
    let diff = sub_mod(pt.x, delta, P);
    let sum = add_mod(pt.x, delta, P);
    let prod = mul_mod(diff, sum, P);
    let alpha = add_mod(add_mod(prod, prod, P), prod, P);

    let b4 = add_mod(add_mod(beta, beta, P), add_mod(beta, beta, P), P);
    let b8 = add_mod(b4, b4, P);
    let x3 = sub_mod(sqr_mod(alpha, P), b8, P);
    let yz = add_mod(pt.y, pt.z, P);
    let z3 = sub_mod(sub_mod(sqr_mod(yz, P), gamma, P), delta, P);
    let g2 = sqr_mod(gamma, P);
    let g4 = add_mod(g2, g2, P);
    let g8 = add_mod(add_mod(g4, g4, P), add_mod(g4, g4, P), P);
    let y3 = sub_mod(mul_mod(alpha, sub_mod(b4, x3, P), P), g8, P);
    Jac {
        x: x3,
        y: y3,
        z: z3,
    }
}

fn jac_add_affine(p: Jac, qx: U256, qy: U256) -> Jac {
    if p.is_inf() {
        return Jac::from_affine(qx, qy);
    }
    let z1z1 = sqr_mod(p.z, P);
    let u2 = mul_mod(qx, z1z1, P);
    let s2 = mul_mod(mul_mod(qy, p.z, P), z1z1, P);
    if p.x == u2 {
        return if p.y == s2 {
            jac_double(p)
        } else {
            Jac::INF
        };
    }
    let h = sub_mod(u2, p.x, P);
    let hh = sqr_mod(h, P);
    let i = add_mod(add_mod(hh, hh, P), add_mod(hh, hh, P), P);
    let j = mul_mod(h, i, P);
    let r = sub_mod(s2, p.y, P);
    let r2 = add_mod(r, r, P);
    let v = mul_mod(p.x, i, P);
    let x3 = sub_mod(sub_mod(sqr_mod(r2, P), j, P), add_mod(v, v, P), P);
    let y3 = sub_mod(
        mul_mod(r2, sub_mod(v, x3, P), P),
        add_mod(mul_mod(p.y, j, P), mul_mod(p.y, j, P), P),
        P,
    );
    let z3 = mul_mod(p.z, add_mod(h, h, P), P);
    Jac {
        x: x3,
        y: y3,
        z: z3,
    }
}

fn scalar_mul(k: U256, qx: U256, qy: U256) -> Jac {
    let mut acc = Jac::INF;
    for i in (0..4).rev() {
        let w = k[i];
        for bit in (0..64).rev() {
            acc = jac_double(acc);
            if ((w >> bit) & 1) != 0 {
                acc = jac_add_affine(acc, qx, qy);
            }
        }
    }
    acc
}

fn random_scalar() -> U256 {
    loop {
        let mut raw = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut raw);
        let k = reduce_once(from_be_bytes(&raw), N);
        if k != ZERO {
            return k;
        }
    }
}

fn parse_priv(priv_hex: &str) -> Result<U256, String> {
    let raw: [u8; 32] = crate::crypto::hex_decode(priv_hex)?
        .try_into()
        .map_err(|_| "invalid SM2 private key length")?;
    let d = from_be_bytes(&raw);
    if d == ZERO || ge(d, N) {
        return Err("SM2 private key out of range".into());
    }
    Ok(d)
}

fn parse_pub(pub_hex: &str) -> Result<(U256, U256), String> {
    let raw = crate::crypto::hex_decode(pub_hex)?;
    if raw.len() != 65 || raw[0] != 0x04 {
        return Err("invalid uncompressed SM2 public key".into());
    }
    let xb: [u8; 32] = raw[1..33].try_into().unwrap();
    let yb: [u8; 32] = raw[33..65].try_into().unwrap();
    let x = from_be_bytes(&xb);
    let y = from_be_bytes(&yb);
    if ge(x, P) || ge(y, P) {
        return Err("SM2 public key coordinate out of range".into());
    }
    Ok((x, y))
}

fn compute_za(user_id: &str, px: U256, py: U256) -> [u8; 32] {
    let id = user_id.as_bytes();
    let entla = ((id.len() * 8) as u16).to_be_bytes();
    let mut buf = Vec::with_capacity(2 + id.len() + 32 * 6);
    buf.extend_from_slice(&entla);
    buf.extend_from_slice(id);
    buf.extend_from_slice(&to_be_bytes(A));
    buf.extend_from_slice(&to_be_bytes(B));
    buf.extend_from_slice(&to_be_bytes(GX));
    buf.extend_from_slice(&to_be_bytes(GY));
    buf.extend_from_slice(&to_be_bytes(px));
    buf.extend_from_slice(&to_be_bytes(py));
    sm3::digest(&buf)
}

fn hash_msg_e(za: &[u8; 32], msg: &[u8]) -> U256 {
    let mut buf = Vec::with_capacity(32 + msg.len());
    buf.extend_from_slice(za);
    buf.extend_from_slice(msg);
    reduce_once(from_be_bytes(&sm3::digest(&buf)), N)
}

pub fn generate_keypair() -> Sm2KeyPair {
    let d = random_scalar();
    let (px, py) = scalar_mul(d, GX, GY).to_affine().expect("valid SM2 pubkey");
    let mut pub_bytes = [0u8; 65];
    pub_bytes[0] = 0x04;
    pub_bytes[1..33].copy_from_slice(&to_be_bytes(px));
    pub_bytes[33..65].copy_from_slice(&to_be_bytes(py));
    Sm2KeyPair {
        priv_hex: crate::crypto::hex_encode(&to_be_bytes(d)),
        pub_hex: crate::crypto::hex_encode(&pub_bytes),
    }
}

pub fn sign(priv_hex: &str, user_id: &str, msg: &[u8]) -> Result<String, String> {
    let d = parse_priv(priv_hex)?;
    let (px, py) = scalar_mul(d, GX, GY)
        .to_affine()
        .ok_or("failed to derive SM2 public key")?;
    let za = compute_za(user_id, px, py);
    let e = hash_msg_e(&za, msg);
    let inv_one_plus_d = inv_n(add_mod(ONE, d, N));
    loop {
        let k = random_scalar();
        let Some((x1, _)) = scalar_mul(k, GX, GY).to_affine() else {
            continue;
        };
        let r = add_mod(e, reduce_once(x1, N), N);
        if r == ZERO || add_mod(r, k, N) == ZERO {
            continue;
        }
        let rd = mul_mod(r, d, N);
        let diff = sub_mod(k, rd, N);
        let s = mul_mod(inv_one_plus_d, diff, N);
        if s == ZERO {
            continue;
        }
        let mut sig = [0u8; 64];
        sig[..32].copy_from_slice(&to_be_bytes(r));
        sig[32..].copy_from_slice(&to_be_bytes(s));
        return Ok(crate::crypto::hex_encode(&sig));
    }
}

pub fn verify(pub_hex: &str, user_id: &str, msg: &[u8], sig_hex: &str) -> bool {
    let Ok((px, py)) = parse_pub(pub_hex) else {
        return false;
    };
    let Ok(sig) = crate::crypto::hex_decode(sig_hex) else {
        return false;
    };
    if sig.len() != 64 {
        return false;
    }
    let r = from_be_bytes(sig[..32].try_into().unwrap());
    let s = from_be_bytes(sig[32..].try_into().unwrap());
    if r == ZERO || ge(r, N) || s == ZERO || ge(s, N) {
        return false;
    }
    let t = add_mod(r, s, N);
    if t == ZERO {
        return false;
    }
    let za = compute_za(user_id, px, py);
    let e = hash_msg_e(&za, msg);
    let p1 = scalar_mul(s, GX, GY);
    let Some((x2, y2)) = scalar_mul(t, px, py).to_affine() else {
        return false;
    };
    let Some((x1, _)) = jac_add_affine(p1, x2, y2).to_affine() else {
        return false;
    };
    let rr = add_mod(e, reduce_once(x1, N), N);
    rr == r
}
