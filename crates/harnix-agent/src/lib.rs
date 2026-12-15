//! Harnix 单 Agent 顾问模式内核：双类 Provider 适配器、OS 沙箱与防篡改审计（M4a）。

pub mod audit;
pub mod crypto;
pub mod instructions;
pub mod permissions;
pub mod provider;
pub mod roles;
pub mod runtime;
pub mod sandbox;

pub use audit::{
    AuditVerificationReport, DecryptedAuditRecord, SecretRedactor, TamperEvidentAuditLog,
};
pub use permissions::{
    ActiveGrant, ApprovalTokenManager, CommandDecision, GrantProfile, PermissionRules,
    detect_human_exec_trigger, evaluate_command,
};
pub use provider::{
    AnthropicNativeAdapter, ChatMessage, ChatRequest, ChatResponse, ChatRole, ContentBlock,
    DataEgressMode, DegradationNotice, OpenAiCompatAdapter, ProviderCapabilities, ProviderConfig,
    ProviderError, ProviderKind, ProviderPreset, ResilientProvider, StreamDelta, ToolSpec, Usage,
    check_egress_allowed, find_preset, preset_providers,
};
pub use roles::{ModelBinding, RoleProfile, load_roles, preset_roles, resolve_model_binding};
pub use runtime::{
    AgentEvent, AgentRunRequest, AgentRuntime, AgentRuntimeConfig, AgentStatusSnapshot,
    PendingGrantRequest, PendingPatch, TaskProvenance, ToolExecutionRecord,
};
pub use sandbox::{
    ALLOWED_PACKAGE_DOMAINS, CommandOutput, DegradePolicy, PackageCacheProxy, SandboxBackend,
    SandboxError, SandboxPolicy, ShadowSnapshot, ShadowSnapshotManager, default_sandbox_backend,
    is_domain_allowed,
};
