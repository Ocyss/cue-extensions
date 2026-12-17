//! Pure-Rust implementation of 115's `proapi.115.com/app/chrome/downurl` RSA + XOR cipher.
//!
//! Uses 1024-bit RSA (PKCS#1 v1.5 block size 128, max chunk 117) and 115's dual-pass XOR
//! obfuscation (`g_key_l` + `g_kts`), compatible with `wasm32-wasip2` without any C dependencies.

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use md5::{Digest, Md5};
use num_bigint::BigUint;

const RSA_BLOCK_SIZE: usize = 128;
const RSA_MAX_CHUNK: usize = RSA_BLOCK_SIZE - 11;
const RSA_E: u32 = 0x10001;

/// 1024-bit RSA public modulus used by 115's `chrome/downurl` endpoint.
const RSA_MODULUS_BYTES: [u8; 128] = [
    0x86, 0x86, 0x98, 0x0c, 0x0f, 0x5a, 0x24, 0xc4, 0xb9, 0xd4, 0x30, 0x20, 0xcd, 0x2c, 0x22, 0x70,
    0x3f, 0xf3, 0xf4, 0x50, 0x75, 0x65, 0x29, 0x05, 0x8b, 0x1c, 0xf8, 0x8f, 0x09, 0xb8, 0x60, 0x21,
    0x36, 0x47, 0x71, 0x98, 0xa6, 0xe2, 0x68, 0x31, 0x49, 0x65, 0x9b, 0xd1, 0x22, 0xc3, 0x35, 0x92,
    0xfd, 0xb5, 0xad, 0x47, 0x94, 0x4a, 0xd1, 0xea, 0x4d, 0x36, 0xc6, 0xb1, 0x72, 0xaa, 0xd6, 0x33,
    0x8c, 0x3b, 0xb6, 0xac, 0x62, 0x27, 0x50, 0x2d, 0x01, 0x09, 0x93, 0xac, 0x96, 0x7d, 0x1a, 0xef,
    0x00, 0xf0, 0xc8, 0xe0, 0x38, 0xde, 0x2e, 0x4d, 0x3b, 0xc2, 0xec, 0x36, 0x8a, 0xf2, 0xe9, 0xf1,
    0x0a, 0x6f, 0x1e, 0xda, 0x4f, 0x72, 0x62, 0xf1, 0x36, 0x42, 0x0c, 0x07, 0xc3, 0x31, 0xb8, 0x71,
    0xbf, 0x13, 0x9f, 0x74, 0xf3, 0x01, 0x0e, 0x3c, 0x4f, 0xe5, 0x7d, 0xf3, 0xaf, 0xb7, 0x16, 0x83,
];

const G_KEY_L: [u8; 12] = [
    0x78, 0x06, 0xad, 0x4c, 0x33, 0x86, 0x5d, 0x18, 0x4c, 0x01, 0x3f, 0x46,
];

const G_KTS: [u8; 144] = [
    0xf0, 0xe5, 0x69, 0xae, 0xbf, 0xdc, 0xbf, 0x8a, 0x1a, 0x45, 0xe8, 0xbe, 0x7d, 0xa6, 0x73, 0xb8,
    0xde, 0x8f, 0xe7, 0xc4, 0x45, 0xda, 0x86, 0xc4, 0x9b, 0x64, 0x8b, 0x14, 0x6a, 0xb4, 0xf1, 0xaa,
    0x38, 0x01, 0x35, 0x9e, 0x26, 0x69, 0x2c, 0x86, 0x00, 0x6b, 0x4f, 0xa5, 0x36, 0x34, 0x62, 0xa6,
    0x2a, 0x96, 0x68, 0x18, 0xf2, 0x4a, 0xfd, 0xbd, 0x6b, 0x97, 0x8f, 0x4d, 0x8f, 0x89, 0x13, 0xb7,
    0x6c, 0x8e, 0x93, 0xed, 0x0e, 0x0d, 0x48, 0x3e, 0xd7, 0x2f, 0x88, 0xd8, 0xfe, 0xfe, 0x7e, 0x86,
    0x50, 0x95, 0x4f, 0xd1, 0xeb, 0x83, 0x26, 0x34, 0xdb, 0x66, 0x7b, 0x9c, 0x7e, 0x9d, 0x7a, 0x81,
    0x32, 0xea, 0xb6, 0x33, 0xde, 0x3a, 0xa9, 0x59, 0x34, 0x66, 0x3b, 0xaa, 0xba, 0x81, 0x60, 0x48,
    0xb9, 0xd5, 0x81, 0x9c, 0xf8, 0x6c, 0x84, 0x77, 0xff, 0x54, 0x78, 0x26, 0x5f, 0xbe, 0xe8, 0x1e,
    0x36, 0x9f, 0x34, 0x80, 0x5c, 0x45, 0x2c, 0x9b, 0x76, 0xd5, 0x1b, 0x8f, 0xcc, 0xc3, 0xb8, 0xf5,
];

/// Derives a 16-byte per-request key from a timestamp / seed without requiring OS randomness.
pub fn derive_rand_key(seed: i64) -> [u8; 16] {
    let mut hasher = Md5::new();
    hasher.update(format!("!@###@#{seed}DFDR@#@#").as_bytes());
    let digest = hasher.finalize();
    let mut out = [0u8; 16];
    out.copy_from_slice(&digest[..16]);
    out
}

/// Derives an `sk_len`-byte XOR key (4 or 12 bytes) from a 16-byte `rand_key` via `G_KTS`.
pub fn rsa_gen_key(rand_key: &[u8; 16], sk_len: usize) -> Vec<u8> {
    let mut xor_key = vec![0u8; sk_len];
    let mut length = sk_len * (sk_len - 1);
    let mut index = 0usize;
    for i in 0..sk_len {
        let x = rand_key[i].wrapping_add(G_KTS[index]);
        xor_key[i] = G_KTS[length] ^ x;
        length = length.saturating_sub(sk_len);
        index += sk_len;
    }
    xor_key
}

/// 115's aligned XOR routine:
/// - Leading `len & 3` bytes are XORed against `key[0..rem]`.
/// - Remaining bytes are XORed in `key.len()`-sized chunks starting from `key[0]`.
pub fn xor115(src: &[u8], key: &[u8]) -> Vec<u8> {
    if key.is_empty() {
        return src.to_vec();
    }
    let mut out = Vec::with_capacity(src.len());
    let rem = src.len() & 0b11;
    for i in 0..rem {
        out.push(src[i] ^ key[i % key.len()]);
    }
    let mut pos = rem;
    while pos < src.len() {
        let end = (pos + key.len()).min(src.len());
        for (j, &b) in src[pos..end].iter().enumerate() {
            out.push(b ^ key[j]);
        }
        pos = end;
    }
    out
}

fn pad_pkcs1_v1_5(chunk: &[u8]) -> [u8; RSA_BLOCK_SIZE] {
    let mut block = [0u8; RSA_BLOCK_SIZE];
    let pad_len = RSA_BLOCK_SIZE - 3 - chunk.len();
    block[0] = 0x00;
    block[1] = 0x02;
    block[2..2 + pad_len].fill(0x02);
    block[2 + pad_len] = 0x00;
    block[3 + pad_len..].copy_from_slice(chunk);
    block
}

fn rsa_encrypt_with_pubkey(plain: &[u8]) -> Vec<u8> {
    let n = BigUint::from_bytes_be(&RSA_MODULUS_BYTES);
    let e = BigUint::from(RSA_E);
    let mut out = Vec::with_capacity(plain.len().div_ceil(RSA_MAX_CHUNK) * RSA_BLOCK_SIZE);
    for chunk in plain.chunks(RSA_MAX_CHUNK) {
        let padded = pad_pkcs1_v1_5(chunk);
        let m = BigUint::from_bytes_be(&padded);
        let c = m.modpow(&e, &n);
        let bytes = c.to_bytes_be();
        if bytes.len() < RSA_BLOCK_SIZE {
            out.resize(out.len() + (RSA_BLOCK_SIZE - bytes.len()), 0);
        }
        out.extend_from_slice(&bytes);
    }
    out
}

fn rsa_decrypt_with_pubkey(cipher: &[u8]) -> Result<Vec<u8>, String> {
    if cipher.is_empty() || !cipher.len().is_multiple_of(RSA_BLOCK_SIZE) {
        return Err(format!(
            "invalid RSA ciphertext length: {} (expected multiple of {RSA_BLOCK_SIZE})",
            cipher.len()
        ));
    }
    let n = BigUint::from_bytes_be(&RSA_MODULUS_BYTES);
    let e = BigUint::from(RSA_E);
    let mut out = Vec::with_capacity(cipher.len());
    for block in cipher.chunks(RSA_BLOCK_SIZE) {
        let c = BigUint::from_bytes_be(block);
        let m = c.modpow(&e, &n);
        let bytes = m.to_bytes_be();
        let Some(sep) = bytes.iter().position(|&b| b == 0x00) else {
            return Err("invalid RSA PKCS#1 padding: missing 0x00 separator".to_owned());
        };
        out.extend_from_slice(&bytes[sep + 1..]);
    }
    Ok(out)
}

/// Encodes a request JSON payload (e.g. `{"pickcode":"..."}`) for `proapi.115.com/app/chrome/downurl`.
/// Returns Base64-encoded ciphertext to be URL-encoded into the `data=` form parameter.
pub fn m115_encode(plaintext: &[u8], rand_key: &[u8; 16]) -> String {
    let key4 = rsa_gen_key(rand_key, 4);
    let mut tmp = xor115(plaintext, &key4);
    tmp.reverse();
    let masked = xor115(&tmp, &G_KEY_L);

    let mut payload = Vec::with_capacity(16 + masked.len());
    payload.extend_from_slice(rand_key);
    payload.extend_from_slice(&masked);

    let encrypted = rsa_encrypt_with_pubkey(&payload);
    BASE64.encode(encrypted)
}

/// Decodes the Base64 `data` field returned by `proapi.115.com/app/chrome/downurl`.
pub fn m115_decode(b64_cipher: &str, client_rand_key: &[u8; 16]) -> Result<Vec<u8>, String> {
    let raw = BASE64
        .decode(b64_cipher.trim())
        .map_err(|e| format!("base64 decode failed: {e}"))?;
    let decrypted = rsa_decrypt_with_pubkey(&raw)?;
    if decrypted.len() < 16 {
        return Err(format!(
            "decrypted payload too short: {} bytes",
            decrypted.len()
        ));
    }
    let mut server_rand_key = [0u8; 16];
    server_rand_key.copy_from_slice(&decrypted[..16]);
    let key12 = rsa_gen_key(&server_rand_key, 12);
    let mut tmp = xor115(&decrypted[16..], &key12);
    tmp.reverse();
    let key4 = rsa_gen_key(client_rand_key, 4);
    Ok(xor115(&tmp, &key4))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_rand_key_matches_known_reference_vector() {
        let key4 = rsa_gen_key(&[0u8; 16], 4);
        assert_eq!(key4, vec![0x8d, 0xa5, 0xa5, 0x8d]);
    }

    #[test]
    fn xor115_is_involution_for_arbitrary_lengths() {
        let key4 = rsa_gen_key(&[0x12u8; 16], 4);
        let key12 = rsa_gen_key(&[0x34u8; 16], 12);
        for len in [0usize, 1, 2, 3, 4, 5, 11, 12, 13, 27, 64] {
            let input: Vec<u8> = (0..len).map(|i| (i as u8).wrapping_mul(37)).collect();
            assert_eq!(xor115(&xor115(&input, &key4), &key4), input);
            assert_eq!(xor115(&xor115(&input, &key12), &key12), input);
        }
    }

    #[test]
    fn m115_encode_produces_valid_128_byte_rsa_blocks() {
        let key = derive_rand_key(1_700_000_000);
        let encoded = m115_encode(br#"{"pickcode":"abc1234567890"}"#, &key);
        let raw = BASE64.decode(&encoded).expect("valid base64");
        assert_eq!(raw.len(), RSA_BLOCK_SIZE);
    }

    #[test]
    fn m115_decode_rejects_truncated_ciphertext() {
        let key = derive_rand_key(42);
        let err = m115_decode(&BASE64.encode([1u8, 2, 3]), &key).unwrap_err();
        assert!(err.contains("multiple of 128"));
    }
}
