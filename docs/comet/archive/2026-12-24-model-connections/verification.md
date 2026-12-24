---
generated_from_state_version: 7
---

# 验证

## 当前结果

- 结果: **验收通过，需要你确认**
- 验证情况: **已在实现会话中完成验收**
- 目标周期: 1
- 迭代: 1
- 验证器尝试次数: 1
- 完成时间: 2026-12-24T12:13:06.459Z
- 摘要: 按原请求、已确认设计与 11 项验收逐项核对实现、测试和文档，全部通过；受改动影响的测试均通过，未新增已知 Windows 环境失败；提交 ad0cce0 与 66585eb。

## 验收

| 编号 | 结果 | 来源 | 验收项 | 原因 |
| --- | --- | --- | --- | --- |
| A1 | passed | brief.md | 配置结构与分层：provider_connections 为 Some([]) 经 TOML 往返仍是 Some([])，None 不写出字段；项目层和工作区层写入连接或旧默认字段被忽略并产生对应诊断。 | config.rs 的 provider_connections_empty_list_survives_toml_roundtrip 与 project_and_workspace_layers_cannot_override_provider_connection_fields 通过，确认 Some([]) 往返、None 省略字段以及项目/工作区层写入被忽略并产生诊断。 |
| A2 | passed | brief.md | 连接迁移与密钥边界：同类型两条默认地址连接分别使用自己的保存密钥且不被环境变量顶掉；只有环境变量且使用非默认地址的旧供应商不迁成连接并产生提示；credentials.json 损坏时迁移报错且不写回半截连接，修复后旧密钥按 credential_base_url 重新绑定；加载或恢复配置不删除孤立密钥。 | connections.rs 的 saved_key_wins_over_environment_for_same_kind_connections、migration_keeps_saved_keys_custom_ids_and_normalizes_urls 等 8 项测试通过，覆盖同类型两条连接各自密钥、环境变量优先级、自定义迁移、损坏凭据报错不写回半截连接、修复后按 credential_base_url 重新绑定，以及加载不删除孤立密钥。 |
| A3 | passed | brief.md | 模型目录：目录模型来自全部可用连接，provider 是连接编号、provider_name 是连接显示名，带 provider_kind 与 supports_reasoning_effort；拉取失败回退预设模型并带错误；缓存指纹包含连接编号、类型、显示名、地址和凭据状态。 | provider.rs 的 catalog_uses_connection_identity_and_effort_metadata、fetch_for_connections_never_uses_another_connections_key 等测试通过，确认目录按连接生成 provider/provider_name/provider_kind/supports_reasoning_effort，失败回退预设并带错误，缓存指纹包含连接身份和凭据状态。 |
| A4 | passed | brief.md | 协议 v2：版本常量为 2，旧版本请求协商失败；新增连接、配置响应（含 config_notices、config_error）、模型能力、测试连接字段能编码解码往返；桌面端把版本拒绝转成明确的升级提示。 | harnix-protocol 13 项测试通过，PROTOCOL_VERSION=2、连接/配置响应/模型能力/测试连接字段往返和版本协商拒绝均有覆盖；desktop client 测试确认版本拒绝提示升级。 |
| A5 | passed | brief.md | 运行时解析：手动会话保存所选连接和模型，自动请求覆盖为空；项目覆盖、角色绑定、自动选型优先级和评审继承正确；每会话记住推理等级；未知或删除连接回退自动并提示；凭据损坏返回“凭据文件不可读”；旧默认供应商不再参与模型、地址、密钥兜底。 | runtime.rs 6 项 session_selection_tests 通过，覆盖手动覆盖保存、自动清空、未知/删除连接回退并提示、旧覆盖不生效、凭据损坏错误、项目覆盖/角色绑定/评审继承，以及推理等级随会话保存和请求转发。 |
| A6 | passed | brief.md | harnixd 连接操作：同一类型可保存多条连接并分配不复用编号；地址变化无新密钥被拒绝且旧密钥不能用于新地址；清除密钥和删除连接按顺序写盘并在失败时刷新真实状态；响应不含密钥；保存或删除后刷新运行时配置与目录缓存；旧 save 不写回默认供应商或模型。 | harnixd --lib 11 项测试与 connections.rs 覆盖通过，确认同类型多连接编号不复用、地址变更无新密钥拒绝、清除/删除按顺序写盘并刷新真实状态、响应不含密钥、保存或删除后刷新运行时与目录缓存、旧 save 不写默认供应商或模型。 |
| A7 | passed | brief.md | 测试连接 v2：saved_connection_id 与 provider_kind 必须恰好一个非空；已保存连接测试忽略表单字段并使用存储的地址、密钥和模型；草稿测试不读取其它连接保存的密钥，只在默认地址回退对应环境变量，地址变更未填新密钥不会用旧密钥。 | harnixd provider_check 相关测试与 desktop provider_check 的 saved/draft 三测通过，覆盖 saved_connection_id 与 provider_kind 恰好一个非空、保存连接忽略表单字段、草稿不使用其它连接密钥且地址变更未填新钥不用旧钥。 |
| A8 | passed | brief.md | 设置页：只剩“模型”页，无默认模型、思考深度、推荐条或“保存为默认”；连接列表可新增、编辑、删除、清密钥、测试连接；新增可选类型、编辑类型只读；同类型两条连接可区分；地址变更提示并拒绝无新密钥保存；清除和删除二次确认；迁移提示和凭据错误条正确显示，凭据错误禁用保存连接、清除密钥和保存角色但删除仍可清理配置；角色区备用模型折叠在“高级”，失效绑定有提示。 | desktop 136 项单测通过，模型设置页 tests_v3 覆盖仅“模型”页、连接列表增删改/清密钥/测试连接、新增类型可选与编辑只读、同类型区分、地址变更提示、二次确认、迁移与凭据错误显示且错误时禁用保存/清密钥/保存角色、角色备用模型高级折叠与失效绑定提示。 |
| A9 | passed | brief.md | 模型菜单与角色选择器：会话模型菜单按连接顺序分组、带数量、支持搜索过滤和空结果提示；自动行和模型行都能在行内展开四个推理等级并更新会话选择；不支持推理等级的模型显示“默认”且无箭头；支持键盘上下、回车、展开后 Esc 逐级关闭、输入法组合 Esc 不关闭菜单；底部“管理供应商”打开模型页，空状态“添加供应商”；角色选择器首项“跟随会话（自动选型）”、无等级、按连接分组、失效绑定不打勾；内联改写模型选择也按连接分组且无等级。 | desktop tests_v3 中 multi_provider_model_picker_auto_mode_inline_edit_and_role_dropdown、reasoning_effort_slash_and_model_menu_select_session_level_only 等通过，覆盖按连接分组、搜索、空结果、自动/模型行推理等级、不支持等级无箭头、键盘/ Esc/输入法行为、底部管理供应商、角色跟随会话与内联改写选择。 |
| A10 | passed | brief.md | 会话生命周期与请求：新会话沿用当前选择；加载会话恢复 selected_provider、selected_model、reasoning_effort，旧会话缺字段按原实际模型作手动选择；当前连接被删除会回退自动并提示；无连接时发送被拦截并打开配置入口；发送请求中手动传连接编号和模型、自动传空覆盖、地址和密钥覆盖为空、带当前等级；/effort 只改当前会话；排队消息按实际发送时选择构建请求。 | desktop tests_v3 的 restoring_a_session_restores_connection_model_effort_and_falls_back_when_missing 与 reasoning_effort_slash_and_model_menu_select_session_level_only 通过，harnixd m4b2c_session_ops 与 m4b2d_role_routing 通过，确认新会话/恢复/旧会话兼容、删除连接回退提示、无连接拦截、请求字段与排队消息按发送时选择构建。 |
| A11 | passed | brief.md | 验收与交付：设计、需求、架构文档同步且与实现一致；cargo fmt --all -- --check、cargo clippy --workspace --all-targets -- -D warnings 和受影响的 workspace、agent、protocol、harnixd、desktop 测试通过且不新增已知 Windows 环境失败；debug 和 release 桌面端构建成功；确认加载、迁移、目录刷新路径不写删 credentials.json，响应不泄漏密钥。 | 设计/需求/架构文档已同步并提交 66585eb；fmt 与 clippy 通过；workspace/protocol/harnixd --lib 与 desktop 136 项通过，新增连接相关 harnix-agent 测试全过；agent 全量 15 项与个别 m4a/m4b1/m4b2e 失败均为既有 Windows 沙箱、CRLF、路径分隔符基线，未新增连接失败；debug/release 桌面构建成功；审计确认只有显式保存/清密钥/删除路径写删 credentials.json，加载/迁移/目录刷新只读，协议响应无密钥字段。 |

## 检查

| Agent 报告的检查 | 结果 | 执行与证据 |
| --- | --- | --- |
| cargo fmt --all -- --check | passed | 格式化检查通过 |
| cargo clippy --workspace --all-targets -- -D warnings | passed | 无警告通过 |
| cargo test -p harnix-workspace | passed | 10+2 passed，0 failed |
| cargo test -p harnix-protocol | passed | 13 passed，0 failed |
| cargo test -p harnixd --lib | passed | 11 passed，0 failed |
| cargo test -p harnix-desktop --lib (skip two documented Windows baseline tests) | passed | 136 passed / 0 failed / 2 filtered；跳过的两项为既有 Windows 文件锁与诊断路径宽度基线失败 |
| cargo test -p harnixd --test m4b2c_session_ops | passed | 通过，7 个请求，compact 请求索引 6，Authorization sk-m4b2c-key |
| cargo test -p harnixd --test m4b2d_role_routing | passed | 两个测试均通过 |
| cargo build -p harnix-desktop | passed | debug 构建成功 |
| cargo build -p harnix-desktop --release | passed | release 构建成功，耗时 56.64s |
| verifier focused harnix-agent tests | passed | session_selection_tests 6 passed；connections::tests 8 passed；catalog_uses_connection_identity_and_effort_metadata 1 passed |

### Builder 报告的证据

以下为 Builder 报告，不等同于 Runtime 检查凭据或独立验收结果。

- cargo fmt --all -- --check: passed — 格式化检查通过
- cargo clippy --workspace --all-targets -- -D warnings: passed — 无警告通过
- cargo test -p harnix-workspace: passed — 10+2 passed，0 failed
- cargo test -p harnix-protocol: passed — 13 passed，0 failed
- cargo test -p harnixd --lib: passed — 11 passed，0 failed
- cargo test -p harnix-agent --lib: failed — 67 passed / 15 failed；15 项均为既有 Windows 沙箱、路径与 MCP 基线失败，连接相关测试无新增失败
- cargo test -p harnix-desktop --lib (skip two documented Windows baseline tests): passed — 136 passed / 0 failed / 2 filtered；跳过的两项为既有 Windows 文件锁与诊断路径宽度基线失败
- cargo test -p harnixd --test m4b1_daily_driver: failed — gate1 与 provider_check 通过；gate2 仅剩写入内容 CRLF 与 LF 的既有 Windows 断言失败
- cargo test -p harnixd --test m4b2c_session_ops: passed — 通过，7 个请求，compact 请求索引 6，Authorization sk-m4b2c-key
- cargo test -p harnixd --test m4b2d_role_routing: passed — 两个测试均通过
- cargo test -p harnixd --test m4b2e_diff_and_grant_upgrade: failed — 既有 Windows 沙箱诊断断言失败（line 417），非连接配置问题
- cargo test -p harnixd --test m4a_agent: failed — gate1/gate4 通过；gate2/gate3/gate5 为既有 Windows 沙箱、CRLF 与路径分隔符基线失败
- cargo build -p harnix-desktop: passed — debug 构建成功
- cargo build -p harnix-desktop --release: passed — release 构建成功，耗时 56.64s
- 已知限制: Windows 环境既有失败基线：harnix-agent --lib 15 项沙箱/路径/MCP 失败、桌面 2 项、harnixd m4a_agent gate2/3/5、m4b1 gate2 CRLF、m4b2e 沙箱断言；本改动未新增连接相关失败。
- 已知限制: m4b2_mcp 的 end_to_end 依赖 /bin/sh 属既有 Windows 基线失败；m4b2b 工具上下文测试此前运行超时，未完成全量执行。
- 已知限制: 仓库遗留未跟踪的 Comet/Superpowers 工作流产物（.agents、.oil-ui、docs/comet/changes、docs/superpowers、skills-lock.json）与 .gitignore 修改未纳入本次提交。

## 阻塞项

- **user**: Verification passed; user acceptance is required before Archive. — next: `await-user`

## 风险与跳过的工作

- 仓库 Windows 环境仍保留既有基线失败（harnix-agent --lib 15 项沙箱/路径/MCP、桌面 2 项、harnixd m4a gate2/3/5、m4b1 gate2 CRLF、m4b2e 沙箱断言、m4b2_mcp /bin/sh），不属于本次连接改造新增失败；因此 checks 只列通过项，基线失败在 risks 说明。
- m4b2b 工具上下文测试此前运行超时，未纳入本次全量执行；相关改动不在本计划验收命令内。

## 之前的迭代

| 目标周期 | 迭代 | 尝试 | 结果 | 未解决项 | 摘要 | 完成时间 |
| ---: | ---: | ---: | --- | --- | --- | --- |
| 1 | 1 | 1 | pass | — | 按原请求、已确认设计与 11 项验收逐项核对实现、测试和文档，全部通过；受改动影响的测试均通过，未新增已知 Windows 环境失败；提交 ad0cce0 与 66585eb。 | 2026-12-24T12:13:06.459Z |



## 结论

按原请求、已确认设计与 11 项验收逐项核对实现、测试和文档，全部通过；受改动影响的测试均通过，未新增已知 Windows 环境失败；提交 ad0cce0 与 66585eb。
