//! L2 运行时限额、错误类型与异步宿主回调接口定义。

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use harnix_plugin::manifest::{MAX_WASM_MEMORY_MB, MAX_WASM_TIMEOUT_MS};
use harnix_plugin_sdk::FileSlice;

/// 默认单实例内存上限（64 MiB）。
pub const DEFAULT_WASM_MEMORY_BYTES: usize = 64 * 1024 * 1024;
/// 允许的绝对单实例内存上限（256 MiB）。
pub const HARD_MAX_WASM_MEMORY_BYTES: usize = (MAX_WASM_MEMORY_MB as usize) * 1024 * 1024;
/// 默认句柄（table elements）上限。
pub const DEFAULT_WASM_MAX_HANDLES: usize = 1024;
/// 默认单次调用超时（5 秒）。
pub const DEFAULT_WASM_TIMEOUT_MS: u64 = 5_000;
/// Epoch 推进间隔（10ms）。
pub const EPOCH_TICK_MS: u64 = 10;

/// 宿主返回异步 Future 的类型别名。
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 单实例资源与并发限额。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmLimits {
    pub memory_limit_bytes: usize,
    pub max_handles: usize,
    pub timeout_ms: u64,
    pub max_batch_items: usize,
    pub max_response_bytes: usize,
    pub max_concurrent_calls: usize,
}

impl Default for WasmLimits {
    fn default() -> Self {
        Self {
            memory_limit_bytes: DEFAULT_WASM_MEMORY_BYTES,
            max_handles: DEFAULT_WASM_MAX_HANDLES,
            timeout_ms: DEFAULT_WASM_TIMEOUT_MS,
            max_batch_items: 64,
            max_response_bytes: 1024 * 1024,
            max_concurrent_calls: 4,
        }
    }
}

impl WasmLimits {
    /// 收紧限额（清单只能收紧，不能突破宿主硬上限）。
    pub fn clamp_from_manifest(
        mut self,
        memory_limit_mb: Option<u32>,
        timeout_ms: Option<u64>,
    ) -> Self {
        if let Some(mb) = memory_limit_mb {
            let requested = (mb as usize).saturating_mul(1024 * 1024);
            self.memory_limit_bytes = requested.min(self.memory_limit_bytes);
        }
        self.memory_limit_bytes = self
            .memory_limit_bytes
            .clamp(64 * 1024, HARD_MAX_WASM_MEMORY_BYTES);
        if let Some(ms) = timeout_ms {
            self.timeout_ms = ms.min(self.timeout_ms);
        }
        self.timeout_ms = self.timeout_ms.clamp(10, MAX_WASM_TIMEOUT_MS);
        self.max_concurrent_calls = self.max_concurrent_calls.max(1);
        self.max_batch_items = self.max_batch_items.max(1);
        self.max_response_bytes = self.max_response_bytes.max(1024);
        self
    }
}

/// L2 WASM 运行时错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WasmError {
    Compile(String),
    Instantiate(String),
    MissingExport(String),
    Timeout(String),
    Trap(String),
    MemoryLimit(String),
    Faulted(String),
    ConcurrencyLimit(String),
    HostRejected(String),
    InvalidValue(String),
}

impl fmt::Display for WasmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Compile(m) => write!(f, "WASM 编译失败：{m}"),
            Self::Instantiate(m) => write!(f, "WASM 实例化失败：{m}"),
            Self::MissingExport(m) => write!(f, "WASM 缺少必需导出：{m}"),
            Self::Timeout(m) => write!(f, "WASM 调用超时：{m}"),
            Self::Trap(m) => write!(f, "WASM 执行陷阱：{m}"),
            Self::MemoryLimit(m) => write!(f, "WASM 内存超限：{m}"),
            Self::Faulted(m) => write!(f, "WASM 实例已熔断：{m}"),
            Self::ConcurrencyLimit(m) => write!(f, "WASM 并发超限：{m}"),
            Self::HostRejected(m) => write!(f, "宿主拒绝调用：{m}"),
            Self::InvalidValue(m) => write!(f, "WIT 参数或返回值无效：{m}"),
        }
    }
}

impl std::error::Error for WasmError {}

/// 对应 `harnix:plugin@1.0.0` 的全部 4 个宿主导入接口（全部为可取消异步方法）。
pub trait HostBackend: Send + Sync {
    // --- host-workspace ---
    fn workspace_root_name(&self) -> BoxFuture<'_, String>;

    fn read_files_batch(
        &self,
        paths: Vec<String>,
        max_bytes_each: u32,
    ) -> BoxFuture<'_, Result<Vec<FileSlice>, String>>;

    fn propose_edit(
        &self,
        path: String,
        new_content: String,
        summary: String,
    ) -> BoxFuture<'_, Result<String, String>>;

    fn query_git_status(&self) -> BoxFuture<'_, Result<String, String>>;

    fn query_diagnostics_batch(&self, paths: Vec<String>) -> BoxFuture<'_, Result<String, String>>;

    // --- host-exec ---
    fn run_allowed_command(
        &self,
        program: String,
        args: Vec<String>,
        cwd: Option<String>,
    ) -> BoxFuture<'_, Result<String, String>>;

    fn http_fetch(
        &self,
        method: String,
        url: String,
        headers: Vec<(String, String)>,
        body: Option<Vec<u8>>,
    ) -> BoxFuture<'_, Result<(u16, Vec<u8>), String>>;

    // --- host-ui ---
    fn render_view(&self, view_id: String, tree_json: String) -> BoxFuture<'_, Result<(), String>>;

    fn open_modal(&self, modal_id: String, tree_json: String) -> BoxFuture<'_, Result<(), String>>;

    fn update_statusbar(
        &self,
        item_id: String,
        text: String,
        tooltip: Option<String>,
        tone: String,
    ) -> BoxFuture<'_, Result<(), String>>;

    fn notify(&self, level: String, message: String) -> BoxFuture<'_, ()>;

    // --- host-storage ---
    fn get_config_json(&self) -> BoxFuture<'_, String>;

    fn kv_get(&self, key: String) -> BoxFuture<'_, Option<String>>;

    fn kv_set(&self, key: String, value: String) -> BoxFuture<'_, Result<(), String>>;
}
