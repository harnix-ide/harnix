//! 插件操作防篡改加密审计日志（复用 `TamperEvidentAuditLog` 单写者与脱敏规则）。

use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;
use std::sync::Mutex;
#[cfg(test)]
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(test)]
use harnix_agent::audit::DecryptedAuditRecord;
use harnix_agent::audit::{AuditVerificationReport, TamperEvidentAuditLog};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::PluginError;

const AUDIT_LOG_FILENAME: &str = "plugin-audit.jsonl";
const AUDIT_CHECKPOINT_FILENAME: &str = "plugin-audit.ckpt";
const AUDIT_KEY_FILENAME: &str = "plugin-audit.key";
const CHECKPOINT_INTERVAL: u64 = 1;

/// 敏感字段名黑名单：审计记录绝不写入票据、凭据、本地证明或模板正文。
const FORBIDDEN_KEYS: &[&str] = &[
    "ticket",
    "local_proof",
    "token",
    "secret",
    "api_key",
    "password",
    "authorization",
    "template",
    "prompt",
    "body",
    "content",
    "source_content",
];

/// 插件审计单写者封装。
pub struct AuditJournal {
    log: Mutex<TamperEvidentAuditLog>,
    #[cfg(test)]
    fail_next: AtomicBool,
}

impl AuditJournal {
    /// 打开或初始化 `<home>/plugins/audit` 下的防篡改审计日志。
    pub fn open(home: &Path) -> Result<Self, PluginError> {
        let dir = home.join("plugins").join("audit");
        let log_path = dir.join(AUDIT_LOG_FILENAME);
        let ckpt_path = dir.join(AUDIT_CHECKPOINT_FILENAME);
        let key_path = dir.join(AUDIT_KEY_FILENAME);
        let log = TamperEvidentAuditLog::open(log_path, ckpt_path, &key_path, CHECKPOINT_INTERVAL)
            .map_err(|e| {
                PluginError::new("AUDIT_INIT_FAILED", format!("打开插件审计日志失败: {e}"))
            })?;
        Ok(Self {
            log: Mutex::new(log),
            #[cfg(test)]
            fail_next: AtomicBool::new(false),
        })
    }

    /// 审计日志文件路径（仅用于测试核对磁盘不含明文秘密）。
    #[cfg(test)]
    pub fn log_path(&self) -> PathBuf {
        self.log.lock().unwrap().log_path().to_path_buf()
    }

    /// 注入下一次审计写入失败（高风险前置审计失败必须阻断副作用）。
    #[cfg(test)]
    pub fn inject_next_failure(&self) {
        self.fail_next.store(true, Ordering::SeqCst);
    }

    /// 记录插件动作、工作区摘要与参数摘要（自动剔除敏感字段并走脱敏加密落盘）。
    pub fn record(
        &self,
        event_type: &str,
        user_id: &str,
        workspace_root: &Path,
        plugin_id: &str,
        outcome: &str,
        params: Value,
    ) -> Result<(), PluginError> {
        #[cfg(test)]
        if self.fail_next.swap(false, Ordering::SeqCst) {
            return Err(PluginError::new(
                "AUDIT_WRITE_FAILED",
                "审计日志前置写入失败，已阻断本次插件变更",
            ));
        }

        let ws_hash = sha256_hex(workspace_root.to_string_lossy().as_bytes());
        let params_digest = sha256_hex(params.to_string().as_bytes());
        let safe_params = sanitize_params(&params);

        let payload = json!({
            "user_id": user_id,
            "workspace_hash": ws_hash,
            "plugin_id": plugin_id,
            "outcome": outcome,
            "params_sha256": params_digest,
            "summary": safe_params,
        });

        let mut guard = self
            .log
            .lock()
            .map_err(|_| PluginError::new("AUDIT_LOCK_POISONED", "审计锁异常"))?;
        guard.append(event_type, plugin_id, payload).map_err(|e| {
            PluginError::new("AUDIT_WRITE_FAILED", format!("写入插件审计失败: {e}"))
        })?;
        Ok(())
    }

    /// 校验审计链完整性。
    pub fn verify(&self) -> AuditVerificationReport {
        self.log.lock().unwrap().verify()
    }

    /// 读取全部解密后的脱敏记录。
    #[cfg(test)]
    pub fn read_decrypted(&self) -> Result<Vec<DecryptedAuditRecord>, PluginError> {
        self.log
            .lock()
            .unwrap()
            .read_decrypted_records()
            .map_err(|e| PluginError::new("AUDIT_READ_FAILED", format!("读取审计记录失败: {e}")))
    }
}

fn sanitize_params(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                let lower = k.to_ascii_lowercase();
                if FORBIDDEN_KEYS.iter().any(|bad| lower.contains(bad)) {
                    continue;
                }
                out.insert(k.clone(), sanitize_params(v));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(sanitize_params).collect()),
        other => other.clone(),
    }
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let p = std::env::temp_dir().join(format!(
                "harnix-plugin-journal-{tag}-{}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn audit_failure() {
        let tmp = TempDir::new("audit-failure");
        let journal = AuditJournal::open(tmp.path()).unwrap();
        let ws = tmp.path().join("ws");
        fs::create_dir_all(&ws).unwrap();

        let writes = AtomicUsize::new(0);
        journal.inject_next_failure();
        let res = journal
            .record(
                "plugin_install_begin",
                "alice",
                &ws,
                "acme.review",
                "pending",
                json!({"action": "install_enable"}),
            )
            .map(|()| {
                writes.fetch_add(1, Ordering::SeqCst);
            });
        assert!(res.is_err());
        assert_eq!(writes.load(Ordering::SeqCst), 0);

        // 正常记录时必须剔除票据/模板并脱敏秘密字符串
        let secret = "sk-test-plugin-secret-9988776655";
        journal
            .record(
                "plugin_install_commit",
                "alice",
                &ws,
                "acme.review",
                "ok",
                json!({
                    "ticket": "tkt-secret-ticket",
                    "local_proof": "proof-secret",
                    "template": "REVIEW_IMPACT_BODY",
                    "note": format!("leaked {secret}"),
                    "version": "1.0.0",
                }),
            )
            .unwrap();

        let report = journal.verify();
        assert!(report.ok, "{}", report.summary);

        let raw_disk = fs::read_to_string(journal.log_path()).unwrap();
        assert!(!raw_disk.contains(secret));
        assert!(!raw_disk.contains("tkt-secret-ticket"));
        assert!(!raw_disk.contains("proof-secret"));
        assert!(!raw_disk.contains("REVIEW_IMPACT_BODY"));

        let decrypted = journal.read_decrypted().unwrap();
        assert_eq!(decrypted.len(), 1);
        let serialized = serde_json::to_string(&decrypted).unwrap();
        assert!(!serialized.contains(secret));
        assert!(!serialized.contains("tkt-secret-ticket"));
        assert!(!serialized.contains("proof-secret"));
        assert!(!serialized.contains("REVIEW_IMPACT_BODY"));
        assert!(serialized.contains("1.0.0"));
    }
}
