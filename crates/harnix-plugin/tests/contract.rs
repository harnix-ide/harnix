use std::collections::BTreeMap;

use harnix_plugin::{
    FileFact, FileKind, Package, PackageRef, ResolveError, World, check_exports, decode_lock,
    encode_lock, parse_manifest, resolve, validate_files,
};
use semver::Version;
use wit_parser::{Resolve, WorldKey};

const SPEC_DOC: &str = include_str!("../../../docs/design/plugin-system-v2.md");
const REVIEW_JSON: &str = include_str!("fixtures/review.json");
const SVN_JSON: &str = include_str!("fixtures/svn.json");
const LOCK_JSON: &str = include_str!("fixtures/plugins.lock.json");
const PLUGIN_WIT: &str = include_str!("../wit/plugin.wit");

fn extract_fenced_block(doc: &str, heading: &str, lang: &str, index: usize) -> String {
    let start = doc
        .find(heading)
        .unwrap_or_else(|| panic!("spec missing heading: {heading}"));
    let tail = &doc[start..];
    let fence = format!("```{lang}");
    let mut seen = 0usize;
    let mut cursor = 0usize;
    while let Some(pos) = tail[cursor..].find(&fence) {
        let block_start = cursor + pos + fence.len();
        let after_nl = tail[block_start..]
            .find('\n')
            .map(|n| block_start + n + 1)
            .expect("fence newline");
        let end_rel = tail[after_nl..].find("\n```").expect("closing fence");
        if seen == index {
            return tail[after_nl..after_nl + end_rel].to_string();
        }
        seen += 1;
        cursor = after_nl + end_rel + 4;
    }
    panic!("spec missing fenced block #{index} ({lang}) under {heading}");
}

fn world_export_names(resolve: &Resolve, world_name: &str) -> Vec<String> {
    let (_, world) = resolve
        .worlds
        .iter()
        .find(|(_, w)| w.name == world_name)
        .unwrap_or_else(|| panic!("missing world {world_name}"));
    world
        .exports
        .keys()
        .map(|key| match key {
            WorldKey::Name(name) => name.clone(),
            WorldKey::Interface(id) => resolve.interfaces[*id]
                .name
                .clone()
                .unwrap_or_else(|| format!("iface-{id:?}")),
        })
        .collect()
}

fn file(path: &str) -> FileFact {
    FileFact {
        path: path.to_string(),
        kind: FileKind::File,
        executable: false,
    }
}

fn make_pkg(id: &str, version: &str, api: &str, source: &str, deps: &[(&str, &str)]) -> Package {
    let deps_json: Vec<serde_json::Value> = deps
        .iter()
        .map(|(d, v)| serde_json::json!({ "id": d, "version": v }))
        .collect();
    let raw = serde_json::json!({
        "schema_version": 1,
        "id": id,
        "name": id,
        "version": version,
        "api_version": api,
        "capabilities": [],
        "contributions": {},
        "dependencies": deps_json
    })
    .to_string();
    let manifest = parse_manifest(raw.as_bytes()).expect("valid test manifest");
    Package {
        manifest,
        package_ref: PackageRef {
            id: id.to_string(),
            source: source.to_string(),
            version: version.to_string(),
            content_sha256: "a".repeat(64),
        },
    }
}

#[test]
fn examples_match_spec() {
    let spec_review = extract_fenced_block(SPEC_DOC, "## 2.4 统一插件清单", "json", 0);
    let spec_svn = extract_fenced_block(SPEC_DOC, "## 2.4 统一插件清单", "json", 1);
    let spec_wit = extract_fenced_block(SPEC_DOC, "### 4.3 L2 组件接口", "wit", 0);
    let spec_lock = extract_fenced_block(SPEC_DOC, "### 6.1 安装来源和锁文件", "json", 0);

    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&spec_review).unwrap(),
        serde_json::from_str::<serde_json::Value>(REVIEW_JSON).unwrap()
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&spec_svn).unwrap(),
        serde_json::from_str::<serde_json::Value>(SVN_JSON).unwrap()
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&spec_lock).unwrap(),
        serde_json::from_str::<serde_json::Value>(LOCK_JSON).unwrap()
    );
    assert_eq!(spec_wit.trim(), PLUGIN_WIT.trim());

    let review = REVIEW_JSON.as_bytes();
    let svn = SVN_JSON.as_bytes();
    assert_eq!(parse_manifest(review).unwrap().id, "acme.review");
    assert_eq!(parse_manifest(svn).unwrap().id, "acme.svn-tools");

    let lock = decode_lock(LOCK_JSON.as_bytes()).unwrap();
    assert_eq!(decode_lock(&encode_lock(&lock).unwrap()).unwrap(), lock);

    let mut wit_res = Resolve::new();
    let pkg_id = wit_res
        .push_str("plugin.wit", PLUGIN_WIT)
        .expect("valid wit package");
    let worlds: Vec<_> = wit_res.packages[pkg_id].worlds.keys().cloned().collect();
    assert_eq!(worlds.len(), 3);

    let base_exports = world_export_names(&wit_res, "harnix-plugin-v1");
    let tool_exports = world_export_names(&wit_res, "tool-plugin");
    let full_exports = world_export_names(&wit_res, "full-plugin");

    assert!(check_exports(World::Base, &base_exports).is_ok());
    assert!(check_exports(World::Tool, &tool_exports).is_ok());
    assert!(check_exports(World::Full, &full_exports).is_ok());
    assert_eq!(
        check_exports(World::Tool, &base_exports).unwrap_err().field,
        "tools"
    );
    assert!(check_exports(World::Full, &tool_exports).is_err());
}

#[test]
fn duplicate_nested_key() {
    let duplicate_roles = r#"{
      "schema_version": 1,
      "id": "acme.review",
      "name": "评审助手",
      "version": "1.0.0",
      "api_version": ">=1.0, <2.0",
      "capabilities": [],
      "contributions": {
        "skills": ["skills/"],
        "commands": ["commands/"],
        "roles": "roles.json",
        "roles": "other_roles.json"
      }
    }"#;
    assert!(
        parse_manifest(duplicate_roles.as_bytes())
            .unwrap_err()
            .iter()
            .any(|d| d.code == "DUPLICATE_KEY")
    );
}

#[test]
fn bad_graph_and_paths() {
    let api = Version::new(1, 0, 0);
    let cycle = vec![
        make_pkg(
            "b.two",
            "1.0.0",
            ">=1.0, <2.0",
            "local:b",
            &[("a.one", "^1.0")],
        ),
        make_pkg(
            "a.one",
            "1.0.0",
            ">=1.0, <2.0",
            "local:a",
            &[("b.two", "^1.0")],
        ),
    ];
    assert_eq!(
        resolve(&cycle, &api).unwrap_err(),
        ResolveError::Cycle(vec!["a.one".into(), "b.two".into(), "a.one".into()])
    );

    let manifest = parse_manifest(REVIEW_JSON.as_bytes()).unwrap();
    let escaped = vec![
        file("harnix-plugin.json"),
        file("../secret.md"),
        file("skills/impact/SKILL.md"),
        file("commands/check.md"),
        file("roles.json"),
    ];
    assert!(validate_files(&manifest, &escaped).is_err());

    // 合法文件集应通过校验
    let valid_files = vec![
        file("harnix-plugin.json"),
        file("skills/impact/SKILL.md"),
        file("commands/check.md"),
        file("roles.json"),
    ];
    assert!(validate_files(&manifest, &valid_files).is_ok());

    // 双清单并存拒绝
    let dual = vec![
        file("harnix-plugin.json"),
        file(".harnix-plugin/plugin.json"),
        file("skills/impact/SKILL.md"),
        file("commands/check.md"),
        file("roles.json"),
    ];
    assert!(validate_files(&manifest, &dual).is_err());

    // 符号链接与重复规范路径拒绝
    let symlinked = vec![
        file("harnix-plugin.json"),
        FileFact {
            path: "roles.json".into(),
            kind: FileKind::Symlink,
            executable: false,
        },
        file("skills/impact/SKILL.md"),
        file("commands/check.md"),
    ];
    assert!(validate_files(&manifest, &symlinked).is_err());

    let dup_norm = vec![
        file("harnix-plugin.json"),
        file("./roles.json"),
        file("roles.json"),
        file("skills/impact/SKILL.md"),
        file("commands/check.md"),
    ];
    assert!(validate_files(&manifest, &dup_norm).is_err());
}

#[test]
fn declaration_fields_and_resolve_table_cases() {
    // 扩展声明字段：agents / themes / highlights / keybindings
    let appearance = r#"{
      "schema_version": 1,
      "id": "acme.appearance",
      "name": "外观测试包",
      "version": "1.0.0",
      "api_version": ">=1.0, <2.0",
      "capabilities": [],
      "contributions": {
        "agents": ["agents/"],
        "commands": ["commands/"],
        "themes": ["theme.json"],
        "highlights": { "rust": "rust.scm" },
        "keybindings": [{ "command": "inspect", "chord": "Ctrl+N" }]
      }
    }"#;
    let m = parse_manifest(appearance.as_bytes()).unwrap();
    assert_eq!(m.contributions.agents, vec!["agents/"]);
    assert_eq!(m.contributions.themes, vec!["theme.json"]);
    assert_eq!(
        m.contributions.highlights,
        BTreeMap::from([("rust".to_string(), "rust.scm".to_string())])
    );
    assert_eq!(m.contributions.keybindings.len(), 1);
    assert_eq!(m.contributions.keybindings[0].command, "inspect");

    let ok_files = vec![
        file("harnix-plugin.json"),
        file("agents/helper.md"),
        file("commands/inspect.md"),
        file("theme.json"),
        file("rust.scm"),
    ];
    assert!(validate_files(&m, &ok_files).is_ok());

    // keybindings 引用包外命令必须报错
    let bad_kb = appearance.replace("\"inspect\"", "\"unknown_cmd\"");
    let m_bad_kb = parse_manifest(bad_kb.as_bytes()).unwrap();
    assert!(validate_files(&m_bad_kb, &ok_files).is_err());

    // handler 与 runtime 不匹配必须报错
    let missing_runtime = r#"{
      "schema_version": 1,
      "id": "acme.broken",
      "name": "缺运行时",
      "version": "1.0.0",
      "api_version": ">=1.0, <2.0",
      "capabilities": [],
      "contributions": {
        "palette_commands": [{ "id": "run", "title": "Run", "handler": "wasm" }]
      }
    }"#;
    assert!(parse_manifest(missing_runtime.as_bytes()).is_err());

    // 依赖图错误矩阵：缺依赖、来源冲突、版本无交集、不兼容宿主 API
    let api = Version::new(1, 0, 0);
    let bad_cases = vec![
        vec![make_pkg(
            "a.app",
            "1.0.0",
            ">=1.0, <2.0",
            "local:a",
            &[("missing.lib", "^1.0")],
        )],
        vec![
            make_pkg("a.dup", "1.0.0", ">=1.0, <2.0", "git:one", &[]),
            make_pkg("a.dup", "1.0.0", ">=1.0, <2.0", "git:two", &[]),
        ],
        vec![
            make_pkg("base.lib", "2.0.0", ">=1.0, <2.0", "local:base", &[]),
            make_pkg(
                "a.one",
                "1.0.0",
                ">=1.0, <2.0",
                "local:a",
                &[("base.lib", "^1.0")],
            ),
        ],
        vec![make_pkg("future.app", "1.0.0", ">=2.0", "local:f", &[])],
    ];
    for bad in bad_cases {
        assert!(resolve(&bad, &api).is_err());
    }

    // 正常依赖图打乱输入后拓扑顺序一致（依赖在前）
    let p_base = make_pkg("base.lib", "1.2.0", ">=1.0, <2.0", "local:base", &[]);
    let p_mid = make_pkg(
        "mid.kit",
        "1.0.0",
        ">=1.0, <2.0",
        "local:mid",
        &[("base.lib", "^1.0")],
    );
    let p_top = make_pkg(
        "top.app",
        "1.0.0",
        ">=1.0, <2.0",
        "local:top",
        &[("mid.kit", "^1.0"), ("base.lib", "^1.1")],
    );
    let order1 = resolve(&[p_top.clone(), p_mid.clone(), p_base.clone()], &api).unwrap();
    let order2 = resolve(&[p_base, p_top, p_mid], &api).unwrap();
    assert_eq!(order1, order2);
    assert_eq!(order1.ids, vec!["base.lib", "mid.kit", "top.app"]);

    // 锁文件损坏或未知版本报错
    assert!(decode_lock(b"{bad json").is_err());
    assert!(decode_lock(br#"{"schema_version": 99, "plugins": {}}"#).is_err());
}

#[test]
fn explicit_l3_framing_and_private_storage_are_valid_manifest_choices() {
    for protocol in ["jsonrpc-2.0:ndjson", "jsonrpc-2.0:content-length"] {
        let manifest = SVN_JSON.replace("protobuf-v1", protocol);
        parse_manifest(manifest.as_bytes()).unwrap();
    }
    let manifest = REVIEW_JSON.replace(
        "\"capabilities\": []",
        r#""capabilities": [{"resource":"storage","action":"kv","scope":["*"]}]"#,
    );
    parse_manifest(manifest.as_bytes()).unwrap();
}

#[test]
fn reject_ambiguous_tool_handlers_and_invalid_file_scopes() {
    for manifest in [
        SVN_JSON.replace(
            "\"handler\": \"process\", \"input_schema\"",
            "\"input_schema\"",
        ),
        SVN_JSON
            .replace("\"vcs\"", "\"fs\"")
            .replace("workspace/**", "workspace/../secrets"),
        SVN_JSON.replace(
            "\"sandbox_profile\": \"plugin\"",
            "\"sandbox_profile\": \"unrestricted\"",
        ),
    ] {
        assert!(parse_manifest(manifest.as_bytes()).is_err(), "{manifest}");
    }
}
