//! 插件操作防篡改加密审计日志（复用 `TamperEvidentAuditLog` 单写者与脱敏规则）。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

#[cfg(test)]
use harnix_agent::audit::DecryptedAuditRecord;
use harnix_agent::audit::{AuditVerificationReport, TamperEvidentAuditLog};
use harnix_protocol::{PluginApplyResp, PluginInvokeResp, PluginRequestStatusResp};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::Notify;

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

pub(crate) fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = sha256_bytes(bytes);
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// 业务请求去重键：宿主用户 + 规范工作区根 + 客户端请求号。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RequestKey {
    pub user_id: String,
    pub workspace_root: PathBuf,
    pub request_id: String,
}

/// 业务请求执行状态（管理与调用共用，内存保存；重启丢失后查状态返回 `Unknown`）。
#[derive(Debug, Clone, PartialEq)]
pub enum RequestState {
    Pending,
    CompletedApply(PluginApplyResp),
    CompletedInvoke(PluginInvokeResp),
    Failed { code: String, message: String },
    Unknown,
}

/// `RequestLog::begin` 的准入结果。
#[derive(Debug, Clone, PartialEq)]
pub enum Admission {
    New,
    Existing(RequestState),
}

struct RequestEntry {
    digest: [u8; 32],
    state: RequestState,
    notify: Arc<Notify>,
}

/// 进程内业务请求去重与状态账本（同请求号同摘要幂等复用，同请求号异摘要拒绝）。
#[derive(Default)]
pub struct RequestLog {
    entries: Mutex<BTreeMap<RequestKey, RequestEntry>>,
}

impl RequestLog {
    pub fn new() -> Self {
        Self::default()
    }

    /// 原子登记新业务请求；重复请求按摘要校验后返回原有状态或 `REQUEST_CONFLICT`。
    pub fn begin(&self, key: RequestKey, digest: [u8; 32]) -> Result<Admission, PluginError> {
        if key.request_id.trim().is_empty() {
            return Err(PluginError::new(
                "INVALID_REQUEST_ID",
                "业务请求必须提供非空 request_id",
            ));
        }
        let mut guard = self
            .entries
            .lock()
            .map_err(|_| PluginError::new("REQUEST_LOG_POISONED", "请求账本锁异常"))?;
        if let Some(existing) = guard.get(&key) {
            if existing.digest != digest {
                return Err(PluginError::new(
                    "REQUEST_CONFLICT",
                    format!("请求号 `{}` 已被不同的操作参数占用", key.request_id),
                ));
            }
            return Ok(Admission::Existing(existing.state.clone()));
        }
        guard.insert(
            key,
            RequestEntry {
                digest,
                state: RequestState::Pending,
                notify: Arc::new(Notify::new()),
            },
        );
        Ok(Admission::New)
    }

    /// 结束并保存业务请求的最终结果，同时唤醒等待同请求号的并发调用者。
    pub fn finish(&self, key: &RequestKey, result: RequestState) -> Result<(), PluginError> {
        let mut guard = self
            .entries
            .lock()
            .map_err(|_| PluginError::new("REQUEST_LOG_POISONED", "请求账本锁异常"))?;
        let Some(entry) = guard.get_mut(key) else {
            return Err(PluginError::new(
                "REQUEST_NOT_FOUND",
                format!("请求号 `{}` 不存在", key.request_id),
            ));
        };
        entry.state = result;
        let notify = Arc::clone(&entry.notify);
        drop(guard);
        notify.notify_waiters();
        Ok(())
    }

    /// 只读查询请求状态；记录不存在（如服务重启丢失）返回 `RequestState::Unknown`。
    pub fn status(&self, key: &RequestKey) -> RequestState {
        let Ok(guard) = self.entries.lock() else {
            return RequestState::Unknown;
        };
        guard
            .get(key)
            .map(|e| e.state.clone())
            .unwrap_or(RequestState::Unknown)
    }

    /// 并发重复请求命中 `Pending` 时，事件驱动等待在途登记完成（绝不轮询或固定休眠）。
    pub async fn wait_until_settled(&self, key: &RequestKey) -> RequestState {
        loop {
            let notified = {
                let Ok(guard) = self.entries.lock() else {
                    return RequestState::Unknown;
                };
                let Some(entry) = guard.get(key) else {
                    return RequestState::Unknown;
                };
                if !matches!(entry.state, RequestState::Pending) {
                    return entry.state.clone();
                }
                Arc::clone(&entry.notify).notified_owned()
            };
            notified.await;
        }
    }

    /// 转为协议状态响应。
    pub fn to_status_proto(state: RequestState) -> PluginRequestStatusResp {
        match state {
            RequestState::Pending => PluginRequestStatusResp {
                state: "pending".into(),
                apply: None,
                invoke: None,
                error_code: String::new(),
                error_message: String::new(),
            },
            RequestState::CompletedApply(resp) => PluginRequestStatusResp {
                state: "completed".into(),
                apply: Some(resp),
                invoke: None,
                error_code: String::new(),
                error_message: String::new(),
            },
            RequestState::CompletedInvoke(resp) => PluginRequestStatusResp {
                state: "completed".into(),
                apply: None,
                invoke: Some(resp),
                error_code: String::new(),
                error_message: String::new(),
            },
            RequestState::Failed { code, message } => PluginRequestStatusResp {
                state: "failed".into(),
                apply: None,
                invoke: None,
                error_code: code,
                error_message: message,
            },
            RequestState::Unknown => PluginRequestStatusResp {
                state: "unknown".into(),
                apply: None,
                invoke: None,
                error_code: String::new(),
                error_message: String::new(),
            },
        }
    }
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
