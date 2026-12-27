# Harnix 插件系统 P0 验收报告（基础契约与访问门控）

- **日期**：2026-12-27
- **产品版本**：Harnix `0.3.2`（Rust `1.100.1`，edition `2024`）
- **实测平台**：macOS（本机），Linux / Windows 尚未在本阶段真机补测
- **正式入口状态**：默认 `Hello` 握手传 `negotiate_plugins(&hello.features, false)`，正式服务端保持插件能力关闭，未提前暴露未完成功能

## C01–C06 验收结果

| 编号 | 对应测试与命令 | 关键拒绝原因与副作用核对 | 结果 |
| --- | --- | --- | --- |
| C01 | `cargo test -p harnix-plugin --test contract`（`examples_match_spec`、`declaration_fields_and_resolve_table_cases`） | 核对 V2 规格第 2.4 / 4.3 / 6.1 节两份清单、锁记录与 WIT 三个 world；缺 `tools` 导出报 `field = "tools"` | 通过 |
| C02 | `cargo test -p harnix-plugin --test contract`（`duplicate_nested_key`、`bad_graph_and_paths`） | 嵌套重复键报 `DUPLICATE_KEY`；循环依赖稳定输出 `["a.one", "b.two", "a.one"]`；越界路径、双清单、符号链接、规范重复路径、缺依赖、来源冲突、版本冲突、错误 API 全部拒绝 | 通过 |
| C03 | `cargo test -p harnixd --lib plugins::verify`（`stable_digest`、`signature_matrix`） | 文件顺序反转摘要不变、改可执行位摘要变化；合法 Ed25519 签名放行；篡改、错发布者、无签名官方/企业包、强制验签下的开发包、无效签名第三方包全部拒绝；无签名第三方包返回 `Ask`，同来源同摘要确认后返回 `Allow` | 通过 |
| C04 | `cargo test -p harnix-plugin --test policy`（`grants_stay_scoped`、`late_unload`、`catalog_order`） | 未获准工作区/来源/摘要/过期实例/缩小范围/已撤销/显式拒绝/Agent 限制/无头询问/空能力推导共 10 项全部返回 `Deny`，`MockPluginHost.calls.len() == 1`（仅合法调用被执行）；停用后旧实例注销不能影响新实例 | 通过 |
| C05 | `cargo test -p harnix-protocol`（`hello_v2_compat`、`separate_control_streams`、`plugin_frames_roundtrip`） | 旧版 1–5 字段 `HelloReq/Resp` 双向兼容；同一 Mux 上独立控制流各自协商；10 种控制消息（tag 110–119）及 `WorkspaceRequest`/`WorkspaceAccess` 扩展字段编解码无损 | 通过 |
| C06 | `cargo test -p harnixd --lib plugins::rpc` + `cargo test -p harnixd --test plugin_access` + `m2_services::workspace_access_grants_only_current_request_and_refuses_stale_writes` | 未订阅返回 `WORKSPACE_NOT_WATCHED` 且不自动加入；未协商返回 `PLUGIN_NOT_NEGOTIATED`；父区遇子区写者、旁观者、交接后原预览者均返回 `WORKSPACE_READ_ONLY`；`(file_writes, model_requests) == (0, 0)`；插件目录通知不递增文件 `revision` | 通过 |

## 边界说明与未覆盖项

- 本阶段仅验收纯数据契约、Ed25519 验签、能力规则、协议协商和服务端访问门控；**不代表 WASM 组件、进程外隔离或第三方代码执行已经验收**。
- Linux 与 Windows 平台测试待后续跨平台 CI / 真机矩阵补测。
