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

## 创建和检查插件

把同版本的 `harnix` 和 `harnixd` 放在同一个目录。下面三条命令只处理本地文件，不需要先打开项目。用一个不存在的目录和一个未占用的输出路径。

```sh
harnix plugin new ./my-review --id acme.notes
harnix plugin check ./my-review
harnix plugin pack ./my-review --out ./notes.hpx
```

修改模板里的 `commands/review.md` 后可以再次检查。打包会过滤未引用文件，保留清单、引用的资源、说明和许可证。输出文件必须在插件目录之外。拿到包后，在有写权限的本机工作区运行以下命令。

```sh
harnix plugin add ./notes.hpx --workspace "$PWD"
harnix plugin list --workspace "$PWD"
harnix plugin inspect acme.notes --workspace "$PWD"
```

交互确认前先核对版本、文件、来源与权限。脚本第一次运行不会自动安装。复查输出后，在同一条命令后加 `--confirm <变更摘要>`。目录变化导致摘要不一致时需要重新预览。若确认后断线，用 `harnix plugin status <请求号> --workspace "$PWD"` 查结果。服务重启后查不到原请求时，先核对实际安装状态。

开发插件时，先运行 `harnix plugin dev on --workspace "$PWD"`，再运行 `harnix plugin link ./my-review --workspace "$PWD"`。改完源文件后，用 `harnix plugin reload acme.notes --workspace "$PWD"` 预览并确认。关闭开发模式会停用开发链接。

## 验证升级与回退

运行 `cargo test -p harnixd --test plugin_distribution`。测试会创建两个临时工作区、两个写入连接和一个旁观连接，用本机模拟模型核对升级后的命令。重连测试丢弃确认回包，按原请求号查询。

运行 `cargo test -p harnixd --lib power_loss_at_each_commit`。测试只让自己的子进程在五个写入步骤退出。不要对正在使用的服务执行强制关机。

需要临时停用分发时，在宿主的 `~/.harnix/plugins/` 下创建空文件 `disable-distribution`，然后重启服务。目录功能和安装数据保留。移走这个文件并重启即可恢复分发。自定义运行目录的测试服务使用 `<runtime>/plugin-home/plugins/`。
