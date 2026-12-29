//! Harnix V2 插件系统的纯数据契约、校验与规则判断（不读写磁盘、不引入网络与渲染）。

pub mod capability;
pub mod catalog;
pub mod l3;
pub mod lifecycle;
pub mod lock;
pub mod manifest;
pub mod registry;
pub mod resolve;
pub mod testing;
pub mod trust;
pub mod ui;

pub use capability::{
    Action, AgentLimits, CallContext, CapabilityGrant, Decision, GrantEffect, decide,
    decide_with_reason,
};
pub use catalog::{
    CatalogEntry, CatalogSnapshot, Conflict, Contribution, ContributionKind, ExecutionSide,
    build_catalog,
};
pub use lifecycle::{Event, Instance, InstanceRef, State, TransitionError, transition};
pub use lock::{
    LOCK_FILE, LOCK_SCHEMA_VERSION, LockEntry, LockSource, PluginLock, decode_lock, encode_lock,
};
pub use manifest::{
    ALT_MANIFEST_FILE, CapabilityDecl, Contributions, DependencyDecl, Diagnostic, FileFact,
    FileKind, HandlerKind, KeyBinding, MANIFEST_FILE, MANIFEST_SCHEMA_VERSION, MAX_WASM_MEMORY_MB,
    MAX_WASM_TIMEOUT_MS, Manifest, PaletteCommandDecl, ProcessRuntimeConfig, RuntimeConfig,
    ToolDecl, ViewDecl, WasmRuntimeConfig, World, check_exports, is_valid_local_name,
    is_valid_plugin_id, normalize_rel_path, parse_manifest, validate_files,
};
pub use resolve::{LoadOrder, Package, PackageRef, ResolveError, resolve};
pub use testing::{MockPluginHost, RecordedCall};
pub use trust::{Origin, SourceKind, SourcePolicy, TrustDecision, Verification, evaluate_source};

pub use lock::{InstallLedger, InstallRecord, LEDGER_SCHEMA_VERSION, decode_ledger, encode_ledger};
