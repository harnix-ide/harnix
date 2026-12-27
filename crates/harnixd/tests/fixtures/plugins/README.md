# 在本机试用评审助手

请用同一版的桌面端和 `harnixd` 打开完整工作区。通过 SSH 连接时可以使用远端已经启用的插件，本机选目录入口只在本地工作区显示。

1. 打开命令面板，选择「从本地目录导入插件」，选中本目录下的 `acme.review`。
2. 核对来源、摘要、工作区和三项贡献。选择「仅安装」时，命令面板里应能找到「启用插件」。选择「安装并启用」可直接使用。
3. 在角色列表选 `acme.review:risk-review` 对应的变更评审角色，输入 `/acme.review:check src/lib.rs`。用当前项目实际文件名替换参数。确认发送会使用当前选择的模型。
4. Agent 初始只收到 `acme.review:impact` 的技能摘要。请求读取清单后才会取得带 `REVIEW_IMPACT_BODY` 标识的正文。
5. 打开第二个窗口观察同一工作区。第一个窗口停用插件后，两个窗口的目录都应更新。旧实例请求会被拒绝，输入和附件应保留。

另一个样例 `acme.appearance` 提供强调色、Rust 高亮查询和 `inspect` 命令。它建议的 `Ctrl+N` 与内置键位冲突，原绑定应保留。停用后恢复原配色和高亮。

在仓库根目录运行以下测试，可用本地模拟模型验证服务端行为，无需真实供应商密钥。

```sh
cargo test -p harnixd --test plugin_access --test plugin_install --test plugin_review
cargo test -p harnix-desktop --lib ui::tests_v3::plugins
```
