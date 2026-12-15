//! 纯安全 Rust 密码学原语：SHA-256、HMAC-SHA256 与静态认证加密（CTR + Encrypt-then-MAC）。

use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::Path;

use sha2::{Digest, Sha256};

/// 计算字节切片的 SHA-256 原始摘要。
pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize().into()
}

/// 计算字节切片的 64 位小写十六进制 SHA-256。
pub fn sha256_hex(data: &[u8]) -> String {
    bytes_to_hex(&sha256_bytes(data))
}

/// 标准 RFC 2104 HMAC-SHA256 实现。
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    const BLOCK_LEN: usize = 64;
    let mut normalized_key = [0u8; BLOCK_LEN];
    if key.len() > BLOCK_LEN {
        let hashed = sha256_bytes(key);
        normalized_key[..32].copy_from_slice(&hashed);
    } else {
        normalized_key[..key.len()].copy_from_slice(key);
    }

    let mut o_key_pad = [0x5cu8; BLOCK_LEN];
    let mut i_key_pad = [0x36u8; BLOCK_LEN];
    for i in 0..BLOCK_LEN {
        o_key_pad[i] ^= normalized_key[i];
        i_key_pad[i] ^= normalized_key[i];
    }

    let mut inner = Sha256::new();
    inner.update(i_key_pad);
    inner.update(data);
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(o_key_pad);
    outer.update(inner_digest);
    outer.finalize().into()
}

/// 计算十六进制 HMAC-SHA256 签名。
pub fn hmac_sha256_hex(key: &[u8], data: &[u8]) -> String {
    bytes_to_hex(&hmac_sha256(key, data))
}

/// 常量时间字节比对，避免时序侧信道。
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    let n = a.len().min(b.len());
    for i in 0..n {
        diff |= usize::from(a[i] ^ b[i]);
    }
    diff == 0
}

/// 字节数组转小写十六进制字符串。
pub fn bytes_to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// 十六进制字符串解码为字节数组。
pub fn hex_to_bytes(hex: &str) -> io::Result<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "十六进制长度必须为偶数",
        ));
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    let raw = hex.as_bytes();
    for &pair in raw.as_chunks::<2>().0 {
        let s = std::str::from_utf8(&pair)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "非法 UTF-8"))?;
        let val = u8::from_str_radix(s, 16)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "非法十六进制字符"))?;
        out.push(val);
    }
    Ok(out)
}

fn generate_keystream_block(enc_key: &[u8; 32], nonce: &[u8; 16], counter: u64) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"harnix-ctr-v1");
    hasher.update(enc_key);
    hasher.update(nonce);
    hasher.update(counter.to_le_bytes());
    hasher.finalize().into()
}

fn apply_ctr_stream(enc_key: &[u8; 32], nonce: &[u8; 16], input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut counter = 0u64;
    for chunk in input.chunks(32) {
        let ks = generate_keystream_block(enc_key, nonce, counter);
        counter = counter.wrapping_add(1);
        for (idx, b) in chunk.iter().enumerate() {
            out.push(b ^ ks[idx]);
        }
    }
    out
}

fn derive_subkeys(master: &[u8; 32]) -> ([u8; 32], [u8; 32]) {
    let enc_key = hmac_sha256(master, b"harnix-audit-enc-subkey");
    let mac_key = hmac_sha256(master, b"harnix-audit-mac-subkey");
    (enc_key, mac_key)
}

/// 静态认证加密（随机 16 字节 nonce + SHA-256-CTR + Encrypt-then-MAC HMAC-SHA256）。
///
/// 编码格式：`v1:<nonce_hex>:<ciphertext_hex>:<mac_hex>`
pub fn encrypt_at_rest(master_key: &[u8; 32], plaintext: &[u8]) -> io::Result<String> {
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce).map_err(|e| io::Error::other(e.to_string()))?;

    let (enc_key, mac_key) = derive_subkeys(master_key);
    let ciphertext = apply_ctr_stream(&enc_key, &nonce, plaintext);

    let mut mac_input = Vec::with_capacity(2 + nonce.len() + ciphertext.len());
    mac_input.extend_from_slice(b"v1");
    mac_input.extend_from_slice(&nonce);
    mac_input.extend_from_slice(&ciphertext);
    let mac = hmac_sha256(&mac_key, &mac_input);

    Ok(format!(
        "v1:{}:{}:{}",
        bytes_to_hex(&nonce),
        bytes_to_hex(&ciphertext),
        bytes_to_hex(&mac)
    ))
}

/// 静态认证解密：先做常量时间 MAC 校验，再解密；任何篡改直接返回 `InvalidData`。
pub fn decrypt_at_rest(master_key: &[u8; 32], token: &str) -> io::Result<Vec<u8>> {
    let mut parts = token.split(':');
    let Some(version) = parts.next() else {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "空密文"));
    };
    let (Some(nonce_hex), Some(ct_hex), Some(mac_hex)) = (parts.next(), parts.next(), parts.next())
    else {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "密文格式不完整"));
    };
    if version != "v1" || parts.next().is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "不支持的密文版本",
        ));
    }

    let nonce_vec = hex_to_bytes(nonce_hex)?;
    let nonce: [u8; 16] = nonce_vec
        .try_into()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "nonce 长度非法"))?;
    let ciphertext = hex_to_bytes(ct_hex)?;
    let mac_bytes = hex_to_bytes(mac_hex)?;

    let (enc_key, mac_key) = derive_subkeys(master_key);
    let mut mac_input = Vec::with_capacity(2 + nonce.len() + ciphertext.len());
    mac_input.extend_from_slice(b"v1");
    mac_input.extend_from_slice(&nonce);
    mac_input.extend_from_slice(&ciphertext);
    let expected_mac = hmac_sha256(&mac_key, &mac_input);

    if !constant_time_eq(&expected_mac, &mac_bytes) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "密文 MAC 校验失败（内容可能被篡改）",
        ));
    }

    Ok(apply_ctr_stream(&enc_key, &nonce, &ciphertext))
}

/// 从磁盘加载 32 字节十六进制主密钥；若不存在则原子生成并设置 `0600` 权限。
pub fn load_or_create_key(path: &Path) -> io::Result<[u8; 32]> {
    if path.is_file() {
        let raw = fs::read_to_string(path)?;
        let decoded = hex_to_bytes(raw.trim())?;
        return decoded
            .try_into()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "密钥文件长度必须为 32 字节"));
    }

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut key = [0u8; 32];
    getrandom::fill(&mut key).map_err(|e| io::Error::other(e.to_string()))?;
    let hex = bytes_to_hex(&key);
    let tmp = path.with_extension("key.tmp");
    fs::write(&tmp, format!("{hex}\n"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    }
    fs::rename(&tmp, path)?;
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_rfc4231_case1() {
        let key = [0x0bu8; 20];
        let data = b"Hi There";
        let digest = hmac_sha256_hex(&key, data);
        assert_eq!(
            digest,
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
    }

    #[test]
    fn at_rest_roundtrip_and_tamper_detection() {
        let key = [0x42u8; 32];
        let plaintext = b"{\"msg\":\"hello agent audit\"}";
        let encrypted = encrypt_at_rest(&key, plaintext).expect("encrypt");
        assert!(!encrypted.contains("hello agent audit"));
        let decrypted = decrypt_at_rest(&key, &encrypted).expect("decrypt");
        assert_eq!(decrypted, plaintext);

        // 篡改密文中的任意字符
        let mut chars: Vec<char> = encrypted.chars().collect();
        let last = chars.len() - 1;
        chars[last] = if chars[last] == '0' { '1' } else { '0' };
        let tampered: String = chars.into_iter().collect();
        assert!(decrypt_at_rest(&key, &tampered).is_err());
    }
}
