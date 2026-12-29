//! Harnix L2 WASM 组件运行时（基于 Wasmtime 29 Component Model，全 crate `unsafe_code = "forbid"`）。
//!
//! 本 crate 封装了独立 Store 隔离、内存/句柄限流、10ms Epoch 定时中断、统一截止时间、
//! 可取消异步宿主调用以及 60 秒 3 次失败熔断。不默认挂载 WASI 文件系统或 Socket。

pub mod breaker;
pub mod host;
pub mod runtime;
pub mod val;

pub use breaker::{BreakerState, FaultCircuitBreaker};
pub use host::{HostBackend, WasmError, WasmLimits};
pub use runtime::{PluginWorldKind, WasmEngine, WasmPluginInstance};
