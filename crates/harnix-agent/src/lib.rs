//! Harnix 单 Agent 顾问模式内核：双类 Provider 适配器、OS 沙箱与防篡改审计（M4a）。

pub mod audit;
pub mod connections;
pub mod crypto;
pub mod extensions;
pub mod index;
pub mod instructions;
pub mod mcp;
pub mod memory;
pub mod permissions;
pub mod provider;
pub mod roles;
pub mod runtime;
pub mod sandbox;
pub mod web;

pub use audit::{
    AuditVerificationReport, DecryptedAuditRecord, SecretRedactor, TamperEvidentAuditLog,
};
pub use connections::{
    CredentialSnapshot, MigrationResult, connection_credential_status, effective_base_url,
    find_connection, load_and_resolve_provider_connections, normalize_base_url,
    resolve_connection_credential, resolve_provider_connections,
};
pub use extensions::{
    BUILTIN_SLASH_COMMANDS, CustomSlashCommand, PostToolUseHook, PreToolUseHook, StopHook,
    hook_matches, load_custom_commands, load_post_tool_use_hooks, load_pre_tool_use_hooks,
    load_stop_hooks, pre_tool_hook_matches, render_custom_command,
};
pub use index::{CodeIndexManager, CodeIndexStats, CodeSearchHit, IndexedSymbol, SymbolSearchHit};
pub use mcp::{
    McpFileSchema, McpManager, McpPromptArgInfo, McpPromptInfo, McpResourceInfo,
    McpResourceTemplateInfo, McpSamplingHandler, McpSamplingRequest, McpServerConfig,
    McpServerEntry, McpServerSnapshot, McpToolInfo, McpTrustRecord, compute_server_fingerprint,
    normalize_transport,
};
pub use memory::{
    MAX_MEMORY_BYTES, PersistentMemoryBundle, contains_secret_like_pattern, load_persistent_memory,
    project_memory_path, summarize_memory, update_memory_file, user_memory_path,
};
pub use permissions::{
    ActiveGrant, ApprovalTokenManager, CommandDecision, GrantProfile, PermissionRules,
    SandboxDenialDiagnosis, detect_human_exec_trigger, diagnose_sandbox_denial, evaluate_command,
};
pub use provider::{
    AnthropicNativeAdapter, ChatMessage, ChatRequest, ChatResponse, ChatRole, ContentBlock,
    DataEgressMode, DegradationNotice, DiscoveredModel, OpenAiCompatAdapter, ProviderCapabilities,
    ProviderConfig, ProviderError, ProviderKind, ProviderModelsResult, ProviderPreset,
    ReasoningEffort, ResilientProvider, ResolvedCredential, StreamDelta, ToolSpec, Usage,
    build_models_endpoint_url, check_egress_allowed, configured_provider_preset_models,
    credential_status, delete_provider_credential, detect_image_mime, encode_base64,
    fallback_models_for_connections, fetch_all_configured_provider_models,
    fetch_models_for_connections, fetch_provider_models, find_preset,
    is_chat_capable_model, model_supports_reasoning, model_supports_reasoning_effort,
    model_supports_vision, preset_providers,
    resolve_api_key, save_provider_credential,
};
pub use roles::{
    AutoModelDecision, AutoSelectionContext, ModelBinding, RoleProfile,
    check_role_model_capabilities, is_auto_spec, load_roles, parse_provider_model_spec,
    parse_provider_model_target, preset_roles, resolve_model_binding, select_auto_model,
};
pub use runtime::{
    ActiveTaskInfo, AgentEvent, AgentLspBridge, AgentLspCodeAction, AgentLspTextEdit,
    AgentRunRequest, AgentRuntime, AgentRuntimeConfig, AgentSession, AgentSessionSummary,
    AgentStatusSnapshot, BackgroundProcessInfo, BoxFuture, CompactionState, ExecutionMode,
    GitCommitDraft, InlineEditResult, InlineImage, PatchBatchItem, PendingGrantRequest,
    PendingPatch, PendingUserQuestion, PlanStep, RoleRoutingEntry, SessionBranchAction,
    SessionBranchResult, SessionSearchHit, SessionTurnRequest, TaskProvenance, ToolExecutionRecord,
    TurnCheckpoint, UserQuestionAnswer, apply_lsp_text_edits, apply_selected_hunks,
    build_role_routing_snapshot, estimate_message_tokens, estimate_messages_tokens,
    expand_at_mentions, expand_at_mentions_with_images, strip_markdown_code_fence,
    three_way_merge_text,
};
pub use sandbox::{
    ALLOWED_PACKAGE_DOMAINS, BackgroundPollSnapshot, BackgroundSandboxProcess, CommandOutput,
    CommandOutputCallback, CommandRunOptions, DegradePolicy, PackageCacheProxy, SandboxBackend,
    SandboxError, SandboxPolicy, ShadowSnapshot, ShadowSnapshotManager, default_sandbox_backend,
    is_domain_allowed, spawn_background_with_degrade_gate,
};
pub use web::{fetch_web_page, html_to_readable_text, search_web_docs, validate_web_url};
