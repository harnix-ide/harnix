//! 防篡改审计日志：写入前秘密脱敏、静态认证加密、SHA-256 哈希链、外部签名检查点与水印导出（D61 / D67）。

use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::crypto::{
    constant_time_eq, decrypt_at_rest, encrypt_at_rest, hmac_sha256_hex, load_or_create_key,
    sha256_hex,
};
use crate::permissions::now_unix_ms;

const GENESIS_PREV_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// 磁盘加密 JSONL 行结构。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditDiskEntry {
    pub seq: u64,
    pub timestamp_ms: u64,
    pub event_type: String,
    pub task_id: String,
    pub prev_hash: String,
    pub ciphertext: String,
    pub entry_hash: String,
}

/// 独立存储于审计日志链之外的签名检查点（防尾部截断攻击）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditCheckpoint {
    pub seq: u64,
    pub entry_hash: String,
    pub updated_ms: u64,
    pub signature: String,
}

/// 审计链与检查点校验结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditVerificationReport {
    pub ok: bool,
    pub entry_count: u64,
    pub head_seq: u64,
    pub head_hash: String,
    pub checkpoint_seq: u64,
    pub summary: String,
}

/// 单条解密后的审计明文（所有秘密已在落盘前替换为 HMAC 指纹）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecryptedAuditRecord {
    pub seq: u64,
    pub timestamp_ms: u64,
    pub event_type: String,
    pub task_id: String,
    pub prev_hash: String,
    pub entry_hash: String,
    pub payload: Value,
}

/// 审计日志秘密脱敏器（零明文落盘，保留 HMAC 指纹便于关联审计事件）。
pub struct SecretRedactor;

impl SecretRedactor {
    pub fn redact_text(input: &str, key: &[u8; 32]) -> String {
        let mut out = input.to_string();

        // 1. 清除 PEM 私钥整块
        while let Some(begin) = out.find("-----BEGIN ") {
            if let Some(end_rel) = out[begin..].find("-----END ") {
                let end_line_end = out[begin + end_rel..]
                    .find('\n')
                    .map(|off| begin + end_rel + off + 1)
                    .unwrap_or(out.len());
                let fp = &hmac_sha256_hex(key, &out.as_bytes()[begin..end_line_end])[..12];
                out.replace_range(begin..end_line_end, &format!("[REDACTED:pem_hmac={fp}]"));
            } else {
                let fp = &hmac_sha256_hex(key, &out.as_bytes()[begin..])[..12];
                out.replace_range(begin.., &format!("[REDACTED:pem_hmac={fp}]"));
                break;
            }
        }

        // 2. 替换常见 API Key / Token 前缀片段
        for prefix in [
            "sk-ant-",
            "sk-proj-",
            "sk-",
            "ghp_",
            "gho_",
            "github_pat_",
            "AKIA",
            "AIza",
            "xoxb-",
            "xoxp-",
        ] {
            out = redact_prefixed_tokens(&out, prefix, key);
        }

        // 3. 替换 Bearer <token> 与 KEY=VALUE / TOKEN=VALUE / SECRET=VALUE / PASSWORD=VALUE
        out = redact_bearer_and_kv(&out, key);
        out
    }

    pub fn redact_json(val: &Value, key: &[u8; 32]) -> Value {
        match val {
            Value::String(s) => Value::String(Self::redact_text(s, key)),
            Value::Array(arr) => {
                Value::Array(arr.iter().map(|v| Self::redact_json(v, key)).collect())
            }
            Value::Object(map) => {
                let mut new_map = serde_json::Map::new();
                for (k, v) in map {
                    let lower_k = k.to_ascii_lowercase();
                    if (lower_k.contains("api_key")
                        || lower_k.contains("secret")
                        || lower_k.contains("password")
                        || lower_k.ends_with("_token")
                        || lower_k == "authorization")
                        && let Value::String(raw_secret) = v
                        && !raw_secret.is_empty()
                    {
                        let fp = &hmac_sha256_hex(key, raw_secret.as_bytes())[..12];
                        new_map.insert(k.clone(), Value::String(format!("[REDACTED:hmac={fp}]")));
                        continue;
                    }
                    new_map.insert(k.clone(), Self::redact_json(v, key));
                }
                Value::Object(new_map)
            }
            other => other.clone(),
        }
    }
}

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '=' | '+')
}

fn redact_prefixed_tokens(input: &str, prefix: &str, key: &[u8; 32]) -> String {
    let mut result = String::with_capacity(input.len());
    let mut cursor = 0usize;
    while let Some(rel) = input[cursor..].find(prefix) {
        let start = cursor + rel;
        result.push_str(&input[cursor..start]);

        // 避免误伤已经脱敏或更长标识符中间的匹配（如 test_sk- 仅当边界合法或明确 token 长度>=12）
        let rest = &input[start..];
        let tok_len = rest
            .char_indices()
            .take_while(|(_, c)| is_token_char(*c))
            .last()
            .map(|(i, c)| i + c.len_utf8())
            .unwrap_or(0);

        if tok_len >= prefix.len() + 8 {
            let secret = &rest[..tok_len];
            let fp = &hmac_sha256_hex(key, secret.as_bytes())[..12];
            result.push_str(&format!("[REDACTED:hmac={fp}]"));
            cursor = start + tok_len;
        } else {
            result.push_str(prefix);
            cursor = start + prefix.len();
        }
    }
    result.push_str(&input[cursor..]);
    result
}

fn redact_bearer_and_kv(input: &str, key: &[u8; 32]) -> String {
    let mut lines = Vec::new();
    for line in input.split_inclusive('\n') {
        let mut s = line.to_string();
        for marker in ["Bearer ", "bearer "] {
            while let Some(pos) = s.find(marker) {
                let after = pos + marker.len();
                let tok_len = s[after..]
                    .char_indices()
                    .take_while(|(_, c)| is_token_char(*c) && *c != '=')
                    .last()
                    .map(|(i, c)| i + c.len_utf8())
                    .unwrap_or(0);
                if tok_len >= 6 && !s[after..].starts_with("[REDACTED:") {
                    let fp = &hmac_sha256_hex(key, &s.as_bytes()[after..after + tok_len])[..12];
                    s.replace_range(after..after + tok_len, &format!("[REDACTED:hmac={fp}]"));
                } else {
                    break;
                }
            }
        }
        for kv_key in ["API_KEY=", "SECRET=", "PASSWORD=", "TOKEN="] {
            if let Some(pos) = s.find(kv_key) {
                let val_start = pos + kv_key.len();
                let val_len = s[val_start..]
                    .char_indices()
                    .take_while(|(_, c)| !c.is_whitespace() && *c != '"' && *c != '\'')
                    .last()
                    .map(|(i, c)| i + c.len_utf8())
                    .unwrap_or(0);
                if val_len >= 4 && !s[val_start..].starts_with("[REDACTED:") {
                    let fp =
                        &hmac_sha256_hex(key, &s.as_bytes()[val_start..val_start + val_len])[..12];
                    s.replace_range(
                        val_start..val_start + val_len,
                        &format!("[REDACTED:hmac={fp}]"),
                    );
                }
            }
        }
        lines.push(s);
    }
    lines.concat()
}

/// 独立审计日志与外部签名检查点管理器（D61 / D67）。
pub struct TamperEvidentAuditLog {
    log_path: PathBuf,
    checkpoint_path: PathBuf,
    key: [u8; 32],
    checkpoint_interval: u64,
    next_seq: u64,
    head_hash: String,
}

impl TamperEvidentAuditLog {
    pub fn open(
        log_path: PathBuf,
        checkpoint_path: PathBuf,
        key_path: &Path,
        checkpoint_interval: u64,
    ) -> io::Result<Self> {
        if let Some(p) = log_path.parent() {
            fs::create_dir_all(p)?;
        }
        if let Some(p) = checkpoint_path.parent() {
            fs::create_dir_all(p)?;
        }
        let key = load_or_create_key(key_path)?;
        let (next_seq, head_hash) = scan_tail(&log_path)?;
        Ok(Self {
            log_path,
            checkpoint_path,
            key,
            checkpoint_interval: checkpoint_interval.max(1),
            next_seq,
            head_hash,
        })
    }

    pub fn key_bytes(&self) -> &[u8; 32] {
        &self.key
    }

    pub fn log_path(&self) -> &Path {
        &self.log_path
    }

    pub fn checkpoint_path(&self) -> &Path {
        &self.checkpoint_path
    }

    pub fn head(&self) -> (u64, &str) {
        (self.next_seq.saturating_sub(1), &self.head_hash)
    }

    /// 脱敏 + 静态加密 + 哈希链追加写一条审计事件。
    pub fn append(
        &mut self,
        event_type: &str,
        task_id: &str,
        payload: Value,
    ) -> io::Result<AuditDiskEntry> {
        let redacted = SecretRedactor::redact_json(&payload, &self.key);
        let plain_bytes = serde_json::to_vec(&redacted)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let ciphertext = encrypt_at_rest(&self.key, &plain_bytes)?;

        let seq = self.next_seq;
        let timestamp_ms = now_unix_ms();
        let prev_hash = self.head_hash.clone();
        let entry_hash = compute_entry_hash(
            seq,
            timestamp_ms,
            event_type,
            task_id,
            &prev_hash,
            &ciphertext,
        );

        let entry = AuditDiskEntry {
            seq,
            timestamp_ms,
            event_type: event_type.to_string(),
            task_id: task_id.to_string(),
            prev_hash,
            ciphertext,
            entry_hash: entry_hash.clone(),
        };

        let line = serde_json::to_string(&entry)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

        let mut opts = OpenOptions::new();
        opts.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&self.log_path)?;
        writeln!(file, "{line}")?;
        file.flush()?;

        self.next_seq += 1;
        self.head_hash = entry_hash;

        if seq.is_multiple_of(self.checkpoint_interval) {
            self.flush_checkpoint()?;
        }

        Ok(entry)
    }

    /// 把当前链头连同时间戳、HMAC 签名写入独立的外部检查点文件。
    pub fn flush_checkpoint(&self) -> io::Result<Option<AuditCheckpoint>> {
        if self.next_seq <= 1 {
            return Ok(None);
        }
        let seq = self.next_seq - 1;
        let updated_ms = now_unix_ms();
        let msg = format!("ckpt|{seq}|{}|{updated_ms}", self.head_hash);
        let signature = hmac_sha256_hex(&self.key, msg.as_bytes());
        let ckpt = AuditCheckpoint {
            seq,
            entry_hash: self.head_hash.clone(),
            updated_ms,
            signature,
        };
        let bytes = serde_json::to_vec_pretty(&ckpt)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let tmp = self.checkpoint_path.with_extension("ckpt.tmp");
        fs::write(&tmp, bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
        }
        fs::rename(&tmp, &self.checkpoint_path)?;
        Ok(Some(ckpt))
    }

    /// 校验全量审计链与外部签名检查点（可同时检出中间篡改与尾部截断）。
    pub fn verify(&self) -> AuditVerificationReport {
        let mut expected_seq = 1u64;
        let mut expected_prev = GENESIS_PREV_HASH.to_string();
        let mut last_seq = 0u64;
        let mut last_hash = GENESIS_PREV_HASH.to_string();
        let mut seen_at_ckpt: Option<(u64, String)> = None;

        let ckpt = self.read_checkpoint();
        let (ckpt_seq, ckpt_err) = match &ckpt {
            Ok(Some(c)) => (c.seq, None),
            Ok(None) => (0, None),
            Err(e) => (0, Some(e.clone())),
        };
        if let Some(err) = ckpt_err {
            return AuditVerificationReport {
                ok: false,
                entry_count: 0,
                head_seq: 0,
                head_hash: GENESIS_PREV_HASH.to_string(),
                checkpoint_seq: ckpt_seq,
                summary: err,
            };
        }

        if self.log_path.is_file() {
            let file = match fs::File::open(&self.log_path) {
                Ok(f) => f,
                Err(err) => {
                    return AuditVerificationReport {
                        ok: false,
                        entry_count: 0,
                        head_seq: 0,
                        head_hash: GENESIS_PREV_HASH.to_string(),
                        checkpoint_seq: ckpt_seq,
                        summary: format!("无法打开审计日志: {err}"),
                    };
                }
            };
            let reader = BufReader::new(file);
            for (line_idx, line_res) in reader.lines().enumerate() {
                let line_no = line_idx + 1;
                let Ok(line) = line_res else {
                    return AuditVerificationReport {
                        ok: false,
                        entry_count: last_seq,
                        head_seq: last_seq,
                        head_hash: last_hash,
                        checkpoint_seq: ckpt_seq,
                        summary: format!("第 {line_no} 行读取失败"),
                    };
                };
                if line.trim().is_empty() {
                    continue;
                }
                let entry: AuditDiskEntry = match serde_json::from_str(&line) {
                    Ok(e) => e,
                    Err(e) => {
                        return AuditVerificationReport {
                            ok: false,
                            entry_count: last_seq,
                            head_seq: last_seq,
                            head_hash: last_hash,
                            checkpoint_seq: ckpt_seq,
                            summary: format!("第 {line_no} 行 JSON 损坏（疑似被篡改）: {e}"),
                        };
                    }
                };
                if entry.seq != expected_seq {
                    return AuditVerificationReport {
                        ok: false,
                        entry_count: last_seq,
                        head_seq: last_seq,
                        head_hash: last_hash,
                        checkpoint_seq: ckpt_seq,
                        summary: format!(
                            "第 {line_no} 行 seq={} 与期望 {} 不一致（检测到删改或重排）",
                            entry.seq, expected_seq
                        ),
                    };
                }
                if entry.prev_hash != expected_prev {
                    return AuditVerificationReport {
                        ok: false,
                        entry_count: last_seq,
                        head_seq: last_seq,
                        head_hash: last_hash,
                        checkpoint_seq: ckpt_seq,
                        summary: format!("seq={} prev_hash 断裂（检测到中间条目篡改）", entry.seq),
                    };
                }
                let computed_hash = compute_entry_hash(
                    entry.seq,
                    entry.timestamp_ms,
                    &entry.event_type,
                    &entry.task_id,
                    &entry.prev_hash,
                    &entry.ciphertext,
                );
                if entry.entry_hash != computed_hash {
                    return AuditVerificationReport {
                        ok: false,
                        entry_count: last_seq,
                        head_seq: last_seq,
                        head_hash: last_hash,
                        checkpoint_seq: ckpt_seq,
                        summary: format!(
                            "seq={} entry_hash 校验失败（检测到行内容篡改）",
                            entry.seq
                        ),
                    };
                }
                if let Err(e) = decrypt_at_rest(&self.key, &entry.ciphertext) {
                    return AuditVerificationReport {
                        ok: false,
                        entry_count: last_seq,
                        head_seq: last_seq,
                        head_hash: last_hash,
                        checkpoint_seq: ckpt_seq,
                        summary: format!("seq={} 静态密文解密失败: {e}", entry.seq),
                    };
                }

                if entry.seq == ckpt_seq {
                    seen_at_ckpt = Some((entry.seq, entry.entry_hash.clone()));
                }

                last_seq = entry.seq;
                last_hash = entry.entry_hash;
                expected_prev = last_hash.clone();
                expected_seq += 1;
            }
        }

        if let Ok(Some(c)) = ckpt {
            if last_seq < c.seq {
                return AuditVerificationReport {
                    ok: false,
                    entry_count: last_seq,
                    head_seq: last_seq,
                    head_hash: last_hash,
                    checkpoint_seq: c.seq,
                    summary: format!(
                        "检测到审计日志尾部截断：外部签名检查点记录到 seq={}，当前日志仅到 seq={}",
                        c.seq, last_seq
                    ),
                };
            }
            if seen_at_ckpt
                .as_ref()
                .is_none_or(|(s, h)| *s != c.seq || h != &c.entry_hash)
            {
                return AuditVerificationReport {
                    ok: false,
                    entry_count: last_seq,
                    head_seq: last_seq,
                    head_hash: last_hash,
                    checkpoint_seq: c.seq,
                    summary: format!(
                        "检测到历史重写：日志 seq={} 处的哈希与外部签名检查点不匹配",
                        c.seq
                    ),
                };
            }
        }

        AuditVerificationReport {
            ok: true,
            entry_count: last_seq,
            head_seq: last_seq,
            head_hash: last_hash,
            checkpoint_seq: ckpt_seq,
            summary: format!(
                "校验通过：共 {last_seq} 条加密审计记录，外部检查点 seq={ckpt_seq} 一致"
            ),
        }
    }

    /// 导出脱敏明文 JSONL：必须 `confirmed == true`（二次确认），并附导出者与时间戳水印头。
    pub fn export_jsonl(
        &self,
        confirmed: bool,
        exporter: &str,
        dest_path: &Path,
    ) -> Result<u64, String> {
        if !confirmed {
            return Err("导出明文审计日志需二次确认（confirmed=true），已取消".to_string());
        }
        let report = self.verify();
        if !report.ok {
            return Err(format!("导出中止：审计链校验失败 — {}", report.summary));
        }

        let records = self.read_decrypted_records().map_err(|e| e.to_string())?;
        if let Some(p) = dest_path.parent() {
            fs::create_dir_all(p).map_err(|e| e.to_string())?;
        }
        let exported_ms = now_unix_ms();
        let watermark = json!({
            "_harnix_audit_watermark": true,
            "exporter": exporter,
            "exported_at_ms": exported_ms,
            "entry_count": records.len(),
            "head_seq": report.head_seq,
            "head_hash": report.head_hash,
        });

        let mut lines = String::new();
        lines.push_str(&watermark.to_string());
        lines.push('\n');
        for rec in &records {
            let row = serde_json::to_string(rec).map_err(|e| e.to_string())?;
            lines.push_str(&row);
            lines.push('\n');
        }
        fs::write(dest_path, lines).map_err(|e| e.to_string())?;
        Ok(records.len() as u64)
    }

    pub fn read_decrypted_records(&self) -> io::Result<Vec<DecryptedAuditRecord>> {
        if !self.log_path.is_file() {
            return Ok(Vec::new());
        }
        let file = fs::File::open(&self.log_path)?;
        let reader = BufReader::new(file);
        let mut out = Vec::new();
        for line_res in reader.lines() {
            let line = line_res?;
            if line.trim().is_empty() {
                continue;
            }
            let entry: AuditDiskEntry = serde_json::from_str(&line)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            let plain = decrypt_at_rest(&self.key, &entry.ciphertext)?;
            let payload: Value = serde_json::from_slice(&plain)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            out.push(DecryptedAuditRecord {
                seq: entry.seq,
                timestamp_ms: entry.timestamp_ms,
                event_type: entry.event_type,
                task_id: entry.task_id,
                prev_hash: entry.prev_hash,
                entry_hash: entry.entry_hash,
                payload,
            });
        }
        Ok(out)
    }

    fn read_checkpoint(&self) -> Result<Option<AuditCheckpoint>, String> {
        if !self.checkpoint_path.is_file() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&self.checkpoint_path)
            .map_err(|e| format!("读取外部检查点失败: {e}"))?;
        let ckpt: AuditCheckpoint =
            serde_json::from_str(&raw).map_err(|e| format!("外部检查点格式损坏: {e}"))?;
        let msg = format!("ckpt|{}|{}|{}", ckpt.seq, ckpt.entry_hash, ckpt.updated_ms);
        let expected_sig = hmac_sha256_hex(&self.key, msg.as_bytes());
        if !constant_time_eq(expected_sig.as_bytes(), ckpt.signature.as_bytes()) {
            return Err("外部检查点 HMAC 签名无效（检测到检查点文件篡改）".to_string());
        }
        Ok(Some(ckpt))
    }
}

fn compute_entry_hash(
    seq: u64,
    timestamp_ms: u64,
    event_type: &str,
    task_id: &str,
    prev_hash: &str,
    ciphertext: &str,
) -> String {
    let raw = format!("{seq}|{timestamp_ms}|{event_type}|{task_id}|{prev_hash}|{ciphertext}");
    sha256_hex(raw.as_bytes())
}

fn scan_tail(log_path: &Path) -> io::Result<(u64, String)> {
    if !log_path.is_file() {
        return Ok((1, GENESIS_PREV_HASH.to_string()));
    }
    let file = fs::File::open(log_path)?;
    let reader = BufReader::new(file);
    let mut last_seq = 0u64;
    let mut last_hash = GENESIS_PREV_HASH.to_string();
    for line_res in reader.lines() {
        let line = line_res?;
        if line.trim().is_empty() {
            continue;
        }
        let entry: AuditDiskEntry = serde_json::from_str(&line)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        last_seq = entry.seq;
        last_hash = entry.entry_hash;
    }
    Ok((last_seq + 1, last_hash))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn redaction_encryption_tamper_and_truncation_detection() {
        let uniq = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("harnix-audit-{uniq}"));
        let log_path = base.join("logs").join("audit.jsonl");
        let ckpt_path = base.join("checkpoints").join("head.ckpt.json");
        let key_path = base.join("audit.key");

        let mut audit =
            TamperEvidentAuditLog::open(log_path.clone(), ckpt_path.clone(), &key_path, 2).unwrap();

        audit
            .append(
                "provider_call",
                "t1",
                json!({
                    "api_key": "sk-test-secret-1234567890",
                    "note": "Authorization: Bearer ghp_abcdefghijklmnopqrstuvwxyz123456"
                }),
            )
            .unwrap();
        audit
            .append("tool_exec", "t1", json!({"cmd": "cargo test"}))
            .unwrap();
        audit
            .append("task_done", "t1", json!({"ok": true}))
            .unwrap();
        audit.flush_checkpoint().unwrap();

        // 1. 磁盘文件无明文秘密且明文被认证加密保护
        let raw_disk = fs::read_to_string(&log_path).unwrap();
        assert!(!raw_disk.contains("sk-test-secret-1234567890"));
        assert!(!raw_disk.contains("ghp_abcdefghijklmnopqrstuvwxyz123456"));
        assert!(!raw_disk.contains("cargo test"));

        // 2. 解密记录中同样无明文秘密
        let recs = audit.read_decrypted_records().unwrap();
        assert_eq!(recs.len(), 3);
        let first_str = recs[0].payload.to_string();
        assert!(!first_str.contains("sk-test-secret-1234567890"));
        assert!(!first_str.contains("ghp_abcdefghijklmnopqrstuvwxyz123456"));
        assert!(first_str.contains("[REDACTED:hmac="));

        // 3. 完整链校验通过，导出必须确认且带水印
        assert!(audit.verify().ok);
        let export_path = base.join("export.jsonl");
        assert!(audit.export_jsonl(false, "xqumax", &export_path).is_err());
        let cnt = audit.export_jsonl(true, "xqumax", &export_path).unwrap();
        assert_eq!(cnt, 3);
        let exported = fs::read_to_string(&export_path).unwrap();
        assert!(
            exported
                .lines()
                .next()
                .unwrap()
                .contains("_harnix_audit_watermark")
        );
        assert!(!exported.contains("sk-test-secret-1234567890"));

        // 4. 尾部截断检测：删除最后一条后外部检查点报错
        let mut lines: Vec<&str> = raw_disk.lines().collect();
        let popped = lines.pop().unwrap();
        fs::write(&log_path, format!("{}\n", lines.join("\n"))).unwrap();
        let trunc_report = audit.verify();
        assert!(!trunc_report.ok);
        assert!(trunc_report.summary.contains("截断"));

        // 5. 恢复第三条但篡改第 2 条 event_type
        lines.push(popped);
        let mut l1: Value = serde_json::from_str(lines[1]).unwrap();
        l1["event_type"] = Value::String("tampered".to_string());
        let l1_str = l1.to_string();
        lines[1] = &l1_str;
        fs::write(&log_path, format!("{}\n", lines.join("\n"))).unwrap();
        let tamper_report = audit.verify();
        assert!(!tamper_report.ok);
        assert!(tamper_report.summary.contains("篡改"));

        let _ = fs::remove_dir_all(&base);
    }
}
