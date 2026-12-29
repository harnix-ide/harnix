//! Harnix 单 Agent 顾问模式内核：双类 Provider 适配器、OS 沙箱与防篡改审计（M4a）。

pub mod audit;
pub mod browser_verify;
pub mod connections;
pub mod contributions;
pub mod crypto;
pub mod custom_agents;
pub mod extensions;
pub mod index;
pub mod instructions;
pub mod mcp;
pub mod memory;
pub mod permissions;
pub mod provider;
pub mod provider_protocols;
pub mod roles;
pub mod runtime;
pub mod sandbox;
pub mod skills;
pub mod web;

pub use audit::{
    AuditVerificationReport, DecryptedAuditRecord, SecretRedactor, TamperEvidentAuditLog,
};
pub use browser_verify::{
    BrowserInspectOptions, BrowserInspectResult, discover_headless_browser,
    inspect_web_page_headless,
};
pub use connections::{
    CredentialSnapshot, MigrationResult, connection_credential_status, effective_base_url,
    find_connection, load_and_resolve_provider_connections, normalize_base_url,
    resolve_connection_credential, resolve_provider_connections,
};
pub use contributions::{
    ContributionEntry, ContributionError, ContributionKey, ContributionKind, ContributionSnapshot,
    ContributionSource, EmptySource, ParsedEntry, PluginHookOutcome, PluginMcpServerInfo,
    PluginProvenanceRef, PluginToolCall, PluginToolResult, PluginTurn, ResolvedScopedName,
    parse_entries, resolve_scoped_name,
};
pub use custom_agents::{
    CustomSubagentSpec, discover_custom_subagents, find_custom_subagent,
    format_available_custom_agents, parse_plugin_subagent_from_bytes,
};
pub use extensions::{
    BUILTIN_SLASH_COMMANDS, CustomSlashCommand, HookJsonDecision, LifecycleHook, PostToolUseHook,
    PreToolUseHook, StopHook, hook_matches, load_custom_commands, load_lifecycle_hooks_merged,
    load_post_tool_use_hooks, load_post_tool_use_hooks_merged, load_pre_tool_use_hooks,
    load_pre_tool_use_hooks_merged, load_stop_hooks, parse_command_from_bytes,
    parse_hook_json_decision, pre_tool_hook_matches, render_custom_command,
};
pub use index::{CodeIndexManager, CodeIndexStats, CodeSearchHit, IndexedSymbol, SymbolSearchHit};
pub use mcp::{
    McpFileSchema, McpManager, McpPromptArgInfo, McpPromptInfo, McpResourceInfo,
    McpResourceTemplateInfo, McpSamplingHandler, McpSamplingRequest, McpServerConfig,
    McpServerEntry, McpServerSnapshot, McpToolInfo, McpTrustRecord, compute_server_fingerprint,
    normalize_transport,
};
pub use memory::{
    MAX_MEMORY_BYTES, MemoryConsolidationReport, MemoryTopicIndexEntry, PersistentMemoryBundle,
    consolidate_persistent_memory, contains_secret_like_pattern, load_persistent_memory,
    project_memory_path, project_memory_topics_dir, read_memory_topic, search_memories,
    summarize_memory, update_memory_file, update_memory_topic_file, user_memory_path,
    user_memory_topics_dir,
};
pub use permissions::{
    ActiveGrant, ApprovalTokenManager, CommandDecision, GrantProfile, PermissionRules,
    SandboxDenialDiagnosis, detect_human_exec_trigger, diagnose_sandbox_denial, evaluate_command,
};
pub use provider::{
    AnthropicNativeAdapter, ChatMessage, ChatRequest, ChatResponse, ChatRole, ContentBlock,
    DataEgressMode, DegradationNotice, DiscoveredModel, OpenAiCompatAdapter, ProviderCapabilities,
    ProviderConfig, ProviderError, ProviderKind, ProviderModelsResult, ProviderPreset,
    ReasoningEffort, ResilientProvider, ResolvedCredential, StreamDelta, ToolAttachment, ToolSpec,
    Usage, build_models_endpoint_url, check_egress_allowed, configured_provider_preset_models,
    credential_status, delete_provider_credential, detect_image_mime, encode_base64,
    fallback_models_for_connections, fetch_all_configured_provider_models,
    fetch_models_for_connections, fetch_provider_models, find_preset, is_chat_capable_model,
    model_supports_reasoning, model_supports_reasoning_effort, model_supports_vision,
    preset_providers, resolve_api_key, save_provider_credential,
};
pub use provider_protocols::{GeminiNativeAdapter, OpenAiResponsesAdapter};
pub use roles::{
    AutoModelDecision, AutoSelectionContext, ModelBinding, RoleProfile,
    check_role_model_capabilities, is_auto_spec, load_roles, parse_plugin_roles_from_bytes,
    parse_provider_model_spec, parse_provider_model_target, preset_roles, resolve_model_binding,
    select_auto_model,
};
pub use runtime::{
    ActiveTaskInfo, AgentEvent, AgentLspBridge, AgentLspCodeAction, AgentLspTextEdit,
    AgentRunRequest, AgentRuntime, AgentRuntimeConfig, AgentSession, AgentSessionSummary,
    AgentStatusSnapshot, BackgroundProcessInfo, BoxFuture, BudgetCheckOutcome, BudgetPolicy,
    CompactionState, DeferredToolRegistry, EditDiagnosticsTracker, EditMatchStrategy,
    ExecutionMode, GitCommitDraft, InlineEditResult, InlineImage, PatchBatchItem, PatchFileOp,
    PendingGrantRequest, PendingPatch, PendingUserQuestion, PlanStep, RoleRoutingEntry,
    SessionBranchAction, SessionBranchResult, SessionSearchHit, SessionTurnRequest, TaskProvenance,
    ToolExecutionRecord, TurnCheckpoint, UserQuestionAnswer, apply_edit_to_text_with_strategy,
    apply_hunks_to_text, apply_lsp_text_edits, apply_selected_hunks, build_role_routing_snapshot,
    check_budget, estimate_cost_usd, estimate_message_tokens, estimate_messages_tokens,
    expand_at_mentions, expand_at_mentions_with_images, extract_and_validate_json_for_schema,
    extract_json_value_from_text, parse_apply_patch, parse_image_dimensions,
    strip_ide_live_context_block, strip_markdown_code_fence, three_way_merge_text,
    validate_json_against_schema,
};
pub use sandbox::{
    ALLOWED_PACKAGE_DOMAINS, BackgroundPollSnapshot, BackgroundSandboxProcess, CommandOutput,
    CommandOutputCallback, CommandRunOptions, DegradePolicy, PackageCacheProxy, SandboxBackend,
    SandboxError, SandboxPolicy, ShadowSnapshot, ShadowSnapshotManager, default_sandbox_backend,
    is_domain_allowed, spawn_background_with_degrade_gate,
};
pub use skills::{
    DiscoveredSkill, SkillCatalog, discover_skills, format_plugin_skill_body,
    format_plugin_skill_resource, parse_skill_from_bytes,
};
pub use web::{
    WebSearchConfig, WebSearchHit, WebSearchProvider, fetch_web_page, html_to_readable_text,
    search_web_docs, search_web_docs_with_config, validate_web_url,
};
