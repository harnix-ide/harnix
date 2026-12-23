//! 正式沙箱模块入口（ADR 0002 转正）：自动选择平台后端与不可用时的 fail-closed 处理。

#[cfg(target_os = "linux")]
pub mod linux_bwrap;
#[cfg(target_os = "macos")]
pub mod macos_seatbelt;
pub mod policy;
pub mod proxy;
pub mod snapshot;

use std::path::Path;

pub use policy::{
    BackgroundPollSnapshot, BackgroundSandboxProcess, CommandOutput, CommandOutputCallback,
    CommandRunOptions, DegradePolicy, SandboxBackend, SandboxError, SandboxPolicy,
    build_scrubbed_env, is_sensitive_env_key, run_with_degrade_gate,
    run_with_degrade_gate_with_options, spawn_and_wait_cancellable,
    spawn_background_with_degrade_gate,
};
pub use proxy::{
    ALLOWED_PACKAGE_DOMAINS, PackageCacheProxy, ProxyStatsSnapshot, is_domain_allowed,
};
pub use snapshot::{ShadowSnapshot, ShadowSnapshotManager};

/// 非 Tier-1 沙箱平台或无内核沙箱时的显式不可用后端（严格 fail-closed）。
pub struct UnavailableSandboxBackend(pub &'static str);

impl SandboxBackend for UnavailableSandboxBackend {
    fn name(&self) -> &'static str {
        self.0
    }

    fn is_available(&self) -> bool {
        false
    }

    fn run(
        &self,
        _policy: &SandboxPolicy,
        _cwd: &Path,
        _program: &str,
        _args: &[&str],
    ) -> Result<CommandOutput, SandboxError> {
        Err(SandboxError::UnavailableFailClosed(format!(
            "{} 当前平台未配置 OS 级沙箱，默认 fail-closed 拒绝执行",
            self.0
        )))
    }
}

/// 返回当前宿主的默认 OS 沙箱后端。
pub fn default_sandbox_backend() -> Box<dyn SandboxBackend> {
    #[cfg(target_os = "macos")]
    {
        Box::new(macos_seatbelt::MacosSeatbeltBackend)
    }
    #[cfg(target_os = "linux")]
    {
        Box::new(linux_bwrap::LinuxBwrapBackend)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Box::new(UnavailableSandboxBackend("windows-unsupported-tier1"))
    }
}
