//! 服务端插件包文件读取、确定性内容摘要计算与 Ed25519 验签。

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use harnix_plugin::{
    ALT_MANIFEST_FILE, FileFact, FileKind, MANIFEST_FILE, Origin, Package, PackageRef, SourceKind,
    SourcePolicy, TrustDecision, Verification, evaluate_source, normalize_rel_path, parse_manifest,
    validate_files,
};
use ring::signature::{ED25519, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// 独立保存发布者标识与 Ed25519 签名的文件（排除在内容摘要与清单文件集之外）。
pub const SIGNATURE_FILE: &str = "harnix-plugin.sig";

/// 宿主缓存目录前缀（不参与摘要计算与清单文件校验）。
const HOST_CACHE_DIR: &str = ".harnix-cache";

/// 读取到的单个普通文件记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRecord {
    pub fact: FileFact,
    pub bytes: Vec<u8>,
}

/// 服务端校验策略（由宿主根据来源和信任库构造，绝不信任包内自报状态）。
#[derive(Debug, Clone)]
pub struct VerifyPolicy {
    pub origin_kind: SourceKind,
    pub canonical_source: String,
    /// `publisher_id -> raw 32-byte Ed25519 public key`
    pub trusted_keys: BTreeMap<String, Vec<u8>>,
    /// 若设置，签名发布者必须精确匹配该值。
    pub expected_publisher: Option<String>,
    pub require_signature: bool,
    pub allow_dev_mode: bool,
    pub confirmed_source: Option<String>,
    pub confirmed_digest: Option<String>,
    /// 若设置（如重加载已锁定副本），计算出的摘要必须精确匹配。
    pub expected_digest: Option<String>,
}

impl VerifyPolicy {
    pub fn third_party(canonical_source: impl Into<String>) -> Self {
        Self {
            origin_kind: SourceKind::ThirdParty,
            canonical_source: canonical_source.into(),
            trusted_keys: BTreeMap::new(),
            expected_publisher: None,
            require_signature: false,
            allow_dev_mode: false,
            confirmed_source: None,
            confirmed_digest: None,
            expected_digest: None,
        }
    }
}

/// 校验通过的插件包实体。
#[derive(Debug, Clone)]
pub struct VerifiedPackage {
    pub package: Package,
    pub files: Vec<FileRecord>,
    pub decision: TrustDecision,
    pub signature_status: String,
}

/// 插件包核验错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyError {
    pub code: String,
    pub message: String,
}

impl VerifyError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}

impl std::error::Error for VerifyError {}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignatureEnvelope {
    pub publisher: String,
    pub signature_hex: String,
}

/// 按规范 UTF-8 相对路径排序计算确定性内容摘要（排除签名文件与宿主缓存），
/// 用小端 u64 长度定界路径与字节，覆盖路径、文件类型、可执行位与内容。
pub fn content_digest(files: &[FileRecord]) -> [u8; 32] {
    let mut sorted: Vec<(&str, &FileRecord)> = files
        .iter()
        .filter_map(|rec| {
            let norm = normalize_rel_path(&rec.fact.path)?;
            if is_excluded_from_digest(&norm) {
                return None;
            }
            Some((rec.fact.path.as_str(), rec))
        })
        .collect();
    // 使用规范化路径做稳定排序
    sorted.sort_by(|a, b| {
        let na = normalize_rel_path(a.0).unwrap_or_default();
        let nb = normalize_rel_path(b.0).unwrap_or_default();
        na.cmp(&nb)
    });

    let mut hasher = Sha256::new();
    hasher.update(b"harnix-plugin-content-v1");
    for (_, rec) in sorted {
        let norm = normalize_rel_path(&rec.fact.path).unwrap_or_else(|| rec.fact.path.clone());
        let path_bytes = norm.as_bytes();
        hasher.update((path_bytes.len() as u64).to_le_bytes());
        hasher.update(path_bytes);
        let kind_tag: u8 = match rec.fact.kind {
            FileKind::File => 1,
            FileKind::Dir => 2,
            FileKind::Symlink => 3,
            FileKind::Other => 4,
        };
        hasher.update([kind_tag, u8::from(rec.fact.executable)]);
        hasher.update((rec.bytes.len() as u64).to_le_bytes());
        hasher.update(&rec.bytes);
    }
    hasher.finalize().into()
}

/// 构造供 Ed25519 签名与验签使用的确定性载荷（长度前缀串联 ID、版本与内容摘要）。
pub fn signature_payload(id: &str, version: &str, digest: &[u8; 32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(64 + id.len() + version.len() + digest.len());
    out.extend_from_slice(b"harnix-plugin-sig-v1");
    for part in [id.as_bytes(), version.as_bytes(), digest.as_slice()] {
        out.extend_from_slice(&(part.len() as u64).to_le_bytes());
        out.extend_from_slice(part);
    }
    out
}

/// 把 32 字节摘要转为小写十六进制字符串。
pub fn digest_to_hex(digest: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn decode_hex(raw: &str) -> Result<Vec<u8>, String> {
    let s = raw.trim();
    if !s.len().is_multiple_of(2) {
        return Err("十六进制长度不是偶数".to_string());
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let bytes = s.as_bytes();
    let (pairs, _) = bytes.as_chunks::<2>();
    for &[hi_b, lo_b] in pairs {
        let hi = hex_nibble(hi_b).ok_or_else(|| "包含非法十六进制字符".to_string())?;
        let lo = hex_nibble(lo_b).ok_or_else(|| "包含非法十六进制字符".to_string())?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn is_excluded_from_digest(norm_path: &str) -> bool {
    norm_path == SIGNATURE_FILE
        || norm_path == HOST_CACHE_DIR
        || norm_path.starts_with(&format!("{HOST_CACHE_DIR}/"))
}

/// 核验已暂存目录中的插件包：枚举普通文件、校验清单与路径、计算内容摘要、Ed25519 验签并求值来源策略。
pub fn verify_package(
    staged: &Path,
    policy: &VerifyPolicy,
) -> Result<VerifiedPackage, VerifyError> {
    verify_internal(staged, policy, None)
}
pub(crate) fn verify_object(
    staged: &Path,
    policy: &VerifyPolicy,
    signature: Option<&[u8]>,
) -> Result<VerifiedPackage, VerifyError> {
    verify_internal(staged, policy, Some(signature))
}
fn verify_internal(
    staged: &Path,
    policy: &VerifyPolicy,
    detached: Option<Option<&[u8]>>,
) -> Result<VerifiedPackage, VerifyError> {
    let root_meta = fs::symlink_metadata(staged)
        .map_err(|e| VerifyError::new("IO_ERROR", format!("无法读取插件目录元数据: {e}")))?;
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return Err(VerifyError::new(
            "INVALID_ROOT",
            "插件包根目录必须是普通目录，不能是符号链接或文件",
        ));
    }
    let canon_root = staged
        .canonicalize()
        .map_err(|e| VerifyError::new("IO_ERROR", format!("规范化插件根目录失败: {e}")))?;

    let mut records = Vec::new();
    let mut seen_paths = BTreeSet::new();
    let mut sig_bytes: Option<Vec<u8>> = None;
    collect_staged_files(
        &canon_root,
        &canon_root,
        &mut records,
        &mut seen_paths,
        &mut sig_bytes,
    )?;

    if let Some(signature) = detached {
        if sig_bytes.is_some() && sig_bytes.as_deref() != signature {
            return Err(VerifyError::new(
                "SIGNATURE_MISMATCH",
                "对象中存在与安装记录不符的签名",
            ));
        }
        sig_bytes = signature.map(|s| s.to_vec());
    }
    // 定位唯一清单文件
    let has_root_manifest = records.iter().any(|r| r.fact.path == MANIFEST_FILE);
    let has_alt_manifest = records.iter().any(|r| r.fact.path == ALT_MANIFEST_FILE);
    if has_root_manifest && has_alt_manifest {
        return Err(VerifyError::new(
            "DUAL_MANIFEST",
            "包内同时存在 harnix-plugin.json 与 .harnix-plugin/plugin.json",
        ));
    }
    let manifest_rec = records
        .iter()
        .find(|r| r.fact.path == MANIFEST_FILE || r.fact.path == ALT_MANIFEST_FILE)
        .ok_or_else(|| VerifyError::new("MISSING_MANIFEST", "插件包缺少清单文件"))?;

    let manifest = parse_manifest(&manifest_rec.bytes).map_err(|diags| {
        let summary = diags
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("; ");
        VerifyError::new(
            diags
                .first()
                .map(|d| d.code.clone())
                .unwrap_or_else(|| "INVALID_MANIFEST".to_string()),
            summary,
        )
    })?;

    let facts: Vec<FileFact> = records.iter().map(|r| r.fact.clone()).collect();
    validate_files(&manifest, &facts).map_err(|diags| {
        let summary = diags
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("; ");
        VerifyError::new(
            diags
                .first()
                .map(|d| d.code.clone())
                .unwrap_or_else(|| "INVALID_FILES".to_string()),
            summary,
        )
    })?;

    for tool in &manifest.contributions.tools {
        if let Some(path) = &tool.input_schema {
            tool_schema(path, &records)?;
        }
    }
    let digest = content_digest(&records);
    let digest_hex = digest_to_hex(&digest);

    // 若调用方指定了已锁定摘要（如重启恢复），摘要不符直接判定为篡改
    let verification = if let Some(expected) = policy.expected_digest.as_deref()
        && expected != digest_hex
    {
        Verification::DigestMismatch
    } else if let Some(raw_sig) = sig_bytes {
        verify_signature_bytes(&raw_sig, &manifest.id, &manifest.version, &digest, policy)
    } else {
        Verification::Missing
    };

    let origin = Origin {
        kind: policy.origin_kind,
        canonical_source: policy.canonical_source.clone(),
        content_sha256: digest_hex.clone(),
    };
    let source_policy = SourcePolicy {
        require_signature: policy.require_signature,
        allow_dev_mode: policy.allow_dev_mode,
        confirmed_source: policy.confirmed_source.clone(),
        confirmed_digest: policy.confirmed_digest.clone(),
    };

    let signature_status = match &verification {
        Verification::Valid { publisher } => format!("verified:{publisher}"),
        Verification::Missing => "none".to_string(),
        Verification::Invalid { .. }
        | Verification::PublisherMismatch { .. }
        | Verification::DigestMismatch => "invalid".to_string(),
    };

    let decision = evaluate_source(&source_policy, &origin, verification);
    if let TrustDecision::Deny { code, reason } = decision {
        return Err(VerifyError::new(code, reason));
    }

    let package_ref = PackageRef {
        id: manifest.id.clone(),
        source: policy.canonical_source.clone(),
        version: manifest.version.clone(),
        content_sha256: digest_hex,
    };

    Ok(VerifiedPackage {
        package: Package {
            manifest,
            package_ref,
        },
        files: records,
        decision,
        signature_status,
    })
}

pub(super) fn tool_schema(
    path: &str,
    files: &[FileRecord],
) -> Result<serde_json::Value, VerifyError> {
    let invalid = || {
        VerifyError::new(
            "INVALID_TOOL_SCHEMA",
            format!("工具参数 Schema 无效：{path}"),
        )
    };
    let path = harnix_plugin::manifest::normalize_rel_path(path).ok_or_else(invalid)?;
    let record = files
        .iter()
        .find(|f| f.fact.path == path)
        .ok_or_else(invalid)?;
    harnix_plugin::manifest::check_json_duplicate_keys(&record.bytes, &path)
        .map_err(|_| invalid())?;
    let schema: serde_json::Value = serde_json::from_slice(&record.bytes).map_err(|_| invalid())?;
    if !schema.is_object() {
        return Err(invalid());
    }
    super::config::validate_schema(&schema).map_err(|_| invalid())?;
    Ok(schema)
}

fn verify_signature_bytes(
    raw_sig: &[u8],
    id: &str,
    version: &str,
    digest: &[u8; 32],
    policy: &VerifyPolicy,
) -> Verification {
    let env: SignatureEnvelope = match serde_json::from_slice(raw_sig) {
        Ok(v) => v,
        Err(err) => {
            return Verification::Invalid {
                reason: format!("签名文件格式非法: {err}"),
            };
        }
    };
    if let Some(expected) = policy.expected_publisher.as_deref()
        && env.publisher != expected
    {
        return Verification::PublisherMismatch {
            expected: expected.to_string(),
            actual: env.publisher,
        };
    }
    let Some(pub_key_bytes) = policy.trusted_keys.get(&env.publisher) else {
        return Verification::Invalid {
            reason: format!("发布者 `{}` 不在宿主信任密钥库中", env.publisher),
        };
    };
    let sig = match decode_hex(&env.signature_hex) {
        Ok(b) => b,
        Err(reason) => return Verification::Invalid { reason },
    };
    let payload = signature_payload(id, version, digest);
    let verifier = UnparsedPublicKey::new(&ED25519, pub_key_bytes.as_slice());
    match verifier.verify(&payload, &sig) {
        Ok(()) => Verification::Valid {
            publisher: env.publisher,
        },
        Err(_) => Verification::Invalid {
            reason: "Ed25519 签名不匹配（内容或版本可能被改动）".to_string(),
        },
    }
}

fn collect_staged_files(
    canon_root: &Path,
    dir: &Path,
    records: &mut Vec<FileRecord>,
    seen_paths: &mut BTreeSet<String>,
    sig_bytes: &mut Option<Vec<u8>>,
) -> Result<(), VerifyError> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|e| VerifyError::new("IO_ERROR", format!("读取目录失败: {e}")))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| VerifyError::new("IO_ERROR", format!("遍历目录项失败: {e}")))?;
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let name_os = entry.file_name();
        let Some(name_str) = name_os.to_str() else {
            return Err(VerifyError::new(
                "INVALID_PATH",
                "包内包含非 UTF-8 文件名，拒绝加载",
            ));
        };
        let path = entry.path();
        let rel = path
            .strip_prefix(canon_root)
            .map_err(|_| VerifyError::new("PATH_ESCAPE", "文件路径脱离包根目录"))?;
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        let Some(norm) = normalize_rel_path(&rel_str) else {
            return Err(VerifyError::new(
                "INVALID_PATH",
                format!("非法相对路径 `{rel_str}`"),
            ));
        };
        if norm == HOST_CACHE_DIR || norm.starts_with(&format!("{HOST_CACHE_DIR}/")) {
            continue;
        }
        // 拒绝大小写折叠或规范化后的路径别名重复
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| VerifyError::new("IO_ERROR", format!("读取 `{norm}` 元数据失败: {e}")))?;
        let ft = meta.file_type();
        if ft.is_symlink() {
            return Err(VerifyError::new(
                "SYMLINK_FORBIDDEN",
                format!("包内禁止符号链接 `{norm}`"),
            ));
        }
        if ft.is_dir() {
            if name_str == HOST_CACHE_DIR {
                continue;
            }
            let canon_sub = path
                .canonicalize()
                .map_err(|e| VerifyError::new("IO_ERROR", format!("规范化子目录失败: {e}")))?;
            if !canon_sub.starts_with(canon_root) {
                return Err(VerifyError::new(
                    "PATH_ESCAPE",
                    format!("目录 `{norm}` 越出包边界"),
                ));
            }
            collect_staged_files(canon_root, &canon_sub, records, seen_paths, sig_bytes)?;
            continue;
        }
        if !ft.is_file() {
            return Err(VerifyError::new(
                "SPECIAL_FILE_FORBIDDEN",
                format!("包内禁止特殊文件 `{norm}`"),
            ));
        }
        if !seen_paths.insert(norm.clone()) {
            return Err(VerifyError::new(
                "DUPLICATE_PATH",
                format!("包内存在重复规范路径 `{norm}`"),
            ));
        }
        let mut file = File::open(&path)
            .map_err(|e| VerifyError::new("IO_ERROR", format!("打开文件 `{norm}` 失败: {e}")))?;
        let opened_meta = file
            .metadata()
            .map_err(|e| VerifyError::new("IO_ERROR", format!("复核文件 `{norm}` 失败: {e}")))?;
        if !opened_meta.is_file() {
            return Err(VerifyError::new(
                "TYPE_CHANGED",
                format!("读取期间文件 `{norm}` 类型发生变化"),
            ));
        }
        let mut bytes = Vec::with_capacity(opened_meta.len() as usize);
        file.read_to_end(&mut bytes)
            .map_err(|e| VerifyError::new("IO_ERROR", format!("读取文件 `{norm}` 失败: {e}")))?;

        if norm == SIGNATURE_FILE {
            *sig_bytes = Some(bytes);
            continue;
        }
        let executable = is_executable_meta(&opened_meta);
        records.push(FileRecord {
            fact: FileFact {
                path: norm,
                kind: FileKind::File,
                executable,
            },
            bytes,
        });
    }
    Ok(())
}

fn is_executable_meta(meta: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        (meta.permissions().mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use ring::rand::SystemRandom;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    struct TempTestDir(PathBuf);

    impl TempTestDir {
        fn new(tag: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let dir = std::env::temp_dir().join(format!(
                "harnix-verify-{tag}-{}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempTestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const REVIEW_MANIFEST: &str = r#"{
      "schema_version": 1,
      "id": "acme.review",
      "name": "评审助手",
      "version": "1.0.0",
      "api_version": ">=1.0, <2.0",
      "capabilities": [],
      "contributions": {
        "skills": ["skills/"],
        "commands": ["commands/"],
        "roles": "roles.json"
      }
    }"#;

    fn write_review_dir(dir: &Path) {
        fs::create_dir_all(dir.join("skills/impact")).unwrap();
        fs::create_dir_all(dir.join("commands")).unwrap();
        fs::write(dir.join("harnix-plugin.json"), REVIEW_MANIFEST).unwrap();
        fs::write(
            dir.join("commands/check.md"),
            "按评审清单检查 $ARGUMENTS，给出文件位置和验证建议。\n",
        )
        .unwrap();
        fs::write(
            dir.join("skills/impact/SKILL.md"),
            "---\nname: impact\ndescription: 检查受影响的调用方\n---\nREVIEW_IMPACT_BODY\n",
        )
        .unwrap();
        fs::write(
            dir.join("roles.json"),
            r#"[{"name":"risk-review","title":"变更评审","description":"检查改动的影响范围","system_prompt":"按风险排序。"}]"#,
        )
        .unwrap();
    }

    fn sign_dir(dir: &Path, publisher: &str, key_pair: &Ed25519KeyPair) {
        let mut records = Vec::new();
        let mut seen = BTreeSet::new();
        let mut sig = None;
        let canon = dir.canonicalize().unwrap();
        collect_staged_files(&canon, &canon, &mut records, &mut seen, &mut sig).unwrap();
        let digest = content_digest(&records);
        let payload = signature_payload("acme.review", "1.0.0", &digest);
        let signature = key_pair.sign(&payload);
        let sig_hex: String = signature
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let env = SignatureEnvelope {
            publisher: publisher.to_string(),
            signature_hex: sig_hex,
        };
        fs::write(
            dir.join(SIGNATURE_FILE),
            serde_json::to_vec_pretty(&env).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn stable_digest() {
        let files = vec![
            FileRecord {
                fact: FileFact {
                    path: "commands/check.md".into(),
                    kind: FileKind::File,
                    executable: false,
                },
                bytes: b"check body".to_vec(),
            },
            FileRecord {
                fact: FileFact {
                    path: "harnix-plugin.json".into(),
                    kind: FileKind::File,
                    executable: false,
                },
                bytes: REVIEW_MANIFEST.as_bytes().to_vec(),
            },
            FileRecord {
                fact: FileFact {
                    path: "roles.json".into(),
                    kind: FileKind::File,
                    executable: false,
                },
                bytes: b"[]".to_vec(),
            },
        ];
        let mut reordered = files.clone();
        reordered.reverse();

        let mut changed_mode = files.clone();
        changed_mode[0].fact.executable = true;

        assert_eq!(content_digest(&files), content_digest(&reordered));
        assert_ne!(content_digest(&files), content_digest(&changed_mode));
    }

    #[test]
    fn signature_matrix() {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let key_pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let pub_bytes = key_pair.public_key().as_ref().to_vec();

        let tmp = TempTestDir::new("sig-matrix");
        let signed_dir = tmp.path().join("signed");
        let unsigned_dir = tmp.path().join("unsigned");
        let tampered_dir = tmp.path().join("tampered");
        let bad_sig_third_party_dir = tmp.path().join("bad-sig-3p");
        for d in [
            &signed_dir,
            &unsigned_dir,
            &tampered_dir,
            &bad_sig_third_party_dir,
        ] {
            write_review_dir(d);
        }

        // 仅在 signed / tampered / bad_sig 副本上写签名，unsigned 保持无签名
        sign_dir(&signed_dir, "official-key", &key_pair);
        sign_dir(&tampered_dir, "official-key", &key_pair);
        fs::write(tampered_dir.join("commands/check.md"), "已被篡改\n").unwrap();

        // 无效签名的第三方副本
        fs::write(
            bad_sig_third_party_dir.join(SIGNATURE_FILE),
            serde_json::to_vec(&SignatureEnvelope {
                publisher: "official-key".into(),
                signature_hex: "00".repeat(64),
            })
            .unwrap(),
        )
        .unwrap();

        let mut keys = BTreeMap::new();
        keys.insert("official-key".to_string(), pub_bytes);

        let signed = VerifyPolicy {
            origin_kind: SourceKind::Official,
            canonical_source: "official:acme.review".into(),
            trusted_keys: keys.clone(),
            expected_publisher: Some("official-key".into()),
            require_signature: false,
            allow_dev_mode: false,
            confirmed_source: None,
            confirmed_digest: None,
            expected_digest: None,
        };
        let third_party = VerifyPolicy {
            origin_kind: SourceKind::ThirdParty,
            canonical_source: "local:/tmp/acme.review".into(),
            trusted_keys: keys.clone(),
            expected_publisher: None,
            require_signature: false,
            allow_dev_mode: false,
            confirmed_source: None,
            confirmed_digest: None,
            expected_digest: None,
        };
        let wrong_publisher = VerifyPolicy {
            expected_publisher: Some("other-publisher".into()),
            ..signed.clone()
        };
        let unsigned_official = VerifyPolicy {
            origin_kind: SourceKind::Official,
            canonical_source: "official:acme.review".into(),
            trusted_keys: keys.clone(),
            expected_publisher: Some("official-key".into()),
            require_signature: false,
            allow_dev_mode: false,
            confirmed_source: None,
            confirmed_digest: None,
            expected_digest: None,
        };
        let unsigned_enterprise = VerifyPolicy {
            origin_kind: SourceKind::Enterprise,
            canonical_source: "enterprise:acme.review".into(),
            trusted_keys: keys.clone(),
            expected_publisher: Some("corp-key".into()),
            require_signature: false,
            allow_dev_mode: false,
            confirmed_source: None,
            confirmed_digest: None,
            expected_digest: None,
        };
        let forced_dev = VerifyPolicy {
            origin_kind: SourceKind::LocalDev,
            canonical_source: "link:/tmp/acme.review".into(),
            trusted_keys: keys.clone(),
            expected_publisher: None,
            require_signature: true,
            allow_dev_mode: true,
            confirmed_source: None,
            confirmed_digest: None,
            expected_digest: None,
        };

        assert_eq!(
            verify_package(&signed_dir, &signed).unwrap().decision,
            TrustDecision::Allow
        );
        let unsigned_res = verify_package(&unsigned_dir, &third_party).unwrap();
        assert_eq!(unsigned_res.decision, TrustDecision::Ask);

        // 第三方明确确认同一来源与摘要后放行
        let confirmed_third_party = VerifyPolicy {
            confirmed_source: Some(third_party.canonical_source.clone()),
            confirmed_digest: Some(unsigned_res.package.package_ref.content_sha256.clone()),
            ..third_party.clone()
        };
        assert_eq!(
            verify_package(&unsigned_dir, &confirmed_third_party)
                .unwrap()
                .decision,
            TrustDecision::Allow
        );

        assert!(verify_package(&signed_dir, &wrong_publisher).is_err());
        for policy in [&unsigned_official, &unsigned_enterprise, &forced_dev] {
            assert!(verify_package(&unsigned_dir, policy).is_err());
        }
        assert!(verify_package(&tampered_dir, &signed).is_err());
        assert!(verify_package(&bad_sig_third_party_dir, &third_party).is_err());
    }
}
