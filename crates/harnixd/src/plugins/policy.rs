//! 只接受宿主配置的公钥。索引和插件清单都不能提供撤销权限。
use super::{
    PluginError,
    store::{Store, atomic_write_file, records::storage},
    verify::{VerifiedPackage, VerifyPolicy, verify_object},
};
use harnix_plugin::{InstallRecord, SourceKind};
use ring::signature::{ED25519, UnparsedPublicKey};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::RwLock,
};
#[derive(Default, Deserialize, Serialize, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct TrustConfig {
    pub rule_key: Vec<u8>,
    pub publishers: BTreeMap<String, Vec<u8>>,
    pub required_publishers: BTreeMap<String, String>,
    pub require_signature: bool,
    pub denied: Vec<Rule>,
}
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub id: String,
    pub source: Option<String>,
    pub digest: Option<String>,
    pub commit: Option<String>,
    pub subdir: Option<String>,
}
impl Rule {
    fn valid(&self) -> bool {
        harnix_plugin::manifest::is_valid_plugin_id(&self.id)
            && (self.source.as_ref().is_some_and(|s| !s.is_empty()) || self.digest.is_some())
            && self.digest.as_ref().is_none_or(|s| {
                s.len() == 64
                    && s.bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            })
            && self.commit.as_ref().is_none_or(|s| {
                matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
            })
    }
    pub fn matches(&self, r: &InstallRecord) -> bool {
        self.id == r.package.id
            && self
                .digest
                .as_ref()
                .is_none_or(|d| d == &r.package.content_sha256)
            && self.source.as_ref().is_none_or(|s| {
                s == &r.package.source
                    || Some(s) == r.source.url.as_ref()
                    || Some(s) == r.source.path.as_ref()
            })
            && self
                .commit
                .as_ref()
                .is_none_or(|v| Some(v) == r.source.commit.as_ref())
            && self
                .subdir
                .as_ref()
                .is_none_or(|v| v == r.subdir.as_deref().unwrap_or(""))
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Signed {
    payload: Vec<u8>,
    signature: Vec<u8>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Feed {
    version: u64,
    issued_ms: u64,
    expires_ms: u64,
    block: Vec<Rule>,
    release: Vec<Rule>,
}
#[derive(Default, Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct State {
    version: u64,
    blocked: Vec<Rule>,
    released: Vec<(u64, Rule)>,
}
pub struct PolicyStore {
    config: TrustConfig,
    file: PathBuf,
    state: RwLock<State>,
}
fn invalid() -> PluginError {
    PluginError::new("INVALID_POLICY", "撤销规则签名、格式、时效或版本无效")
}
fn load<T: Default + DeserializeOwned>(file: &Path) -> Result<T, PluginError> {
    match fs::read(file) {
        Ok(b) => {
            harnix_plugin::manifest::check_json_duplicate_keys(&b, &file.display().to_string())
                .map_err(|_| invalid())?;
            serde_json::from_slice(&b).map_err(|_| invalid())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(storage(e)),
    }
}
impl PolicyStore {
    pub fn open(home: &Path) -> Result<Self, PluginError> {
        let file = home.join("plugins/revocations.json");
        let config: TrustConfig = load(&home.join("plugins/trust.json"))?;
        if config.denied.iter().any(|r| !r.valid()) {
            return Err(invalid());
        }
        Ok(Self {
            config,
            state: RwLock::new(load(&file)?),
            file,
        })
    }
    pub fn version(&self) -> u64 {
        self.state.read().unwrap().version
    }
    pub fn accept_signed(&self, bytes: &[u8], now_ms: u64) -> Result<u64, PluginError> {
        if bytes.len() > 1024 * 1024 {
            return Err(invalid());
        }
        harnix_plugin::manifest::check_json_duplicate_keys(bytes, "revocations.signed.json")
            .map_err(|_| invalid())?;
        let s: Signed = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        UnparsedPublicKey::new(&ED25519, &self.config.rule_key)
            .verify(&s.payload, &s.signature)
            .map_err(|_| invalid())?;
        harnix_plugin::manifest::check_json_duplicate_keys(&s.payload, "revocations.payload.json")
            .map_err(|_| invalid())?;
        let feed: Feed = serde_json::from_slice(&s.payload).map_err(|_| invalid())?;
        let mut state = self.state.write().unwrap();
        if feed.issued_ms > now_ms
            || feed.expires_ms <= now_ms
            || feed.version <= state.version
            || feed.block.iter().chain(&feed.release).any(|r| !r.valid())
            || feed
                .release
                .iter()
                .any(|r| feed.block.contains(r) || !state.blocked.contains(r))
        {
            return Err(invalid());
        }
        let mut new = state.clone();
        new.version = feed.version;
        for r in feed.release {
            new.blocked.retain(|old| *old != r);
            new.released.retain(|(_, old)| *old != r);
            new.released.push((new.version, r));
        }
        for r in feed.block {
            if !new.blocked.contains(&r) {
                new.blocked.push(r)
            }
        }
        atomic_write_file(
            &self.file,
            &serde_json::to_vec(&new).map_err(|_| invalid())?,
        )?;
        *state = new;
        Ok(state.version)
    }
    pub fn check(&self, r: &InstallRecord, approved: u64) -> Result<(), PluginError> {
        let state = self.state.read().unwrap();
        if self
            .config
            .denied
            .iter()
            .chain(&state.blocked)
            .any(|rule| rule.matches(r))
        {
            return Err(PluginError::new("PLUGIN_REVOKED", "此安装记录已被宿主撤销"));
        }
        if state
            .released
            .iter()
            .any(|(version, rule)| approved < *version && rule.matches(r))
        {
            return Err(PluginError::new(
                "REAPPROVAL_REQUIRED",
                "解除封禁后需要手动重新启用",
            ));
        }
        Ok(())
    }
    pub fn verification(&self, id: &str, canonical: &str) -> VerifyPolicy {
        let mut p = VerifyPolicy::third_party(canonical);
        p.trusted_keys = self.config.publishers.clone();
        p.expected_publisher = self.config.required_publishers.get(id).cloned();
        if p.expected_publisher.is_some() {
            p.origin_kind = SourceKind::Official;
        }
        p.require_signature = self.config.require_signature || p.expected_publisher.is_some();
        p
    }
}
impl Store {
    pub fn verify_record(
        &self,
        r: &InstallRecord,
        epoch: u64,
    ) -> Result<VerifiedPackage, PluginError> {
        self.policy.check(r, epoch)?;
        let p = &r.package;
        let mut policy = self.policy.verification(&p.id, &p.source);
        policy.confirmed_source = Some(p.source.clone());
        policy.confirmed_digest = Some(p.content_sha256.clone());
        policy.expected_digest = policy.confirmed_digest.clone();
        let dir = self.object_dir(&p.content_sha256);
        if !dir.is_dir() {
            return Err(PluginError::new("OBJECT_MISSING", "安装副本缺失"));
        }
        let v = verify_object(&dir, &policy, r.signature.as_deref())?;
        if v.package.package_ref != *p || v.signature_status != r.signature_status {
            return Err(PluginError::new("OBJECT_MISMATCH", "安装副本与记录不一致"));
        }
        super::ensure_manifest_runtime_supported(&v.package.manifest, self.runtimes)?;
        Ok(v)
    }
}
impl super::PluginHost {
    pub fn accept_rules(&self, bytes: &[u8], now: u64) -> Result<u64, PluginError> {
        let version = {
            let _writer = self.store.write_lock.lock().unwrap();
            self.store.policy.accept_signed(bytes, now)?
        };
        for (root, revision) in self.scopes.enforce_policy()? {
            let snap = self.snapshot(&root);
            for (pid, inst) in &snap.instances {
                if inst.state == harnix_plugin::State::Suspended {
                    self.stop_plugin_mcp(&root, pid);
                }
            }
            self.broadcast_catalog_changed(&root, revision)?;
            self.journal.record(
                "plugin_revoke",
                &super::current_host_user(),
                &root,
                "",
                "ok",
                serde_json::json!({"version":version}),
            )?;
        }
        Ok(version)
    }
    pub fn check_running(&self, root: &Path, id: &str) -> Result<(), PluginError> {
        if self.scopes.is_disabling(root, id) {
            return Err(super::batch::stale());
        }
        let active = self.snapshot(root).instances.get(id).is_some_and(|i| {
            matches!(
                i.state,
                harnix_plugin::State::Loaded | harnix_plugin::State::Active
            )
        });
        if !active {
            return Err(PluginError::new(
                "PLUGIN_SUSPENDED",
                "插件当前未处于活动状态",
            ));
        }
        let batch = self.store.batch(root)?;
        let ledger = self.store.read_ledger()?;
        let mut stack = vec![id.to_owned()];
        let mut seen = std::collections::BTreeSet::new();
        while let Some(cur) = stack.pop() {
            if !seen.insert(cur.clone()) {
                continue;
            }
            let key = batch.selected.get(&cur).ok_or_else(super::batch::stale)?;
            let record = ledger.records.get(key).ok_or_else(super::batch::invalid)?;
            self.store.policy.check(
                record,
                batch.approvals.get(&cur).copied().unwrap_or_default(),
            )?;
            for (dep_id, dep_key) in &record.dependencies {
                if batch.selected.get(dep_id) != Some(dep_key) {
                    return Err(super::batch::stale());
                }
                stack.push(dep_id.clone());
            }
        }
        Ok(())
    }
}
