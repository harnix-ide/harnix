# 插件系统 P3 验收报告（L2 WASM 组件运行时与内部 SDK）

日期：2026-12-29  
范围：`harnix-plugin-sdk`、`harnix-plugin-wasm`、`harnix-agent::runtime::tool_search`、`harnixd::plugins::wasm`（可选 feature `wasm-plugins`，默认开启）

## 已实现内容

1. **内部 Rust SDK**（[lib.rs](file:///Users/xdo/ws/harnix/crates/harnix-plugin-sdk/src/lib.rs)）：
   - 与 `harnix:plugin@1.0.0` WIT 契约一一对应的纯 Rust 类型与 `HarnixPlugin` trait；`publish = false`，不依赖 `wasmtime`、网络和渲染。
   - `ToolOutput::with_ui_card` 会自动调用 `harnix_plugin::ui::parse_snapshot_json` 校验结果卡片合法性。

2. **零 `unsafe` Wasmtime 29 Component 运行时**（[runtime.rs](file:///Users/xdo/ws/harnix/crates/harnix-plugin-wasm/src/runtime.rs)、[host.rs](file:///Users/xdo/ws/harnix/crates/harnix-plugin-wasm/src/host.rs)、[val.rs](file:///Users/xdo/ws/harnix/crates/harnix-plugin-wasm/src/val.rs)、[breaker.rs](file:///Users/xdo/ws/harnix/crates/harnix-plugin-wasm/src/breaker.rs)）：
   - 全程使用 Wasmtime 29 官方安全 `Val` + `func_new_async` API，不用 `bindgen!` 宏生成的 `unsafe`，满足工作区 `unsafe_code = "forbid"`。
   - 每个实例独立 `Store`，默认内存上限 64 MiB（硬上限 256 MiB）、句柄上限 1,024，**不注册默认 WASI 文件系统或 Socket**。
   - 后台 10ms Epoch 定时推进线程 + 统一截止时间预算（默认 5 秒），同时中断纯 WASM 死循环与阻塞异步宿主调用；对因超时/中断导致 Wasmtime 无法重入的组件实例自动标记 `poisoned`，配合 60 秒连续 3 次失败滑动窗口熔断器（支持跨实例共享熔断状态）。
   - 支持 `tool-plugin` 和 `full-plugin` 两类组件 world（覆盖 `activate`/`deactivate`、`tools`、`commands`、`context`、`hooks`、`events`、`views` 导出，以及 `host-workspace`/`host-exec`/`host-ui`/`host-storage` 4 个宿主导入接口）。

3. **服务端集成与条件编译**（[wasm.rs](file:///Users/xdo/ws/harnix/crates/harnixd/src/plugins/wasm.rs)、[tool_search.rs](file:///Users/xdo/ws/harnix/crates/harnix-agent/src/runtime/tool_search.rs)）：
   - `harnixd` 新增可选 feature `wasm-plugins`（默认开启；`--no-default-features` 可构建极简离线版本）。
   - `DaemonHostBackend` 每次宿主调用都走 `harnix_plugin::decide_with_reason` 校验能力授权并记录审计日志；文件读取强制工作区边界；`http_fetch` 遵守 D60 `LocalOnly` 约束；KV 数据隔离在插件私有目录下 `kv.json`。
   - `DeferredToolRegistry::with_plugin_tools` 让插件工具默认进入按需懒加载目录，提示词只带名称和短摘要，需要时通过 `tool_search` 加载完整 Schema。
   - `PluginEventBatcher` 按 `(workspace_root, plugin_id, instance_id, generation)` 隔离事件，150ms 去抖批量投递，停用/重载时立即清空旧实例事件。

## 验证结果

全部于 2026-12-29 在本机（macOS x86_64，Rust 1.100.1，全离线缓存）实跑通过：

- `cargo test --offline -p harnix-plugin-sdk`：1/1 通过。
- `cargo test --offline -p harnix-plugin-wasm -- --nocapture`：熔断器单元测试 2/2、真实 WASM 组件测试 4/4 通过：
  - `tool-plugin` 冷启动实测：**8.07ms**（远低于 100ms 目标）。
  - `full-plugin` 全部 6 个导出接口（`tools`/`commands`/`context`/`hooks`/`events`/`views`）往返通过。
  - 死循环在 80ms 超时预算内被 10ms Epoch 定时准确中断；超内存增长（1 MiB 上限下请求 4 MiB）被拒绝。
  - 阻塞 5s 的异步宿主调用在 80ms 超时后 Future 被 Drop 取消，毒化实例标记 `poisoned` 防重入，跨实例共享熔断器连续 3 次触发 `Faulted`，同一 `WasmEngine` 上健康插件正常响应。
- `cargo test --offline -p harnix-agent --lib runtime::tool_search`：1/1 通过。
- `cargo test --offline -p harnixd --test plugin_p3_wasm`：3/3 通过（授权放行/拒绝审计、越界拒绝、D60 `LocalOnly` 拦截、私有 KV 隔离、`ToolSearch` 懒加载、150ms 事件去抖与重载清空）。
- `cargo check --offline -p harnixd --no-default-features`：零警告通过（验证极简离线构建可关闭 `wasm-plugins`）。
- 回归与代码质量：`cargo fmt --all -- --check`、`cargo clippy --offline --workspace --all-targets -- -D warnings`、`plugin_p2_ui`、`plugin_p1c` 全部通过（无警告）。

## 本机未实测项

- 本机未安装 `wasm32-wasip2` Rust 目标工具链，因此实测组件使用 `wat`（Component Model 文本格式）现场编译为二进制组件字节流；独立 Rust `wasm32-wasip2` 工程编译出的第三方大型 `.wasm` 组件尚未实测。
- 真实的出网 HTTP 代理链路（离线宿主默认拒绝出网请求，仅验证授权检查与 D60 `LocalOnly` 拦截）。
