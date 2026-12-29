//! 插件清单解析、静态路径校验、能力格式校验与 WIT 导出匹配。

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use semver::{Version, VersionReq};
use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};

pub const MANIFEST_FILE: &str = "harnix-plugin.json";
pub const ALT_MANIFEST_FILE: &str = ".harnix-plugin/plugin.json";
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;
pub const MAX_WASM_MEMORY_MB: u32 = 256;
pub const MAX_WASM_TIMEOUT_MS: u64 = 30_000;

/// 清单或文件校验错误诊断，定位到具体文件、字段与稳定错误码。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    pub file: String,
    pub field: String,
    pub code: String,
    pub message: String,
}

impl Diagnostic {
    pub fn new(
        file: impl Into<String>,
        field: impl Into<String>,
        code: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            file: file.into(),
            field: field.into(),
            code: code.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "[{}] {} ({}): {}",
            self.code, self.file, self.field, self.message
        )
    }
}

impl std::error::Error for Diagnostic {}

/// 单个能力声明：`(resource, action, scope)`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityDecl {
    pub resource: String,
    pub action: String,
    pub scope: Vec<String>,
    #[serde(default)]
    pub args_allow: Vec<String>,
}

/// 回调执行位置（仅允许声明 `wasm` 或 `process`，外部插件不能声明 `client` / `L1`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HandlerKind {
    Wasm,
    Process,
}

/// 命令面板命令声明。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaletteCommandDecl {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub handler: Option<HandlerKind>,
    #[serde(default)]
    pub default_key: Option<String>,
}

/// Agent 工具声明。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolDecl {
    pub name: String,
    pub summary: String,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub handler: Option<HandlerKind>,
    #[serde(default)]
    pub input_schema: Option<String>,
}

/// 声明式 UI 视图槽位声明。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewDecl {
    pub id: String,
    pub slot: String,
    pub title: String,
    #[serde(default)]
    pub handler: Option<HandlerKind>,
}

/// 插件快捷键建议（仅可引用包内贡献的命令）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyBinding {
    pub command: String,
    pub chord: String,
}

/// 插件贡献集合。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contributions {
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub commands: Vec<String>,
    #[serde(default)]
    pub agents: Vec<String>,
    #[serde(default)]
    pub themes: Vec<String>,
    #[serde(default)]
    pub highlights: BTreeMap<String, String>,
    #[serde(default)]
    pub keybindings: Vec<KeyBinding>,
    #[serde(default)]
    pub roles: Option<String>,
    #[serde(default)]
    pub hooks: Option<String>,
    #[serde(default)]
    pub mcp_servers: Option<String>,
    #[serde(default)]
    pub config_schema: Option<String>,
    #[serde(default)]
    pub palette_commands: Vec<PaletteCommandDecl>,
    #[serde(default)]
    pub tools: Vec<ToolDecl>,
    #[serde(default)]
    pub views: Vec<ViewDecl>,
}

/// L2 WASM 运行时声明。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WasmRuntimeConfig {
    pub entry: String,
    #[serde(default = "default_wasm_memory_mb")]
    pub memory_limit_mb: u32,
    #[serde(default = "default_wasm_timeout_ms")]
    pub timeout_ms: u64,
}

fn default_wasm_memory_mb() -> u32 {
    64
}

fn default_wasm_timeout_ms() -> u64 {
    5_000
}

/// L3 进程外运行时声明。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessRuntimeConfig {
    pub entry: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub protocol: String,
    pub transport: String,
    #[serde(default)]
    pub sandbox_profile: Option<String>,
}

/// 运行时配置。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeConfig {
    #[serde(default)]
    pub wasm: Option<WasmRuntimeConfig>,
    #[serde(default)]
    pub process: Option<ProcessRuntimeConfig>,
}

/// 插件依赖声明。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DependencyDecl {
    pub id: String,
    pub version: String,
}

/// 完整的插件清单结构（`harnix-plugin.json`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    pub version: String,
    pub api_version: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub publisher: Option<String>,
    #[serde(default)]
    pub activation_events: Vec<String>,
    pub capabilities: Vec<CapabilityDecl>,
    pub contributions: Contributions,
    #[serde(default)]
    pub runtime: Option<RuntimeConfig>,
    #[serde(default)]
    pub dependencies: Vec<DependencyDecl>,
}

impl Manifest {
    /// 判断该插件是否包含任何可执行声明（Hook、MCP、WASM、进程或回调 handler）。
    pub fn has_executable_entries(&self) -> bool {
        if self.contributions.hooks.is_some() || self.contributions.mcp_servers.is_some() {
            return true;
        }
        if let Some(rt) = &self.runtime
            && (rt.wasm.is_some() || rt.process.is_some())
        {
            return true;
        }
        self.contributions
            .palette_commands
            .iter()
            .any(|c| c.handler.is_some())
            || self.contributions.tools.iter().any(|t| t.handler.is_some())
            || self.contributions.views.iter().any(|v| v.handler.is_some())
    }
}

/// 磁盘扫描或测试夹具提供的文件事实（不含真实磁盘 I/O）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FileKind {
    File,
    Dir,
    Symlink,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileFact {
    pub path: String,
    pub kind: FileKind,
    pub executable: bool,
}

/// WIT world 分档（对应 `wit/plugin.wit` 中的三个 world）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum World {
    Base,
    Tool,
    Full,
}

/// 递归检查原始 JSON 字节中任意层级的重复键（不能先转 `serde_json::Value`，否则重复键会被静默覆盖）。
pub fn check_json_duplicate_keys(bytes: &[u8], file: &str) -> Result<(), Vec<Diagnostic>> {
    struct DupCheckSeed<'a> {
        file: &'a str,
        path: String,
        errors: &'a mut Vec<Diagnostic>,
    }

    impl<'de> de::DeserializeSeed<'de> for DupCheckSeed<'_> {
        type Value = ();

        fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: Deserializer<'de>,
        {
            deserializer.deserialize_any(DupCheckVisitor {
                file: self.file,
                path: self.path,
                errors: self.errors,
            })
        }
    }

    struct DupCheckVisitor<'a> {
        file: &'a str,
        path: String,
        errors: &'a mut Vec<Diagnostic>,
    }

    impl<'de> Visitor<'de> for DupCheckVisitor<'_> {
        type Value = ();

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("any valid JSON value")
        }

        fn visit_bool<E>(self, _: bool) -> Result<(), E> {
            Ok(())
        }
        fn visit_i64<E>(self, _: i64) -> Result<(), E> {
            Ok(())
        }
        fn visit_u64<E>(self, _: u64) -> Result<(), E> {
            Ok(())
        }
        fn visit_f64<E>(self, _: f64) -> Result<(), E> {
            Ok(())
        }
        fn visit_str<E>(self, _: &str) -> Result<(), E> {
            Ok(())
        }
        fn visit_string<E>(self, _: String) -> Result<(), E> {
            Ok(())
        }
        fn visit_unit<E>(self) -> Result<(), E> {
            Ok(())
        }
        fn visit_none<E>(self) -> Result<(), E> {
            Ok(())
        }
        fn visit_some<D>(self, deserializer: D) -> Result<(), D::Error>
        where
            D: Deserializer<'de>,
        {
            deserializer.deserialize_any(self)
        }

        fn visit_seq<A>(self, mut seq: A) -> Result<(), A::Error>
        where
            A: SeqAccess<'de>,
        {
            let mut idx = 0usize;
            while seq
                .next_element_seed(DupCheckSeed {
                    file: self.file,
                    path: format!("{}[{idx}]", self.path),
                    errors: self.errors,
                })?
                .is_some()
            {
                idx += 1;
            }
            Ok(())
        }

        fn visit_map<A>(self, mut map: A) -> Result<(), A::Error>
        where
            A: MapAccess<'de>,
        {
            let mut seen = BTreeSet::new();
            while let Some(key) = map.next_key::<String>()? {
                let child_path = if self.path.is_empty() {
                    key.clone()
                } else {
                    format!("{}.{key}", self.path)
                };
                if !seen.insert(key.clone()) {
                    self.errors.push(Diagnostic::new(
                        self.file,
                        child_path.clone(),
                        "DUPLICATE_KEY",
                        format!("JSON 对象中存在重复键 `{key}`"),
                    ));
                }
                map.next_value_seed(DupCheckSeed {
                    file: self.file,
                    path: child_path,
                    errors: self.errors,
                })?;
            }
            Ok(())
        }
    }

    let mut errors = Vec::new();
    let mut de = serde_json::Deserializer::from_slice(bytes);
    let seed = DupCheckSeed {
        file,
        path: String::new(),
        errors: &mut errors,
    };
    if let Err(err) = de::DeserializeSeed::deserialize(seed, &mut de) {
        errors.push(Diagnostic::new(
            file,
            "<root>",
            "INVALID_JSON",
            format!("JSON 语法错误: {err}"),
        ));
    } else if let Err(err) = de.end() {
        errors.push(Diagnostic::new(
            file,
            "<root>",
            "TRAILING_BYTES",
            format!("JSON 末尾存在多余内容: {err}"),
        ));
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// 解析并静态校验插件清单 JSON 字节。
pub fn parse_manifest(bytes: &[u8]) -> Result<Manifest, Vec<Diagnostic>> {
    check_json_duplicate_keys(bytes, MANIFEST_FILE)?;
    let manifest: Manifest = serde_json::from_slice(bytes).map_err(|err| {
        vec![Diagnostic::new(
            MANIFEST_FILE,
            "<root>",
            "INVALID_SCHEMA",
            format!("清单字段缺失或类型不合法: {err}"),
        )]
    })?;

    let mut diags = Vec::new();
    if manifest.schema_version != MANIFEST_SCHEMA_VERSION {
        diags.push(Diagnostic::new(
            MANIFEST_FILE,
            "schema_version",
            "UNSUPPORTED_SCHEMA_VERSION",
            format!(
                "仅支持 schema_version = {MANIFEST_SCHEMA_VERSION}，实际为 {}",
                manifest.schema_version
            ),
        ));
    }
    if !is_valid_plugin_id(&manifest.id) {
        diags.push(Diagnostic::new(
            MANIFEST_FILE,
            "id",
            "INVALID_PLUGIN_ID",
            format!(
                "插件 ID `{}` 非法（须为非空 ASCII 字母/数字/点/连字符/下划线，且禁止包含冒号）",
                manifest.id
            ),
        ));
    }
    if manifest.name.trim().is_empty() {
        diags.push(Diagnostic::new(
            MANIFEST_FILE,
            "name",
            "EMPTY_FIELD",
            "插件名称不能为空",
        ));
    }
    if Version::parse(manifest.version.trim()).is_err() {
        diags.push(Diagnostic::new(
            MANIFEST_FILE,
            "version",
            "INVALID_SEMVER",
            format!("插件版本 `{}` 不是合法语义化版本", manifest.version),
        ));
    }
    if VersionReq::parse(manifest.api_version.trim()).is_err() {
        diags.push(Diagnostic::new(
            MANIFEST_FILE,
            "api_version",
            "INVALID_VERSION_REQ",
            format!("api_version `{}` 不是合法版本区间", manifest.api_version),
        ));
    }

    // 校验能力声明
    for (idx, cap) in manifest.capabilities.iter().enumerate() {
        let field = format!("capabilities[{idx}]");
        if !is_known_capability(&cap.resource, &cap.action) {
            diags.push(Diagnostic::new(
                MANIFEST_FILE,
                field.clone(),
                "UNKNOWN_CAPABILITY",
                format!("未识别的能力 `{}.{}`", cap.resource, cap.action),
            ));
        }
        if cap.scope.is_empty()
            || cap.scope.iter().any(|s| {
                s.trim().is_empty()
                    || s.trim() != s
                    || s.contains('\0')
                    || (matches!(cap.resource.as_str(), "fs" | "lsp" | "vcs")
                        && (s.ends_with(['/', '\\']) || normalize_rel_path(s).is_none()))
            })
        {
            diags.push(Diagnostic::new(
                MANIFEST_FILE,
                format!("{field}.scope"),
                "INVALID_SCOPE",
                "能力作用域为空或路径无效",
            ));
        }
    }

    // 校验运行时声明
    if let Some(rt) = &manifest.runtime {
        if let Some(wasm) = &rt.wasm {
            validate_declared_rel_path(&wasm.entry, "runtime.wasm.entry", false, &mut diags);
            if wasm.memory_limit_mb == 0 || wasm.memory_limit_mb > MAX_WASM_MEMORY_MB {
                diags.push(Diagnostic::new(
                    MANIFEST_FILE,
                    "runtime.wasm.memory_limit_mb",
                    "INVALID_LIMIT",
                    format!("WASM 内存上限须在 1..={MAX_WASM_MEMORY_MB} MiB 之间"),
                ));
            }
            if wasm.timeout_ms == 0 || wasm.timeout_ms > MAX_WASM_TIMEOUT_MS {
                diags.push(Diagnostic::new(
                    MANIFEST_FILE,
                    "runtime.wasm.timeout_ms",
                    "INVALID_LIMIT",
                    format!("WASM 超时须在 1..={MAX_WASM_TIMEOUT_MS} ms 之间"),
                ));
            }
        }
        if let Some(proc_cfg) = &rt.process {
            validate_declared_rel_path(&proc_cfg.entry, "runtime.process.entry", false, &mut diags);
            if proc_cfg
                .sandbox_profile
                .as_deref()
                .is_some_and(|p| p != "plugin")
            {
                diags.push(Diagnostic::new(
                    MANIFEST_FILE,
                    "runtime.process.sandbox_profile",
                    "INVALID_SANDBOX_PROFILE",
                    "独立进程只能使用插件沙箱",
                ));
            }
            if crate::l3::L3Protocol::parse(&proc_cfg.protocol).is_err() {
                diags.push(Diagnostic::new(
                    MANIFEST_FILE,
                    "runtime.process.protocol",
                    "INVALID_PROTOCOL",
                    format!("不支持的 L3 协议 `{}`", proc_cfg.protocol),
                ));
            }
            if !matches!(proc_cfg.transport.as_str(), "stdio" | "uds" | "named-pipe") {
                diags.push(Diagnostic::new(
                    MANIFEST_FILE,
                    "runtime.process.transport",
                    "INVALID_TRANSPORT",
                    format!("不支持的 L3 传输 `{}`", proc_cfg.transport),
                ));
            }
        }
    }

    let has_wasm = manifest
        .runtime
        .as_ref()
        .is_some_and(|rt| rt.wasm.is_some());
    let has_proc = manifest
        .runtime
        .as_ref()
        .is_some_and(|rt| rt.process.is_some());

    // 校验贡献路径、重复映射、本地名与 handler 对应关系
    let mut seen_mappings = BTreeSet::new();
    let check_mapping = |raw: &str,
                         field: &str,
                         allow_dir: bool,
                         seen: &mut BTreeSet<String>,
                         diags: &mut Vec<Diagnostic>| {
        if let Some(norm) = validate_declared_rel_path(raw, field, allow_dir, diags)
            && !seen.insert(norm.clone())
        {
            diags.push(Diagnostic::new(
                MANIFEST_FILE,
                field,
                "DUPLICATE_FILE_MAPPING",
                format!("路径 `{norm}` 在贡献声明中重复映射"),
            ));
        }
    };

    for (i, p) in manifest.contributions.skills.iter().enumerate() {
        check_mapping(
            p,
            &format!("contributions.skills[{i}]"),
            true,
            &mut seen_mappings,
            &mut diags,
        );
    }
    for (i, p) in manifest.contributions.commands.iter().enumerate() {
        check_mapping(
            p,
            &format!("contributions.commands[{i}]"),
            true,
            &mut seen_mappings,
            &mut diags,
        );
    }
    for (i, p) in manifest.contributions.agents.iter().enumerate() {
        check_mapping(
            p,
            &format!("contributions.agents[{i}]"),
            true,
            &mut seen_mappings,
            &mut diags,
        );
    }
    for (i, p) in manifest.contributions.themes.iter().enumerate() {
        check_mapping(
            p,
            &format!("contributions.themes[{i}]"),
            true,
            &mut seen_mappings,
            &mut diags,
        );
    }
    for (lang, p) in &manifest.contributions.highlights {
        if lang.trim().is_empty() || lang.contains(':') {
            diags.push(Diagnostic::new(
                MANIFEST_FILE,
                format!("contributions.highlights.{lang}"),
                "INVALID_LOCAL_NAME",
                format!("非法高亮语言标识 `{lang}`"),
            ));
        }
        check_mapping(
            p,
            &format!("contributions.highlights.{lang}"),
            false,
            &mut seen_mappings,
            &mut diags,
        );
    }
    if let Some(p) = &manifest.contributions.roles {
        check_mapping(
            p,
            "contributions.roles",
            false,
            &mut seen_mappings,
            &mut diags,
        );
    }
    if let Some(p) = &manifest.contributions.hooks {
        check_mapping(
            p,
            "contributions.hooks",
            false,
            &mut seen_mappings,
            &mut diags,
        );
    }
    if let Some(p) = &manifest.contributions.mcp_servers {
        check_mapping(
            p,
            "contributions.mcp_servers",
            false,
            &mut seen_mappings,
            &mut diags,
        );
    }
    if let Some(p) = &manifest.contributions.config_schema {
        check_mapping(
            p,
            "contributions.config_schema",
            false,
            &mut seen_mappings,
            &mut diags,
        );
    }

    let mut seen_cmd_ids = BTreeSet::new();
    for (i, cmd) in manifest.contributions.palette_commands.iter().enumerate() {
        let field = format!("contributions.palette_commands[{i}]");
        if !is_valid_local_name(&cmd.id) {
            diags.push(Diagnostic::new(
                MANIFEST_FILE,
                format!("{field}.id"),
                "INVALID_LOCAL_NAME",
                format!("命令本地名 `{}` 非法（不能空或含冒号）", cmd.id),
            ));
        } else if !seen_cmd_ids.insert(cmd.id.clone()) {
            diags.push(Diagnostic::new(
                MANIFEST_FILE,
                format!("{field}.id"),
                "DUPLICATE_CONTRIBUTION",
                format!("命令 `{}` 重复声明", cmd.id),
            ));
        }
        if cmd.title.trim().is_empty() {
            diags.push(Diagnostic::new(
                MANIFEST_FILE,
                format!("{field}.title"),
                "EMPTY_FIELD",
                "命令标题不能为空",
            ));
        }
        check_handler_binding(
            cmd.handler,
            has_wasm,
            has_proc,
            &format!("{field}.handler"),
            &mut diags,
        );
    }

    let mut seen_tools = BTreeSet::new();
    for (i, tool) in manifest.contributions.tools.iter().enumerate() {
        let field = format!("contributions.tools[{i}]");
        if !is_valid_local_name(&tool.name) {
            diags.push(Diagnostic::new(
                MANIFEST_FILE,
                format!("{field}.name"),
                "INVALID_LOCAL_NAME",
                format!("工具本地名 `{}` 非法（不能空或含冒号）", tool.name),
            ));
        } else if !seen_tools.insert(tool.name.clone()) {
            diags.push(Diagnostic::new(
                MANIFEST_FILE,
                format!("{field}.name"),
                "DUPLICATE_CONTRIBUTION",
                format!("工具 `{}` 重复声明", tool.name),
            ));
        }
        if tool.summary.trim().is_empty() {
            diags.push(Diagnostic::new(
                MANIFEST_FILE,
                format!("{field}.summary"),
                "EMPTY_FIELD",
                "工具摘要不能为空",
            ));
        }
        if tool.handler.is_none() {
            diags.push(Diagnostic::new(
                MANIFEST_FILE,
                format!("{field}.handler"),
                "MISSING_HANDLER",
                "工具必须指定执行入口",
            ));
        }
        check_handler_binding(
            tool.handler,
            has_wasm,
            has_proc,
            &format!("{field}.handler"),
            &mut diags,
        );
        if let Some(schema) = &tool.input_schema {
            validate_declared_rel_path(schema, &format!("{field}.input_schema"), false, &mut diags);
        }
    }

    let mut seen_views = BTreeSet::new();
    for (i, view) in manifest.contributions.views.iter().enumerate() {
        let field = format!("contributions.views[{i}]");
        if !is_valid_local_name(&view.id) {
            diags.push(Diagnostic::new(
                MANIFEST_FILE,
                format!("{field}.id"),
                "INVALID_LOCAL_NAME",
                format!("视图 ID `{}` 非法（不能空或含冒号）", view.id),
            ));
        } else if !seen_views.insert(view.id.clone()) {
            diags.push(Diagnostic::new(
                MANIFEST_FILE,
                format!("{field}.id"),
                "DUPLICATE_CONTRIBUTION",
                format!("视图 `{}` 重复声明", view.id),
            ));
        }
        if !matches!(
            view.slot.as_str(),
            "drawer_tab" | "sidebar_section" | "statusbar_item" | "agent_tool_card" | "modal_form"
        ) {
            diags.push(Diagnostic::new(
                MANIFEST_FILE,
                format!("{field}.slot"),
                "INVALID_SLOT",
                format!("不支持的视图槽位 `{}`", view.slot),
            ));
        }
        check_handler_binding(
            view.handler,
            has_wasm,
            has_proc,
            &format!("{field}.handler"),
            &mut diags,
        );
    }

    for (i, kb) in manifest.contributions.keybindings.iter().enumerate() {
        let field = format!("contributions.keybindings[{i}]");
        if !is_valid_local_name(&kb.command) {
            diags.push(Diagnostic::new(
                MANIFEST_FILE,
                format!("{field}.command"),
                "INVALID_LOCAL_NAME",
                format!(
                    "键位引用的命令名 `{}` 非法（只能引用包内本地命令名）",
                    kb.command
                ),
            ));
        }
        if kb.chord.trim().is_empty() {
            diags.push(Diagnostic::new(
                MANIFEST_FILE,
                format!("{field}.chord"),
                "EMPTY_FIELD",
                "快捷键组合不能为空",
            ));
        }
    }

    let mut seen_deps = BTreeSet::new();
    for (i, dep) in manifest.dependencies.iter().enumerate() {
        let field = format!("dependencies[{i}]");
        if !is_valid_plugin_id(&dep.id) {
            diags.push(Diagnostic::new(
                MANIFEST_FILE,
                format!("{field}.id"),
                "INVALID_PLUGIN_ID",
                format!("依赖插件 ID `{}` 非法", dep.id),
            ));
        } else if dep.id == manifest.id {
            diags.push(Diagnostic::new(
                MANIFEST_FILE,
                format!("{field}.id"),
                "SELF_DEPENDENCY",
                "插件不能依赖自身",
            ));
        } else if !seen_deps.insert(dep.id.clone()) {
            diags.push(Diagnostic::new(
                MANIFEST_FILE,
                format!("{field}.id"),
                "DUPLICATE_DEPENDENCY",
                format!("重复声明依赖 `{}`", dep.id),
            ));
        }
        if VersionReq::parse(dep.version.trim()).is_err() {
            diags.push(Diagnostic::new(
                MANIFEST_FILE,
                format!("{field}.version"),
                "INVALID_VERSION_REQ",
                format!("依赖版本要求 `{}` 不是合法语义化区间", dep.version),
            ));
        }
    }

    if diags.is_empty() {
        Ok(manifest)
    } else {
        Err(diags)
    }
}

/// 核对清单引用的所有文件、目录与包内实际文件事实是否合法一致。
pub fn validate_files(m: &Manifest, files: &[FileFact]) -> Result<(), Vec<Diagnostic>> {
    let mut diags = Vec::new();
    let mut norm_files: BTreeMap<String, &FileFact> = BTreeMap::new();

    for fact in files {
        let Some(norm) = normalize_rel_path(&fact.path) else {
            diags.push(Diagnostic::new(
                fact.path.clone(),
                "files",
                "INVALID_PATH",
                format!(
                    "包内路径 `{}` 非法（禁止绝对路径、父路径或空路径）",
                    fact.path
                ),
            ));
            continue;
        };
        if fact.kind == FileKind::Symlink {
            diags.push(Diagnostic::new(
                norm.clone(),
                "files",
                "SYMLINK_FORBIDDEN",
                format!("包内禁止包含符号链接 `{norm}`"),
            ));
            continue;
        }
        if fact.kind == FileKind::Other {
            diags.push(Diagnostic::new(
                norm.clone(),
                "files",
                "SPECIAL_FILE_FORBIDDEN",
                format!("包内禁止包含特殊文件 `{norm}`"),
            ));
            continue;
        }
        if norm_files.insert(norm.clone(), fact).is_some() {
            diags.push(Diagnostic::new(
                norm.clone(),
                "files",
                "DUPLICATE_CANONICAL_PATH",
                format!("规范化后存在重复路径 `{norm}`"),
            ));
        }
    }

    if norm_files.contains_key(MANIFEST_FILE) && norm_files.contains_key(ALT_MANIFEST_FILE) {
        diags.push(Diagnostic::new(
            ALT_MANIFEST_FILE,
            "<root>",
            "DUAL_MANIFEST",
            "禁止同时存在 harnix-plugin.json 与 .harnix-plugin/plugin.json",
        ));
    }

    let regular_files: BTreeSet<&str> = norm_files
        .iter()
        .filter(|(_, f)| f.kind == FileKind::File)
        .map(|(p, _)| p.as_str())
        .collect();

    let require_file = |raw: &str, field: &str, diags: &mut Vec<Diagnostic>| {
        let Some(norm) = normalize_rel_path(raw) else {
            diags.push(Diagnostic::new(
                MANIFEST_FILE,
                field,
                "INVALID_PATH",
                format!("非法文件引用 `{raw}`"),
            ));
            return;
        };
        if !regular_files.contains(norm.as_str()) {
            diags.push(Diagnostic::new(
                MANIFEST_FILE,
                field,
                "MISSING_FILE",
                format!("引用的普通文件 `{norm}` 不存在"),
            ));
        }
    };

    let require_dir_or_file = |raw: &str, field: &str, diags: &mut Vec<Diagnostic>| {
        let is_dir = raw.ends_with('/');
        let trimmed = raw.trim_end_matches('/');
        let Some(norm) = normalize_rel_path(trimmed) else {
            diags.push(Diagnostic::new(
                MANIFEST_FILE,
                field,
                "INVALID_PATH",
                format!("非法路径引用 `{raw}`"),
            ));
            return;
        };
        if is_dir {
            let prefix = format!("{norm}/");
            if !regular_files.iter().any(|p| p.starts_with(&prefix)) {
                diags.push(Diagnostic::new(
                    MANIFEST_FILE,
                    field,
                    "EMPTY_CONTRIBUTION_DIR",
                    format!("目录 `{raw}` 下未找到任何普通文件"),
                ));
            }
        } else if !regular_files.contains(norm.as_str()) {
            let prefix = format!("{norm}/");
            if !regular_files.iter().any(|p| p.starts_with(&prefix)) {
                diags.push(Diagnostic::new(
                    MANIFEST_FILE,
                    field,
                    "MISSING_FILE",
                    format!("引用路径 `{norm}` 不存在"),
                ));
            }
        }
    };

    for (i, p) in m.contributions.skills.iter().enumerate() {
        require_dir_or_file(p, &format!("contributions.skills[{i}]"), &mut diags);
    }
    for (i, p) in m.contributions.commands.iter().enumerate() {
        require_dir_or_file(p, &format!("contributions.commands[{i}]"), &mut diags);
    }
    for (i, p) in m.contributions.agents.iter().enumerate() {
        require_dir_or_file(p, &format!("contributions.agents[{i}]"), &mut diags);
    }
    for (i, p) in m.contributions.themes.iter().enumerate() {
        require_dir_or_file(p, &format!("contributions.themes[{i}]"), &mut diags);
    }
    for (lang, p) in &m.contributions.highlights {
        require_file(p, &format!("contributions.highlights.{lang}"), &mut diags);
    }
    if let Some(p) = &m.contributions.roles {
        require_file(p, "contributions.roles", &mut diags);
    }
    if let Some(p) = &m.contributions.hooks {
        require_file(p, "contributions.hooks", &mut diags);
    }
    if let Some(p) = &m.contributions.mcp_servers {
        require_file(p, "contributions.mcp_servers", &mut diags);
    }
    if let Some(p) = &m.contributions.config_schema {
        require_file(p, "contributions.config_schema", &mut diags);
    }
    for (i, tool) in m.contributions.tools.iter().enumerate() {
        if let Some(schema) = &tool.input_schema {
            require_file(
                schema,
                &format!("contributions.tools[{i}].input_schema"),
                &mut diags,
            );
        }
    }
    if let Some(rt) = &m.runtime {
        if let Some(wasm) = &rt.wasm {
            require_file(&wasm.entry, "runtime.wasm.entry", &mut diags);
        }
        if let Some(proc_cfg) = &rt.process {
            require_file(&proc_cfg.entry, "runtime.process.entry", &mut diags);
        }
    }

    // 校验 keybindings 只能引用本包内贡献的命令（palette_commands 或 commands/ 下的 .md 文件名）
    let mut local_commands: BTreeSet<String> = m
        .contributions
        .palette_commands
        .iter()
        .map(|c| c.id.clone())
        .collect();
    for raw_dir in &m.contributions.commands {
        let trimmed = raw_dir.trim_end_matches('/');
        let Some(norm_dir) = normalize_rel_path(trimmed) else {
            continue;
        };
        let prefix = format!("{norm_dir}/");
        for file_path in &regular_files {
            if let Some(rest) = file_path.strip_prefix(&prefix)
                && !rest.contains('/')
                && let Some(stem) = rest.strip_suffix(".md")
                && !stem.is_empty()
            {
                local_commands.insert(stem.to_string());
            } else if *file_path == norm_dir
                && let Some(name) = file_path.rsplit('/').next()
                && let Some(stem) = name.strip_suffix(".md")
                && !stem.is_empty()
            {
                local_commands.insert(stem.to_string());
            }
        }
    }
    for (i, kb) in m.contributions.keybindings.iter().enumerate() {
        if !local_commands.contains(&kb.command) {
            diags.push(Diagnostic::new(
                MANIFEST_FILE,
                format!("contributions.keybindings[{i}].command"),
                "UNKNOWN_KEYBINDING_COMMAND",
                format!("键位引用的命令 `{}` 不在当前插件的命令贡献中", kb.command),
            ));
        }
    }

    if diags.is_empty() { Ok(()) } else { Err(diags) }
}

/// 核对组件实际导出的接口名列表是否满足指定 WIT `World` 的全部必需导出。
pub fn check_exports(world: World, names: &[String]) -> Result<(), Diagnostic> {
    let normalized: BTreeSet<String> = names.iter().map(|n| normalize_export_name(n)).collect();
    let required: &[&str] = match world {
        World::Base => &["activate", "deactivate"],
        World::Tool => &["activate", "deactivate", "tools"],
        World::Full => &[
            "activate",
            "deactivate",
            "tools",
            "commands",
            "context",
            "hooks",
            "events",
            "views",
        ],
    };
    for &req in required {
        if !normalized.contains(req) {
            return Err(Diagnostic::new(
                "wit/plugin.wit",
                req,
                "MISSING_EXPORT",
                format!("组件缺少 `{world:?}` 所需的导出 `{req}`"),
            ));
        }
    }
    Ok(())
}

fn normalize_export_name(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_ver = trimmed.split('@').next().unwrap_or(trimmed);
    without_ver
        .rsplit('/')
        .next()
        .unwrap_or(without_ver)
        .to_string()
}

fn check_handler_binding(
    handler: Option<HandlerKind>,
    has_wasm: bool,
    has_proc: bool,
    field: &str,
    diags: &mut Vec<Diagnostic>,
) {
    match handler {
        Some(HandlerKind::Wasm) if !has_wasm => {
            diags.push(Diagnostic::new(
                MANIFEST_FILE,
                field,
                "MISSING_RUNTIME",
                "贡献声明了 handler = wasm，但清单缺少 runtime.wasm 入口",
            ));
        }
        Some(HandlerKind::Process) if !has_proc => {
            diags.push(Diagnostic::new(
                MANIFEST_FILE,
                field,
                "MISSING_RUNTIME",
                "贡献声明了 handler = process，但清单缺少 runtime.process 入口",
            ));
        }
        _ => {}
    }
}

pub fn is_valid_plugin_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.starts_with('.')
        && !id.ends_with('.')
        && !id.contains("..")
        && !id.contains(':')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

pub fn is_valid_local_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.contains(':')
        && !name.contains('/')
        && !name.contains('\\')
        && !name.chars().any(char::is_whitespace)
}

fn is_known_capability(resource: &str, action: &str) -> bool {
    matches!(
        (resource, action),
        ("fs", "read" | "write" | "delete")
            | ("vcs", "read" | "write")
            | ("proc", "exec")
            | ("net", "fetch")
            | ("lsp", "query")
            | ("storage", "kv")
            | ("config", "read")
            | ("events", "subscribe")
            | ("hook", "intercept")
            | ("ui", "panel" | "statusbar")
            | ("agent", "tool.register" | "context" | "spawn" | "skill")
    )
}

/// 规范化包内相对路径：拒绝绝对路径、Windows 盘符、父目录穿越 `..`、空路径与 NUL 字符。
pub fn normalize_rel_path(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.contains('\0') {
        return None;
    }
    let replaced = raw.replace('\\', "/");
    if replaced.starts_with('/') {
        return None;
    }
    // 拒绝 Windows 盘符前缀（如 C:/foo）
    if replaced.as_bytes().get(1) == Some(&b':') {
        return None;
    }
    let mut parts = Vec::new();
    for seg in replaced.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return None;
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

fn validate_declared_rel_path(
    raw: &str,
    field: &str,
    allow_trailing_slash: bool,
    diags: &mut Vec<Diagnostic>,
) -> Option<String> {
    let trimmed = if allow_trailing_slash {
        raw.trim_end_matches('/')
    } else {
        raw
    };
    if !allow_trailing_slash && raw.ends_with('/') {
        diags.push(Diagnostic::new(
            MANIFEST_FILE,
            field,
            "EXPECTED_FILE_PATH",
            format!("字段 `{field}` 必须指向普通文件，不能以 `/` 结尾: `{raw}`"),
        ));
        return None;
    }
    match normalize_rel_path(trimmed) {
        Some(norm) => Some(if allow_trailing_slash && raw.ends_with('/') {
            format!("{norm}/")
        } else {
            norm
        }),
        None => {
            diags.push(Diagnostic::new(
                MANIFEST_FILE,
                field,
                "INVALID_PATH",
                format!("字段 `{field}` 包含非法相对路径 `{raw}`"),
            ));
            None
        }
    }
}
