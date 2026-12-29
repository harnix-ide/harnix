# 插件系统开发任务索引

[插件需求](../../requirements/plugins.md) · [V2 架构](../../design/plugin-system-v2.md) · [落地方案](../specs/2026-12-27-plugin-system-rollout-design.md) · [首批 16 个验收场景](../specs/2026-12-27-plugin-system-rollout-design.md#5-第一批怎样验收) · [P1b 升级场景](../specs/2026-12-27-plugin-system-rollout-design.md#71-用两个工作区验收一次升级)

2026-12-28 已完成 P0 和 P1a 的代码实现。2026-12-29 已完成 P1b 的实现与本机自动化验收，范围和未实测项见 [P1b 验收记录](../../reports/plugin-p1b.md)。任务号可直接跳到对应步骤，执行进度只在各阶段计划中勾选。

## P0

[基础契约计划](2026-12-27-plugin-p0-contracts.md)包含 5 个任务。先用测试宿主验证规则，正式服务端保持插件入口关闭。

| 任务 | 验收编号 | 预期结果 |
| --- | --- | --- |
| [P0-01 解析清单，确定依赖顺序](2026-12-27-plugin-p0-contracts.md#p0-01) | C01、C02 | 样例清单、WIT 和锁记录可解析，错误依赖被拒绝 |
| [P0-02 核对实际文件和来源](2026-12-27-plugin-p0-contracts.md#p0-02) | C03 | 内容被改动或签名不匹配时拒绝加载 |
| [P0-03 检查授权，按实例维护目录](2026-12-27-plugin-p0-contracts.md#p0-03) | C04 | 撤销或换实例后，旧引用失效 |
| [P0-04 协商可选协议并验证旧端](2026-12-27-plugin-p0-contracts.md#p0-04) | C05 | 旧客户端仍能握手，不接收插件消息 |
| [P0-05 验证工作区订阅与写许可](2026-12-27-plugin-p0-contracts.md#p0-05) | C06 | 旁观窗口和失去控制权的连接不能写入 |

## P1a

[本地声明包计划](2026-12-27-plugin-p1a-declarative.md)包含 9 个任务。用「评审助手」验证导入、调用、停用和重连。

| 任务 | 验收编号 | 预期结果 |
| --- | --- | --- |
| [P1a-01 对选中的目录生成可确认的副本](2026-12-27-plugin-p1a-declarative.md#p1a-01) | A01、A10 | 预览可取消，确认时再次核对副本 |
| [P1a-02 保存安装记录，按工作区启用和恢复](2026-12-27-plugin-p1a-declarative.md#p1a-02) | A01、A02、A10 | 安装和启用分别恢复，工作区之间互不影响 |
| [P1a-03 让 Agent 使用当前实例的贡献](2026-12-27-plugin-p1a-declarative.md#p1a-03) | A03、A04、A06、A10 | 模板不会自行读取文件或调用 MCP |
| [P1a-04 服务端核对实例，防止重复启动任务](2026-12-27-plugin-p1a-declarative.md#p1a-04) | A03–A05、A10 | 重试只创建一个任务，停用后的旧请求被拒绝 |
| [P1a-05 让动态命令与静态 L1 共存](2026-12-27-plugin-p1a-declarative.md#p1a-05) | A07 | 停用后还原快捷键，字数统计照常工作 |
| [P1a-06 验证主题和高亮声明](2026-12-27-plugin-p1a-declarative.md#p1a-06) | A09 | 无效高亮规则不覆盖原配置 |
| [P1a-07 客户端协商和目录同步](2026-12-27-plugin-p1a-declarative.md#p1a-07) | A08 | 断线或切换项目后丢弃旧目录 |
| [P1a-08 开放完整工作台的导入和调用入口](2026-12-27-plugin-p1a-declarative.md#p1a-08) | A03、A04、A08–A10 | 从工作台完成导入、启停和命令调用 |
| [P1a-09 用干净目录重放，记录回退结果](2026-12-27-plugin-p1a-declarative.md#p1a-09) | A01–A10 | 记录双窗口、重启、旧端兼容和回退结果 |

## P1b

[分发与更新计划](2026-12-28-plugin-p1b-distribution.md)按 [Winc 调研](../../reports/winc-plugin-research.md)和 Harnix 的工作区隔离要求拆成 9 项。先让两个工作区可靠地使用不同版本，再开放分发入口。

| 任务 | 验收编号 | 预期结果 |
| --- | --- | --- |
| [P1b-01 多版本记录与旧锁迁移](2026-12-28-plugin-p1b-distribution.md#task-1-p1b-01-多版本记录与旧锁迁移) | B01 | 旧工作区与旧格式可恢复，回收不误删 |
| [P1b-02 按工作区切换和回退](2026-12-28-plugin-p1b-distribution.md#task-2-p1b-02-按工作区切换回退和回收) | B02 | A 升级不改变 B 的实例，失败只恢复完整批次 |
| [P1b-03 Git、离线包和多插件来源](2026-12-28-plugin-p1b-distribution.md#task-3-p1b-03-git离线包和多插件来源) | B03 | 精确选择并复核目标包，拒绝路径冲突与超限 |
| [P1b-04 静态索引与更新检查](2026-12-28-plugin-p1b-distribution.md#task-4-p1b-04-静态索引与精确更新检查) | B04 | 同仓库按子目录判断变化，不改安装证据 |
| [P1b-05 确认票据、来源与撤销](2026-12-28-plugin-p1b-distribution.md#task-5-p1b-05-确认票据来源身份与可信撤销) | B05 | 控制权或发布者变化后旧确认失效，封禁跨重启保留 |
| [P1b-06 开发链接和显式热重载](2026-12-28-plugin-p1b-distribution.md#task-6-p1b-06-开发链接和显式热重载) | B06 | 只加载已核验副本，失败保留可信旧版 |
| [P1b-07 管理协议、CLI 和设置页](2026-12-28-plugin-p1b-distribution.md#task-7-p1b-07-统一管理协议cli-和设置页) | B07 | 两端共用权限和审计，旧客户端按工作区看到有效版本 |
| [P1b-08 创建、检查与打包](2026-12-28-plugin-p1b-distribution.md#task-8-p1b-08-创建检查和可复现打包) | B08 | 作者工具不激活插件，重复打包字节一致 |
| [P1b-09 双工作区验收与回退演练](2026-12-28-plugin-p1b-distribution.md#task-9-p1b-09-双工作区验收与回退演练) | B09 | 验证重启、异常中断、离线撤销与关闭新入口 |

## 后续阶段

P1c（Hook、MCP 与插件专用沙箱）已完成本机实现与 macOS 隔离实测，见 [P1c 验收报告](../../reports/plugin-p1c.md)。P2（声明式界面、协议、服务端宿主与桌面原生渲染）已完成本机实现与自动化验收，见 [P2 验收报告](../../reports/plugin-p2.md)。P3（L2 WASM 组件运行时、内部 SDK 与 ToolSearch/事件集成）已完成本机实现与自动化验收，见 [P3 验收报告](../../reports/plugin-p3.md)。P4（L3 双协议独立进程监管与第一方 SVN 插件）已完成本机实现与自动化验收，见 [P4 验收报告](../../reports/plugin-p4.md)。各阶段的依赖与验收条件见[落地方案第 1.2 节](../specs/2026-12-27-plugin-system-rollout-design.md#12-七个阶段如何衔接)。

自动化测试结果和未测范围见 [P0 验收报告](../../reports/plugin-p0.md)和 [P1a 验收报告](../../reports/plugin-p1a.md)。
