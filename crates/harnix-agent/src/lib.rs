//! Harnix 单 Agent 顾问模式内核：双类 Provider 适配器、OS 沙箱与防篡改审计（M4a）。

pub mod audit;
pub mod crypto;
pub mod instructions;
pub mod mcp;
pub mod permissions;
pub mod provider;
pub mod roles;
pub mod runtime;
pub mod sandbox;

pub use audit::{
    AuditVerificationReport, DecryptedAuditRecord, SecretRedactor, TamperEvidentAuditLog,
};
pub use mcp::{
    McpFileSchema, McpManager, McpServerConfig, McpServerEntry, McpServerSnapshot, McpToolInfo,
    McpTrustRecord, compute_server_fingerprint,
};
pub use permissions::{
    ActiveGrant, ApprovalTokenManager, CommandDecision, GrantProfile, PermissionRules,
    SandboxDenialDiagnosis, detect_human_exec_trigger, diagnose_sandbox_denial, evaluate_command,
};
pub use provider::{
    AnthropicNativeAdapter, ChatMessage, ChatRequest, ChatResponse, ChatRole, ContentBlock,
    DataEgressMode, DegradationNotice, OpenAiCompatAdapter, ProviderCapabilities, ProviderConfig,
    ProviderError, ProviderKind, ProviderPreset, ResilientProvider, ResolvedCredential,
    StreamDelta, ToolSpec, Usage, check_egress_allowed, credential_status, find_preset,
    preset_providers, resolve_api_key, save_provider_credential,
};
pub use roles::{
    ModelBinding, RoleProfile, check_role_model_capabilities, load_roles,
    parse_provider_model_spec, parse_provider_model_target, preset_roles, resolve_model_binding,
};
pub use runtime::{
    AgentEvent, AgentLspBridge, AgentRunRequest, AgentRuntime, AgentRuntimeConfig, AgentSession,
    AgentSessionSummary, AgentStatusSnapshot, BoxFuture, CompactionState, ExecutionMode,
    PatchBatchItem, PendingGrantRequest, PendingPatch, PlanStep, RoleRoutingEntry,
    SessionBranchAction, SessionSearchHit, SessionTurnRequest, TaskProvenance, ToolExecutionRecord,
    TurnCheckpoint, apply_selected_hunks, build_role_routing_snapshot, estimate_message_tokens,
    estimate_messages_tokens, expand_at_mentions, three_way_merge_text,
};
pub use sandbox::{
    ALLOWED_PACKAGE_DOMAINS, CommandOutput, CommandOutputCallback, CommandRunOptions,
    DegradePolicy, PackageCacheProxy, SandboxBackend, SandboxError, SandboxPolicy, ShadowSnapshot,
    ShadowSnapshotManager, default_sandbox_backend, is_domain_allowed,
};
