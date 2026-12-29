//! Harnix 客户端与 `harnixd` 之间的有线协议、帧编解码与多路复用通道。

pub mod framing;
pub mod messages;
pub mod mux;
pub mod runtime_info;

pub use framing::{MAX_FRAME_BYTES, decode_frame, encode_frame, read_frame, write_frame};
pub use messages::{
    AgentActiveGrant, AgentActiveTaskProto, AgentAuditExportReq, AgentAuditExportResp,
    AgentAuditVerifyReq, AgentAuditVerifyResp, AgentAvailableModelProto, AgentBgProcProto,
    AgentBgProcStopReq, AgentBgProcStopResp, AgentCancelReq, AgentCancelResp,
    AgentCustomCommandProto, AgentEventsSubReq, AgentGitDraftReq, AgentGitDraftResp,
    AgentGrantDecisionReq, AgentGrantDecisionResp, AgentInlineEditReq, AgentInlineEditResp,
    AgentInlineImageProto, AgentMcpDeleteReq, AgentMcpDeleteResp, AgentMcpListReq,
    AgentMcpListResp, AgentMcpPromptArgInfo, AgentMcpPromptGetReq, AgentMcpPromptGetResp,
    AgentMcpPromptInfo, AgentMcpResourceInfo, AgentMcpResourceReadReq, AgentMcpResourceReadResp,
    AgentMcpResourceTemplateInfo, AgentMcpServerInfo, AgentMcpToolInfo, AgentMcpTrustReq,
    AgentMcpTrustResp, AgentMcpUpsertReq, AgentMcpUpsertResp, AgentPatchBatchDecisionReq,
    AgentPatchBatchDecisionResp, AgentPatchBatchItem, AgentPatchDecisionReq,
    AgentPatchDecisionResp, AgentPatchRebaseReq, AgentPatchRebaseResp, AgentPendingGrant,
    AgentPendingPatch, AgentPendingQuestionProto, AgentProvenanceReq, AgentProvenanceResp,
    AgentProvenanceSummary, AgentProviderConfigReq, AgentProviderConfigResp,
    AgentProviderConnectionProto, AgentProviderPresetProto, AgentQuestionAnswerReq,
    AgentQuestionAnswerResp, AgentRoleBindingProto, AgentRoleBindingUpdateProto, AgentRoleInfo,
    AgentRollbackReq, AgentRollbackResp, AgentRunReq, AgentRunResp, AgentSessionBranchReq,
    AgentSessionBranchResp, AgentSessionCompactReq, AgentSessionCompactResp, AgentSessionDeleteReq,
    AgentSessionDeleteResp, AgentSessionGetReq, AgentSessionGetResp, AgentSessionListReq,
    AgentSessionListResp, AgentSessionSearchHitProto, AgentSessionSearchReq,
    AgentSessionSearchResp, AgentSessionSummaryProto, AgentSessionTurnReq, AgentSessionTurnResp,
    AgentShadowSnapshot, AgentStatusReq, AgentStatusResp, AgentSteerReq, AgentSteerResp,
    AgentStreamEvent, CancelReq, ChangeOp, ConfigDiagnosticProto, ConfigInspectReq,
    ConfigInspectResp, ControlEnvelope, ErrorResp, EventPollReq, EventPollResp,
    FEATURE_PLUGIN_CATALOG_V1, FEATURE_PLUGIN_DISTRIBUTION_V1, FEATURE_PLUGIN_UI_V1,
    FileTransferChunk, FileTransferDone, FileTransferInitReq, FileTransferInitResp, FsEntry,
    FsListReq, FsListResp, FsReadReq, FsReadResp, FsWriteReq, FsWriteResp, GitActionReq,
    GitActionResp, GitCommitSummary, GitDiffHunk, GitDiffLine, GitDiffReq, GitDiffResp,
    GitFileDiff, GitStatusEntry, GitStatusReq, GitStatusResp, HelloReq, HelloResp, LspCodeAction,
    LspCompletion, LspDiagnostic, LspDocSyncReq, LspDocSyncResp, LspEnsureReq, LspEnsureResp,
    LspLocation, LspQueryReq, LspQueryResp, LspRenameFile, LspSignature, LspSymbol, LspTextEdit,
    ManageOp, PROTOCOL_VERSION_MAX, PROTOCOL_VERSION_MIN, PingReq, PluginApplyReq, PluginApplyResp,
    PluginCatalogChanged, PluginCatalogEntryProto, PluginCatalogReq, PluginCatalogResp,
    PluginHighlightQueryProto, PluginInstance, PluginInvokeReq, PluginInvokeResp,
    PluginKeybindingProto, PluginManageReq, PluginManageResp, PluginPackageIdentityProto,
    PluginPackageStatusProto, PluginPreviewCapabilityProto, PluginPreviewContributionProto,
    PluginPreviewReq, PluginPreviewResp, PluginRequestStatusReq, PluginRequestStatusResp,
    PluginTarget, PluginThemeOverlayProto, PluginUiActionReq, PluginUiActionResp, PluginUiChanged,
    PluginUiSnapshotReq, PluginUiSnapshotResp, PongResp, PortForwardOpenReq, PortForwardOpenResp,
    PortForwardReq, PortForwardResp, PortForwardSpec, ProviderCheckReq, ProviderCheckResp,
    PtyFrame, PtyKillReq, PtyKillResp, PtyListReq, PtyListResp, PtyOpenReq, PtyOpenResp, PtyResize,
    PtySessionInfo, SearchMatch, SearchReq, SearchResp, ServerInfoReq, ServerInfoResp,
    SessionEvent, StreamHeader, StreamKind, StreamPriority, WorkspaceAccess, WorkspaceRequest,
    constant_time_eq, control_envelope, negotiate_plugins, negotiate_version, pty_frame,
};
pub use mux::{
    HighPriorityGuard, MuxClient, MuxServerHandle, MuxStream, PriorityGate, serve_connection,
    serve_connection_duplex, yamux_config,
};
pub use runtime_info::{
    EndpointKind, LOCK_FILENAME, RUNTIME_INFO_FILENAME, RuntimeInfo, SOCKET_FILENAME,
    TOKEN_FILENAME, default_runtime_dir, ensure_secure_dir, read_runtime_info,
    write_runtime_info_atomic,
};
