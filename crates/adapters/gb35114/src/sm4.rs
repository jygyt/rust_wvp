//! Pure-Rust GM/T 0002-2012 SM4 128-bit block cipher (CBC & CTR modes).
//! S-box is computed directly over GF(2^8) mod x^8+x^7+x^6+x^5+x^4+x^2+1 (0x1f5).

const FK: [u32; 4] = [0xa3b1_bac6, 0x56aa_3350, 0x677d_9197, 0xb270_22dc];

#[inline]
fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            p ^= a;
        }
        let hi = a & 0x80;
        a <<= 1;
        if hi != 0 {
            a ^= 0xf5;
        }
        b >>= 1;
    }
    p
}

#[inline]
fn gf_inv(a: u8) -> u8 {
    if a == 0 {
        return 0;
    }
    // a^254 in GF(2^8)
    let mut res = 1u8;
    let mut base = a;
    let mut exp = 254u8;
    while exp > 0 {
        if (exp & 1) != 0 {
            res = gf_mul(res, base);
        }
        base = gf_mul(base, base);
        exp >>= 1;
    }
    res
}

#[inline]
fn affine(x: u8) -> u8 {
    // GM/T 0002-2012 matrix A with vector C = 0xd3 (MSB-first convention)
    let mut out = 0xd3u8;
    for i in 0..8 {
        let r = 0xa7u8.rotate_left(i as u32);
        let bit = (x & r).count_ones() & 1;
        out ^= (bit as u8) << i;
    }
    out
}

#[inline]
fn sbox(x: u8) -> u8 {
    affine(gf_inv(affine(x)))
}

#[inline]
fn tau(a: u32) -> u32 {
    let b = a.to_be_bytes();
    u32::from_be_bytes([sbox(b[0]), sbox(b[1]), sbox(b[2]), sbox(b[3])])
}

#[inline]
fn l_data(b: u32) -> u32 {
    b ^ b.rotate_left(2) ^ b.rotate_left(10) ^ b.rotate_left(18) ^ b.rotate_left(24)
}

#[inline]
fn l_key(b: u32) -> u32 {
    b ^ b.rotate_left(13) ^ b.rotate_left(23)
}

fn ck(i: usize) -> u32 {
    let mut bytes = [0u8; 4];
    for (j, b) in bytes.iter_mut().enumerate() {
        *b = (((4 * i + j) * 7) % 256) as u8;
    }
    u32::from_be_bytes(bytes)
}

fn expand_keys(key: &[u8; 16]) -> [u32; 32] {
    let mut k = [0u32; 4];
    for i in 0..4 {
        let chunk: [u8; 4] = key[i * 4..i * 4 + 4].try_into().unwrap();
        k[i] = u32::from_be_bytes(chunk) ^ FK[i];
    }
    let mut rk = [0u32; 32];
    for (i, slot) in rk.iter_mut().enumerate() {
        let next = k[0] ^ l_key(tau(k[1] ^ k[2] ^ k[3] ^ ck(i)));
        *slot = next;
        k = [k[1], k[2], k[3], next];
    }
    rk
}

fn crypt_with_keys(rk: &[u32; 32], block: &[u8; 16]) -> [u8; 16] {
    let mut x = [
        u32::from_be_bytes(block[0..4].try_into().unwrap()),
        u32::from_be_bytes(block[4..8].try_into().unwrap()),
        u32::from_be_bytes(block[8..12].try_into().unwrap()),
        u32::from_be_bytes(block[12..16].try_into().unwrap()),
    ];
    for &r in rk {
        let next = x[0] ^ l_data(tau(x[1] ^ x[2] ^ x[3] ^ r));
        x = [x[1], x[2], x[3], next];
    }
    let mut out = [0u8; 16];
    for i in 0..4 {
        out[i * 4..i * 4 + 4].copy_from_slice(&x[3 - i].to_be_bytes());
    }
    out
}

pub fn encrypt_block(key: &[u8; 16], block: &[u8; 16]) -> [u8; 16] {
    let rk = expand_keys(key);
    crypt_with_keys(&rk, block)
}

pub fn decrypt_block(key: &[u8; 16], block: &[u8; 16]) -> [u8; 16] {
    let mut rk = expand_keys(key);
    rk.reverse();
    crypt_with_keys(&rk, block)
}

pub fn cbc_encrypt(key: &[u8; 16], iv: &[u8; 16], plaintext: &[u8]) -> Vec<u8> {
    let pad = 16 - (plaintext.len() % 16);
    let mut data = Vec::with_capacity(plaintext.len() + pad);
    data.extend_from_slice(plaintext);
    data.resize(plaintext.len() + pad, pad as u8);

    let rk = expand_keys(key);
    let mut prev = *iv;
    let mut out = Vec::with_capacity(data.len());
    for chunk in data.as_chunks::<16>().0 {
        let mut blk = *chunk;
        for (b, p) in blk.iter_mut().zip(prev.iter()) {
            *b ^= *p;
        }
        let ct = crypt_with_keys(&rk, &blk);
        out.extend_from_slice(&ct);
        prev = ct;
    }
    out
}

pub fn cbc_decrypt(key: &[u8; 16], iv: &[u8; 16], ciphertext: &[u8]) -> Result<Vec<u8>, String> {
    if ciphertext.is_empty() || !ciphertext.len().is_multiple_of(16) {
        return Err("invalid SM4-CBC ciphertext length".into());
    }
    let mut rk = expand_keys(key);
    rk.reverse();
    let mut prev = *iv;
    let mut out = Vec::with_capacity(ciphertext.len());
    for chunk in ciphertext.as_chunks::<16>().0 {
        let mut blk = crypt_with_keys(&rk, chunk);
        for (b, p) in blk.iter_mut().zip(prev.iter()) {
            *b ^= *p;
        }
        out.extend_from_slice(&blk);
        prev = *chunk;
    }
    let pad = *out.last().unwrap_or(&0) as usize;
    if pad == 0 || pad > 16 || pad > out.len() {
        return Err("invalid PKCS#7 padding".into());
    }
    if out[out.len() - pad..].iter().any(|&b| b as usize != pad) {
        return Err("corrupt PKCS#7 padding".into());
    }
    out.truncate(out.len() - pad);
    Ok(out)
}

pub fn ctr_xor(key: &[u8; 16], nonce: &[u8; 16], input: &[u8]) -> Vec<u8> {
    let rk = expand_keys(key);
    let mut out = Vec::with_capacity(input.len());
    let base_hi = u64::from_be_bytes(nonce[0..8].try_into().unwrap());
    let base_lo = u64::from_be_bytes(nonce[8..16].try_into().unwrap());
    for (idx, chunk) in input.chunks(16).enumerate() {
        let lo = base_lo.wrapping_add(idx as u64);
        let hi = base_hi.wrapping_add(u64::from(lo < base_lo));
        let mut ctr = [0u8; 16];
        ctr[0..8].copy_from_slice(&hi.to_be_bytes());
        ctr[8..16].copy_from_slice(&lo.to_be_bytes());
        let ks = crypt_with_keys(&rk, &ctr);
        for (b, k) in chunk.iter().zip(ks.iter()) {
            out.push(*b ^ *k);
        }
    }
    out
}
